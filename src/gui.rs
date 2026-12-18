use crate::audio::{AudioEngine, AudioSnapshot, PlaybackStatus};
use crate::library;
use crate::model::{
    format_duration, paths_equal, LibraryPayload, OnlineTrack, PersistedData, Playlist, RepeatMode,
    Rng64, SortField, Track,
};
use crate::online;
use crate::remote::RemoteClient;
use eframe::egui::{
    self, Align, Color32, ColorImage, Frame, Layout, Margin, RichText, Rounding, ScrollArea, Sense,
    Stroke, TextureHandle, TextureOptions, Vec2,
};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

// Modern Spotify Dark Palette
const BG_SIDEBAR: Color32 = Color32::from_rgb(10, 10, 10);
const BG_MAIN: Color32 = Color32::from_rgb(18, 18, 18);
const BG_CARD: Color32 = Color32::from_rgb(28, 28, 28);
const BG_DOCK: Color32 = Color32::from_rgb(24, 24, 24);
const BG_HOVER: Color32 = Color32::from_rgb(42, 42, 42);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 42, 42);
const SPOTIFY_GREEN: Color32 = Color32::from_rgb(29, 185, 84);
const SPOTIFY_BRIGHT: Color32 = Color32::from_rgb(30, 215, 96);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(245, 245, 245);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(179, 179, 179);
const TEXT_MUTED: Color32 = Color32::from_rgb(118, 118, 118);
const ACCENT_LIVE: Color32 = Color32::from_rgb(239, 68, 68);
const ACCENT_WARN: Color32 = Color32::from_rgb(245, 158, 11);

#[derive(Debug, Clone, PartialEq, Eq)]
enum GuiView {
    AllSongs,
    SearchSongs,
    LikedSongs,
    Queue,
    Folders,
    Playlist(usize),
}

enum BgEvent {
    ServerConnected {
        url: String,
        token: Option<String>,
        payload: LibraryPayload,
    },
    ServerSynced(LibraryPayload),
    SearchResults(Result<Vec<OnlineTrack>, String>),
    YtDlpInstalled(Result<Option<LibraryPayload>, String>),
    DownloadFinished {
        title: String,
        result: Result<Option<LibraryPayload>, String>,
    },
    UploadFinished {
        filename: String,
        result: Result<Option<LibraryPayload>, String>,
    },
    TrackDeleted {
        title: String,
        result: Result<Option<LibraryPayload>, String>,
    },
    ServerUpdated(Result<LibraryPayload, String>),
    CoverArtLoaded {
        track_id: String,
        rgba: Vec<u8>,
        width: usize,
        height: usize,
    },
    Toast(String),
}

pub struct SpotLiteGui {
    data_path: PathBuf,
    downloads_dir: PathBuf,
    data: PersistedData,
    tracks: Vec<Track>,
    audio: AudioEngine,

    // Remote Windows Server 2012 connection (None = Local Portable Mode)
    remote: Option<RemoteClient>,
    remote_ytdlp: bool,
    local_ytdlp: bool,

    // Navigation & Filtering
    view: GuiView,
    search_query: String,

    // Playback queue & history
    queue: VecDeque<Track>,
    play_context: Vec<Track>,
    context_cursor: usize,
    history: Vec<Track>,
    active_track: Option<Track>,
    active_generation: u64,
    handled_finish_generation: u64,
    last_audio_error: Option<String>,
    seek_drag_secs: Option<f32>,

    // Cari Lagu (online song search & save to server) state
    online_query: String,
    online_results: Vec<OnlineTrack>,
    online_loading: bool,
    online_error: Option<String>,
    ytdlp_installing: bool,

    // Modals & Inputs
    show_server_modal: bool,
    server_url_input: String,
    server_token_input: String,
    show_new_playlist_modal: bool,
    new_playlist_input: String,
    rename_playlist_modal: Option<(usize, String)>,
    add_to_playlist_track: Option<Track>,
    confirm_delete_track: Option<Track>,
    add_folder_input: String,
    upload_path_input: String,
    server_exe_input: String,

    // Cover art texture cache
    art_cache: HashMap<String, Option<TextureHandle>>,
    art_inflight: HashMap<String, bool>,

    // Background worker channel
    bg_tx: Sender<BgEvent>,
    bg_rx: Receiver<BgEvent>,
    busy_count: usize,
    active_downloads: Vec<String>,

    toast: Option<(String, Instant)>,
    rng: Rng64,
}

impl SpotLiteGui {
    pub fn launch(
        data_path: PathBuf,
        cli_folders: Vec<PathBuf>,
        initial_server: Option<String>,
        initial_token: Option<String>,
    ) -> Result<(), String> {
        let native_options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("SpotLite — Portable Rust Music Player")
                .with_inner_size([1140.0, 720.0])
                .with_min_inner_size([760.0, 500.0]),
            // Trim unnecessary OpenGL framebuffers (depth/stencil/MSAA) to reduce GPU driver RAM!
            depth_buffer: 0,
            stencil_buffer: 0,
            multisampling: 0,
            ..Default::default()
        };

        eframe::run_native(
            "SpotLite",
            native_options,
            Box::new(move |cc| {
                configure_spotify_theme(&cc.egui_ctx);
                Ok(Box::new(SpotLiteGui::new(
                    data_path,
                    cli_folders,
                    initial_server,
                    initial_token,
                )))
            }),
        )
        .map_err(|e| format!("GUI startup error: {}", e))
    }

    fn new(
        data_path: PathBuf,
        cli_folders: Vec<PathBuf>,
        initial_server: Option<String>,
        initial_token: Option<String>,
    ) -> Self {
        let downloads_dir = library::resolve_downloads_dir(&data_path);
        let mut data = library::load_data(&data_path);
        let mut dirty = false;

        for folder in cli_folders {
            let resolved = folder.canonicalize().unwrap_or(folder);
            if !data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                data.folders.push(resolved);
                dirty = true;
            }
        }
        if downloads_dir.is_dir() && !data.folders.iter().any(|f| paths_equal(f, &downloads_dir)) {
            data.folders.push(downloads_dir.clone());
            dirty = true;
        }
        if data.folders.is_empty() {
            if let Some(music) = library::default_music_dir() {
                data.folders.push(music);
                dirty = true;
            }
        }

        let (local_tracks, stats) = library::scan_folders(&data.folders, &data.cached_tracks);
        if stats.newly_parsed > 0 || local_tracks.len() != data.cached_tracks.len() {
            data.cached_tracks = local_tracks.clone();
            dirty = true;
        }
        let tracks = library::merge_tracks(local_tracks, &data.saved_streams);

        let audio = AudioEngine::new(data.volume);
        let (bg_tx, bg_rx) = mpsc::channel();
        let saved_server = initial_server.or_else(|| data.remote_server.clone());
        let saved_token = initial_token.or_else(|| data.api_token.clone());
        let server_url_input = saved_server
            .clone()
            .unwrap_or_else(|| "http://192.168.1.10:8787".to_string());
        let server_token_input = saved_token.clone().unwrap_or_default();

        let default_server_exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("spotlite-server.exe")))
            .filter(|p| p.is_file())
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let mut app = Self {
            data_path,
            downloads_dir,
            data,
            tracks,
            audio,
            remote: None,
            remote_ytdlp: false,
            local_ytdlp: online::find_ytdlp().is_some(),
            view: GuiView::AllSongs,
            search_query: String::new(),
            queue: VecDeque::new(),
            play_context: Vec::new(),
            context_cursor: 0,
            history: Vec::new(),
            active_track: None,
            active_generation: 0,
            handled_finish_generation: 0,
            last_audio_error: None,
            seek_drag_secs: None,
            online_query: String::new(),
            online_results: Vec::new(),
            online_loading: false,
            online_error: None,
            ytdlp_installing: false,
            show_server_modal: false,
            server_url_input,
            server_token_input,
            show_new_playlist_modal: false,
            new_playlist_input: String::new(),
            rename_playlist_modal: None,
            add_to_playlist_track: None,
            confirm_delete_track: None,
            add_folder_input: String::new(),
            upload_path_input: String::new(),
            server_exe_input: default_server_exe,
            art_cache: HashMap::new(),
            art_inflight: HashMap::new(),
            bg_tx,
            bg_rx,
            busy_count: 0,
            active_downloads: Vec::new(),
            toast: None,
            rng: Rng64::from_time(),
        };

        app.sort_tracks();
        if dirty {
            app.save_local_config();
        }

        if let Some(srv) = saved_server {
            app.connect_server(srv, saved_token);
        } else {
            app.set_toast(format!(
                "Portable Mode: {} songs loaded (connect Windows Server anytime!)",
                app.tracks.len()
            ));
        }
        app
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn save_local_config(&mut self) {
        if self.remote.is_none() {
            self.data.cached_tracks = self
                .tracks
                .iter()
                .filter(|t| !t.is_online())
                .cloned()
                .collect();
        }
        let _ = library::save_data(&self.data_path, &self.data);
    }

    fn apply_remote_payload(&mut self, payload: LibraryPayload) {
        self.tracks = payload.tracks;
        self.data.liked = payload.liked;
        self.data.playlists = payload.playlists;
        self.data.folders = payload.folders;
        self.remote_ytdlp = payload.ytdlp_available;
        self.sort_tracks();
    }

    fn connect_server(&mut self, raw_url: String, token: Option<String>) {
        let client = RemoteClient::with_token(&raw_url, token);
        let url_clean = client.base_url.clone();
        let tok_clean = client.token.clone();
        self.busy_count += 1;
        self.set_toast(format!("Connecting to {} ...", url_clean));
        let tx = self.bg_tx.clone();
        thread::spawn(move || match client.fetch_library() {
            Ok(payload) => {
                let _ = tx.send(BgEvent::ServerConnected {
                    url: url_clean,
                    token: tok_clean,
                    payload,
                });
            }
            Err(e) => {
                let _ = tx.send(BgEvent::Toast(format!("Server connect failed: {}", e)));
            }
        });
    }

    fn disconnect_server(&mut self) {
        self.remote = None;
        self.data.remote_server = None;
        self.art_cache.clear();
        self.art_inflight.clear();
        // Reload local portable library
        let reloaded = library::load_data(&self.data_path);
        self.data.folders = reloaded.folders;
        self.data.liked = reloaded.liked;
        self.data.playlists = reloaded.playlists;
        self.data.saved_streams = reloaded.saved_streams;
        self.rescan_local();
        self.save_local_config();
        self.set_toast("Switched back to Local Portable Mode.");
    }

    fn rescan_local(&mut self) {
        if self.downloads_dir.is_dir()
            && !self
                .data
                .folders
                .iter()
                .any(|f| paths_equal(f, &self.downloads_dir))
        {
            self.data.folders.push(self.downloads_dir.clone());
        }
        let (local, stats) = library::scan_folders(&self.data.folders, &self.data.cached_tracks);
        self.data.cached_tracks = local.clone();
        self.tracks = library::merge_tracks(local, &self.data.saved_streams);
        self.sort_tracks();
        self.save_local_config();
        self.set_toast(format!(
            "Scanned {} songs ({} cached, {} new) in {}ms",
            self.tracks.len(),
            stats.from_cache,
            stats.newly_parsed,
            stats.elapsed_ms
        ));
    }

    fn trigger_rescan(&mut self) {
        if let Some(client) = self.remote.clone() {
            self.busy_count += 1;
            self.set_toast("Rescanning server library...");
            let tx = self.bg_tx.clone();
            thread::spawn(move || match client.rescan() {
                Ok(payload) => {
                    let _ = tx.send(BgEvent::ServerSynced(payload));
                    let _ = tx.send(BgEvent::Toast("Server library rescanned!".into()));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Toast(e));
                }
            });
        } else {
            self.rescan_local();
        }
    }

    fn sort_tracks(&mut self) {
        let field = self.data.sort_field;
        let asc = self.data.sort_asc;
        self.tracks.sort_by(|a, b| {
            let ord = match field {
                SortField::Title => a
                    .title
                    .to_lowercase()
                    .cmp(&b.title.to_lowercase())
                    .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase())),
                SortField::Artist => a
                    .artist
                    .to_lowercase()
                    .cmp(&b.artist.to_lowercase())
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                SortField::Album => a
                    .album
                    .to_lowercase()
                    .cmp(&b.album.to_lowercase())
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                SortField::Duration => a
                    .duration_secs
                    .cmp(&b.duration_secs)
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
    }

    fn is_liked(&self, path: &Path) -> bool {
        self.data.liked.iter().any(|p| paths_equal(p, path))
    }

    fn toggle_like(&mut self, track: &Track) {
        if let Some(client) = self.remote.clone() {
            let path = track.path.clone();
            let tx = self.bg_tx.clone();
            thread::spawn(move || match client.toggle_like(&path) {
                Ok(payload) => {
                    let _ = tx.send(BgEvent::ServerSynced(payload));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Toast(e));
                }
            });
            // Optimistic local update for snappy UI
            if let Some(pos) = self.data.liked.iter().position(|p| paths_equal(p, &track.path)) {
                self.data.liked.remove(pos);
            } else {
                self.data.liked.push(track.path.clone());
            }
        } else {
            if let Some(pos) = self.data.liked.iter().position(|p| paths_equal(p, &track.path)) {
                self.data.liked.remove(pos);
                self.set_toast(format!("Removed '{}' from Liked Songs", track.title));
            } else {
                self.data.liked.push(track.path.clone());
                self.set_toast(format!("Added '{}' to Liked Songs", track.title));
            }
            self.save_local_config();
        }
    }

    fn visible_track_refs(&self) -> Vec<&Track> {
        let q = self.search_query.trim().to_lowercase();
        match self.view {
            GuiView::AllSongs => self
                .tracks
                .iter()
                .filter(|t| t.matches_query(&q))
                .collect(),
            GuiView::LikedSongs => self
                .tracks
                .iter()
                .filter(|t| self.is_liked(&t.path) && t.matches_query(&q))
                .collect(),
            GuiView::Playlist(idx) => {
                let Some(pl) = self.data.playlists.get(idx) else {
                    return Vec::new();
                };
                pl.tracks
                    .iter()
                    .filter_map(|p| self.tracks.iter().find(|t| paths_equal(&t.path, p)))
                    .filter(|t| t.matches_query(&q))
                    .collect()
            }
            GuiView::Queue => self
                .queue
                .iter()
                .filter(|t| t.matches_query(&q))
                .collect(),
            GuiView::SearchSongs | GuiView::Folders => Vec::new(),
        }
    }

    fn visible_tracks(&self) -> Vec<Track> {
        self.visible_track_refs().into_iter().cloned().collect()
    }

    fn play_track_in_context(&mut self, list: Vec<Track>, index: usize) {
        let Some(target) = list.get(index).cloned() else {
            return;
        };
        let mut ctx_list = list;
        if self.data.shuffle {
            self.rng.shuffle(&mut ctx_list);
            if let Some(pos) = ctx_list.iter().position(|t| t.id == target.id) {
                ctx_list.swap(0, pos);
            }
            self.play_context = ctx_list;
            self.context_cursor = 0;
        } else {
            self.play_context = ctx_list;
            self.context_cursor = index;
        }
        self.start_track(target, true);
    }

    fn start_track(&mut self, track: Track, push_history: bool) {
        if push_history {
            if let Some(prev) = self.active_track.clone() {
                if prev.id != track.id {
                    self.history.push(prev);
                    if self.history.len() > 200 {
                        self.history.remove(0);
                    }
                }
            }
        }
        self.active_generation = self.audio.play_track(&track);
        self.ensure_cover_art(&track);
        self.set_toast(format!("Playing: {} - {}", track.artist, track.title));
        self.active_track = Some(track);
    }

    fn play_next(&mut self, auto_advance: bool) {
        if auto_advance && self.data.repeat == RepeatMode::One {
            if let Some(cur) = self.active_track.clone() {
                self.start_track(cur, false);
                return;
            }
        }
        if let Some(queued) = self.queue.pop_front() {
            self.start_track(queued, true);
            return;
        }
        if self.play_context.is_empty() {
            if self.tracks.is_empty() {
                return;
            }
            self.play_context = self.tracks.clone();
            if self.data.shuffle {
                self.rng.shuffle(&mut self.play_context);
            }
            self.context_cursor = 0;
            let first = self.play_context[0].clone();
            self.start_track(first, true);
            return;
        }
        if self.context_cursor + 1 < self.play_context.len() {
            self.context_cursor += 1;
            let next = self.play_context[self.context_cursor].clone();
            self.start_track(next, true);
        } else if self.data.repeat == RepeatMode::All || !auto_advance {
            if self.data.shuffle && self.play_context.len() > 1 {
                self.rng.shuffle(&mut self.play_context);
            }
            self.context_cursor = 0;
            let next = self.play_context[0].clone();
            self.start_track(next, true);
        }
    }

    fn play_previous(&mut self) {
        let snap = self.audio.snapshot();
        if snap.status != PlaybackStatus::Stopped && !snap.is_live && snap.position_secs > 3 {
            self.audio.seek_to(0);
            return;
        }
        if let Some(prev) = self.history.pop() {
            if let Some(pos) = self.play_context.iter().position(|t| t.id == prev.id) {
                self.context_cursor = pos;
            }
            self.start_track(prev, false);
            return;
        }
        if !self.play_context.is_empty() {
            if self.context_cursor > 0 {
                self.context_cursor -= 1;
            } else if self.data.repeat == RepeatMode::All {
                self.context_cursor = self.play_context.len() - 1;
            }
            let prev = self.play_context[self.context_cursor].clone();
            self.start_track(prev, false);
        }
    }

    fn trigger_online_search(&mut self) {
        let query = self.online_query.clone();
        let remote = self.remote.clone();
        self.online_loading = true;
        self.online_error = None;
        let tx = self.bg_tx.clone();

        thread::spawn(move || {
            let results = if let Some(client) = remote {
                client.search_songs(&query)
            } else {
                online::search_songs(&query, 25)
            };
            let _ = tx.send(BgEvent::SearchResults(results));
        });
    }

    fn trigger_play_online(&mut self, item: OnlineTrack) {
        let mut track = item.to_saved_track();
        if let (Some(client), Some(page_url)) = (self.remote.clone(), item.page_url.clone()) {
            // Stream via server proxy so YouTube sees the server's own IP (prevents 403 IP mismatch!)
            track.stream_url = Some(client.proxy_online_stream_url(&page_url));
            track.format = "M4A".to_string();
            self.start_track(track, true);
        } else {
            self.start_track(track, true);
        }
    }

    fn trigger_install_ytdlp(&mut self) {
        if self.ytdlp_installing {
            return;
        }
        self.ytdlp_installing = true;
        self.busy_count += 1;
        self.set_toast(if self.remote.is_some() {
            "Mengunduh yt-dlp.exe ke Windows Server..."
        } else {
            "Mengunduh yt-dlp.exe portable..."
        });
        let tx = self.bg_tx.clone();
        if let Some(client) = self.remote.clone() {
            thread::spawn(move || {
                let res = client.install_ytdlp_on_server().map(Some);
                let _ = tx.send(BgEvent::YtDlpInstalled(res));
            });
        } else {
            thread::spawn(move || {
                let res = online::install_ytdlp_next_to_exe().map(|_| None);
                let _ = tx.send(BgEvent::YtDlpInstalled(res));
            });
        }
    }

    fn trigger_download(&mut self, item: OnlineTrack) {
        let title = item.title.clone();
        self.busy_count += 1;
        self.active_downloads.push(title.clone());
        self.set_toast(format!("Mengunduh '{}'", title));
        let tx = self.bg_tx.clone();

        if let Some(client) = self.remote.clone() {
            thread::spawn(move || {
                let res = client
                    .download_to_server(&item)
                    .map(|(_, payload)| Some(payload));
                let _ = tx.send(BgEvent::DownloadFinished { title, result: res });
            });
        } else {
            let dir = self.downloads_dir.clone();
            thread::spawn(move || {
                let res = online::download_track(&item, &dir).map(|_| None);
                let _ = tx.send(BgEvent::DownloadFinished { title, result: res });
            });
        }
    }

    fn trigger_delete_track(&mut self, track: Track) {
        // Stop playback first if deleting the currently playing song (releases Windows file lock!)
        if self.active_track.as_ref().map(|t| t.id.as_str()) == Some(track.id.as_str()) {
            self.audio.stop();
            self.active_track = None;
            thread::sleep(Duration::from_millis(60));
        }
        self.queue.retain(|q| q.id != track.id);
        self.play_context.retain(|p| p.id != track.id);
        self.history.retain(|h| h.id != track.id);
        self.art_cache.remove(&track.id);

        let title = track.title.clone();
        if let Some(client) = self.remote.clone() {
            let id = track.id.clone();
            self.busy_count += 1;
            self.set_toast(format!("Menghapus '{}' dari Server...", title));
            let tx = self.bg_tx.clone();
            thread::spawn(move || {
                let res = client.delete_track(&id).map(Some);
                let _ = tx.send(BgEvent::TrackDeleted { title, result: res });
            });
        } else {
            if track.is_online() {
                self.data.saved_streams.retain(|t| t.id != track.id);
            } else if track.path.exists() {
                if let Err(e) = fs::remove_file(&track.path) {
                    self.set_toast(format!("Gagal menghapus file: {}", e));
                    return;
                }
            }
            self.data.liked.retain(|p| !paths_equal(p, &track.path));
            for pl in &mut self.data.playlists {
                pl.tracks.retain(|p| !paths_equal(p, &track.path));
            }
            self.rescan_local();
            self.set_toast(format!("Berhasil menghapus: {}", title));
        }
    }

    fn trigger_server_update(&mut self, exe_path: PathBuf) {
        let Some(client) = self.remote.clone() else {
            self.set_toast("Sambungkan ke Windows Server dulu sebelum update server.");
            return;
        };
        if !exe_path.is_file() {
            self.set_toast(format!("File tidak ditemukan: {}", exe_path.display()));
            return;
        }
        self.busy_count += 1;
        self.active_downloads
            .push("Update spotlite-server.exe di Windows Server...".to_string());
        self.set_toast("Mengirim spotlite-server.exe baru & me-restart server otomatis...");
        let tx = self.bg_tx.clone();
        thread::spawn(move || {
            let res = client.update_server_binary(&exe_path);
            let _ = tx.send(BgEvent::ServerUpdated(res));
        });
    }

    fn import_or_upload_file(&mut self, path: PathBuf) {
        if !path.is_file() {
            self.set_toast(format!("File not found: {}", path.display()));
            return;
        }
        if !library::is_supported_audio(&path) {
            self.set_toast("Unsupported file type (use MP3, FLAC, OGG, WAV, M4A, AAC).");
            return;
        }
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio.mp3")
            .to_string();

        if let Some(client) = self.remote.clone() {
            self.busy_count += 1;
            self.set_toast(format!("Uploading '{}' to Server...", filename));
            let tx = self.bg_tx.clone();
            thread::spawn(move || {
                let res = client.upload_file_to_server(&path).map(Some);
                let _ = tx.send(BgEvent::UploadFinished {
                    filename,
                    result: res,
                });
            });
        } else {
            let _ = fs::create_dir_all(&self.downloads_dir);
            let dest = self.downloads_dir.join(&filename);
            match fs::copy(&path, &dest) {
                Ok(_) => {
                    self.rescan_local();
                    self.set_toast(format!("Imported '{}' into portable downloads/", filename));
                }
                Err(e) => self.set_toast(format!("Import failed: {}", e)),
            }
        }
    }

    fn ensure_cover_art(&mut self, track: &Track) {
        if self.art_cache.contains_key(&track.id) || self.art_inflight.contains_key(&track.id) {
            return;
        }
        let track_id = track.id.clone();
        let local_path = if !track.is_online() {
            Some(track.path.clone())
        } else {
            None
        };
        let cover_url = track.cover_url.clone();
        let remote = self.remote.clone();
        let has_art = track.has_art;

        if local_path.is_none() && cover_url.is_none() && !(remote.is_some() && has_art) {
            self.art_cache.insert(track_id, None);
            return;
        }

        self.art_inflight.insert(track_id.clone(), true);
        let tx = self.bg_tx.clone();

        thread::spawn(move || {
            let bytes = if let Some(p) = local_path {
                library::extract_cover_art(&p).map(|(b, _)| b)
            } else if let Some(ref client) = remote {
                if has_art {
                    client.fetch_cover_art(&track_id)
                } else {
                    cover_url.as_deref().and_then(fetch_image_bytes)
                }
            } else {
                cover_url.as_deref().and_then(fetch_image_bytes)
            };

            if let Some(raw) = bytes {
                if let Ok(img) = image::load_from_memory(&raw) {
                    let thumb = img.thumbnail(96, 96).to_rgba8();
                    let (w, h) = thumb.dimensions();
                    let _ = tx.send(BgEvent::CoverArtLoaded {
                        track_id,
                        rgba: thumb.into_raw(),
                        width: w as usize,
                        height: h as usize,
                    });
                }
            }
        });
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.bg_rx.try_recv() {
            match ev {
                BgEvent::ServerConnected {
                    url,
                    token,
                    payload,
                } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.remote = Some(RemoteClient::with_token(&url, token.clone()));
                    self.data.remote_server = Some(url.clone());
                    self.data.api_token = token;
                    self.save_local_config();
                    self.art_cache.clear();
                    self.art_inflight.clear();
                    let count = payload.tracks.len();
                    self.apply_remote_payload(payload);
                    self.show_server_modal = false;
                    self.set_toast(format!("Connected to {} ({} songs ready!)", url, count));
                }
                BgEvent::ServerSynced(payload) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.apply_remote_payload(payload);
                }
                BgEvent::SearchResults(results) => {
                    self.online_loading = false;
                    match results {
                        Ok(list) => {
                            self.online_results = list;
                            self.online_error = None;
                        }
                        Err(e) => {
                            self.online_error = Some(e);
                        }
                    }
                }
                BgEvent::YtDlpInstalled(res) => {
                    self.ytdlp_installing = false;
                    self.busy_count = self.busy_count.saturating_sub(1);
                    match res {
                        Ok(Some(payload)) => {
                            self.apply_remote_payload(payload);
                            self.set_toast("yt-dlp.exe berhasil dipasang di Server! Siap simpan lagu.");
                        }
                        Ok(None) => {
                            self.local_ytdlp = online::find_ytdlp().is_some();
                            self.set_toast("yt-dlp.exe berhasil dipasang! Siap putar & simpan lagu.");
                        }
                        Err(e) => {
                            self.set_toast(format!("Gagal pasang yt-dlp: {}", e));
                        }
                    }
                }
                BgEvent::DownloadFinished { title, result } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if let Some(pos) = self.active_downloads.iter().position(|t| t == &title) {
                        self.active_downloads.remove(pos);
                    }
                    match result {
                        Ok(Some(payload)) => {
                            self.apply_remote_payload(payload);
                            self.set_toast(format!("Tersimpan ke Server: {}", title));
                        }
                        Ok(None) => {
                            self.rescan_local();
                            self.set_toast(format!("Tersimpan ke downloads/: {}", title));
                        }
                        Err(e) => {
                            self.set_toast(format!("Gagal download '{}': {}", title, e));
                        }
                    }
                }
                BgEvent::UploadFinished { filename, result } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    match result {
                        Ok(Some(payload)) => {
                            self.apply_remote_payload(payload);
                            self.set_toast(format!("Uploaded '{}' to Server!", filename));
                        }
                        Ok(None) => self.rescan_local(),
                        Err(e) => self.set_toast(format!("Upload failed: {}", e)),
                    }
                }
                BgEvent::TrackDeleted { title, result } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    match result {
                        Ok(Some(payload)) => {
                            self.apply_remote_payload(payload);
                            self.set_toast(format!("Berhasil dihapus dari Server: {}", title));
                        }
                        Ok(None) => self.rescan_local(),
                        Err(e) => self.set_toast(e),
                    }
                }
                BgEvent::ServerUpdated(res) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.active_downloads
                        .retain(|t| !t.starts_with("Update spotlite-server.exe"));
                    match res {
                        Ok(payload) => {
                            self.apply_remote_payload(payload);
                            self.set_toast(
                                "Server berhasil di-update & restart otomatis! Langsung tersambung kembali.",
                            );
                        }
                        Err(e) => self.set_toast(e),
                    }
                }
                BgEvent::CoverArtLoaded {
                    track_id,
                    rgba,
                    width,
                    height,
                } => {
                    self.art_inflight.remove(&track_id);
                    // Keep GPU texture memory tightly bounded (max 10 cached album covers)
                    if self.art_cache.len() >= 10 {
                        let active_id = self.active_track.as_ref().map(|t| t.id.clone());
                        if let Some(evict_key) = self
                            .art_cache
                            .keys()
                            .find(|k| Some((*k).clone()) != active_id)
                            .cloned()
                        {
                            self.art_cache.remove(&evict_key);
                        }
                    }
                    let color_img = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                    let tex = ctx.load_texture(
                        format!("art_{}", track_id),
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.art_cache.insert(track_id, Some(tex));
                }
                BgEvent::Toast(msg) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    self.set_toast(msg);
                }
            }
        }
    }

    fn handle_playlist_op(
        &mut self,
        action: &str,
        name: Option<String>,
        index: Option<usize>,
        track_path: Option<PathBuf>,
    ) {
        if let Some(client) = self.remote.clone() {
            let action_s = action.to_string();
            let tx = self.bg_tx.clone();
            self.busy_count += 1;
            thread::spawn(move || {
                match client.playlist_action(
                    &action_s,
                    name.as_deref(),
                    index,
                    track_path.as_deref(),
                ) {
                    Ok(payload) => {
                        let _ = tx.send(BgEvent::ServerSynced(payload));
                    }
                    Err(e) => {
                        let _ = tx.send(BgEvent::Toast(e));
                    }
                }
            });
            return;
        }

        match action {
            "create" => {
                if let Some(n) = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                    if !self
                        .data
                        .playlists
                        .iter()
                        .any(|p| p.name.eq_ignore_ascii_case(&n))
                    {
                        self.data.playlists.push(Playlist {
                            name: n.clone(),
                            tracks: Vec::new(),
                        });
                        self.view = GuiView::Playlist(self.data.playlists.len() - 1);
                        self.save_local_config();
                        self.set_toast(format!("Created playlist '{}'", n));
                    }
                }
            }
            "rename" => {
                if let (Some(idx), Some(n)) = (index, name) {
                    let n = n.trim().to_string();
                    if !n.is_empty() {
                        if let Some(pl) = self.data.playlists.get_mut(idx) {
                            pl.name = n.clone();
                            self.save_local_config();
                            self.set_toast(format!("Renamed playlist to '{}'", n));
                        }
                    }
                }
            }
            "delete" => {
                if let Some(idx) = index {
                    if idx < self.data.playlists.len() {
                        let removed = self.data.playlists.remove(idx);
                        self.view = GuiView::AllSongs;
                        self.save_local_config();
                        self.set_toast(format!("Deleted playlist '{}'", removed.name));
                    }
                }
            }
            "add_track" => {
                if let (Some(idx), Some(tp)) = (index, track_path) {
                    if let Some(pl) = self.data.playlists.get_mut(idx) {
                        let pl_name = pl.name.clone();
                        if !pl.tracks.iter().any(|p| paths_equal(p, &tp)) {
                            pl.tracks.push(tp);
                            self.save_local_config();
                            self.set_toast(format!("Added song to '{}'", pl_name));
                        }
                    }
                }
            }
            "remove_track" => {
                if let (Some(idx), Some(tp)) = (index, track_path) {
                    if let Some(pl) = self.data.playlists.get_mut(idx) {
                        pl.tracks.retain(|p| !paths_equal(p, &tp));
                        self.save_local_config();
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_folder_add(&mut self, raw: String) {
        let trimmed = raw.trim().trim_matches('"').to_string();
        if trimmed.is_empty() {
            return;
        }
        if let Some(client) = self.remote.clone() {
            self.busy_count += 1;
            let tx = self.bg_tx.clone();
            thread::spawn(move || match client.add_folder(&trimmed) {
                Ok(payload) => {
                    let _ = tx.send(BgEvent::ServerSynced(payload));
                    let _ = tx.send(BgEvent::Toast("Added folder on Server!".into()));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Toast(e));
                }
            });
        } else {
            let p = PathBuf::from(&trimmed);
            if !p.exists() {
                self.set_toast(format!("Path does not exist: {}", trimmed));
                return;
            }
            let resolved = p.canonicalize().unwrap_or(p);
            if !self.data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                self.data.folders.push(resolved);
                self.rescan_local();
            }
        }
    }

    fn handle_folder_remove(&mut self, folder: PathBuf) {
        if let Some(client) = self.remote.clone() {
            self.busy_count += 1;
            let tx = self.bg_tx.clone();
            thread::spawn(move || match client.remove_folder(&folder) {
                Ok(payload) => {
                    let _ = tx.send(BgEvent::ServerSynced(payload));
                    let _ = tx.send(BgEvent::Toast("Removed folder from Server.".into()));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Toast(e));
                }
            });
        } else {
            self.data.folders.retain(|f| !paths_equal(f, &folder));
            self.rescan_local();
        }
    }
}

impl eframe::App for SpotLiteGui {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);

        // Handle drag-and-drop audio files straight onto the window!
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        for p in dropped {
            let is_server_exe = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe"))
                .unwrap_or(false);
            if is_server_exe && self.remote.is_some() {
                self.trigger_server_update(p);
            } else if p.is_dir() && self.remote.is_none() {
                self.handle_folder_add(p.display().to_string());
            } else {
                self.import_or_upload_file(p);
            }
        }

        // Poll audio snapshot & auto-advance
        let snap = self.audio.snapshot();
        if snap.last_error != self.last_audio_error {
            self.last_audio_error = snap.last_error.clone();
            if let Some(ref err) = snap.last_error {
                self.set_toast(format!("Audio: {}", truncate_str(err, 140)));
            }
        }
        if self.active_generation != 0
            && snap.finished_generation == self.active_generation
            && self.handled_finish_generation != self.active_generation
        {
            self.handled_finish_generation = self.active_generation;
            self.play_next(true);
        }

        // Global keyboard shortcuts when no text input is focused
        if !ctx.wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
                if snap.status == PlaybackStatus::Stopped {
                    let list = self.visible_tracks();
                    if !list.is_empty() {
                        self.play_track_in_context(list, 0);
                    }
                } else {
                    self.audio.toggle_pause();
                }
            }
            if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                self.audio.seek_relative(5);
            }
            if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                self.audio.seek_relative(-5);
            }
        }

        // Low-CPU & low-alloc repaint scheduling: ~6.5 FPS while playing/busy, 0 FPS when idle!
        if snap.status == PlaybackStatus::Playing
            || snap.buffering
            || self.online_loading
            || self.busy_count > 0
        {
            ctx.request_repaint_after(Duration::from_millis(150));
        }

        // --- BOTTOM PLAYER DOCK ---
        egui::TopBottomPanel::bottom("player_dock")
            .exact_height(88.0)
            .frame(
                Frame::none()
                    .fill(BG_DOCK)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(16.0, 10.0)),
            )
            .show(ctx, |ui| {
                self.draw_player_dock(ui, &snap);
            });

        // --- LEFT SIDEBAR ---
        egui::SidePanel::left("sidebar")
            .exact_width(232.0)
            .resizable(false)
            .frame(
                Frame::none()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(26, 26, 26)))
                    .inner_margin(Margin::symmetric(12.0, 14.0)),
            )
            .show(ctx, |ui| {
                self.draw_sidebar(ui);
            });

        // --- TOP HEADER BAR ---
        egui::TopBottomPanel::top("top_bar")
            .exact_height(56.0)
            .frame(
                Frame::none()
                    .fill(BG_MAIN)
                    .inner_margin(Margin::symmetric(20.0, 10.0)),
            )
            .show(ctx, |ui| {
                self.draw_top_bar(ui);
            });

        // --- MAIN CONTENT AREA ---
        egui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(BG_MAIN)
                    .inner_margin(Margin::symmetric(20.0, 8.0)),
            )
            .show(ctx, |ui| {
                self.draw_main_content(ui, &snap);
            });

        // --- MODALS ---
        self.draw_modals(ctx);
    }
}

impl SpotLiteGui {
    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        // Brand Header
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
            ui.painter()
                .circle_filled(rect.center(), 13.0, SPOTIFY_GREEN);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "♪",
                egui::FontId::proportional(16.0),
                Color32::BLACK,
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("SpotLite")
                    .size(21.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
        });

        ui.add_space(12.0);

        // Server Connection Status Card
        Frame::none()
            .fill(BG_CARD)
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::same(10.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(ref client) = self.remote.clone() {
                    ui.horizontal(|ui| {
                        let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        ui.painter()
                            .circle_filled(dot.center(), 4.0, SPOTIFY_BRIGHT);
                        ui.label(
                            RichText::new("Server Connected")
                                .size(12.0)
                                .strong()
                                .color(SPOTIFY_BRIGHT),
                        );
                    });
                    let short = client
                        .base_url
                        .trim_start_matches("http://")
                        .trim_start_matches("https://");
                    ui.label(RichText::new(short).size(11.0).color(TEXT_SECONDARY));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if small_pill_btn(ui, "Switch", BG_HOVER, TEXT_PRIMARY).clicked() {
                            self.show_server_modal = true;
                        }
                        if small_pill_btn(ui, "Local", BG_HOVER, TEXT_SECONDARY).clicked() {
                            self.disconnect_server();
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        ui.painter().circle_filled(dot.center(), 4.0, TEXT_MUTED);
                        ui.label(
                            RichText::new("Portable Local Mode")
                                .size(12.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                    });
                    ui.add_space(6.0);
                    if small_pill_btn(ui, "Connect Server...", SPOTIFY_GREEN, Color32::BLACK)
                        .clicked()
                    {
                        self.show_server_modal = true;
                    }
                }
            });

        ui.add_space(14.0);

        // Core Navigation
        self.nav_button(
            ui,
            GuiView::AllSongs,
            &format!("All Songs  ({})", self.tracks.len()),
        );
        self.nav_button(ui, GuiView::SearchSongs, "Cari Lagu  +");
        self.nav_button(
            ui,
            GuiView::LikedSongs,
            &format!("Liked Songs  ({})", self.data.liked.len()),
        );
        self.nav_button(
            ui,
            GuiView::Queue,
            &format!("Play Queue  ({})", self.queue.len()),
        );
        self.nav_button(
            ui,
            GuiView::Folders,
            &format!("Folders & Upload  ({})", self.data.folders.len()),
        );

        ui.add_space(14.0);
        ui.separator();
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("PLAYLISTS")
                    .size(11.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if small_pill_btn(ui, "+ New", BG_CARD, SPOTIFY_BRIGHT).clicked() {
                    self.new_playlist_input.clear();
                    self.show_new_playlist_modal = true;
                }
            });
        });

        ui.add_space(6.0);

        ScrollArea::vertical().id_salt("sidebar_playlists").show(ui, |ui| {
            if self.data.playlists.is_empty() {
                ui.label(
                    RichText::new("No playlists yet")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            } else {
                let playlists: Vec<(usize, String, usize)> = self
                    .data
                    .playlists
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (i, p.name.clone(), p.tracks.len()))
                    .collect();
                for (idx, name, count) in playlists {
                    self.nav_button(ui, GuiView::Playlist(idx), &format!("{} ({})", name, count));
                }
            }
        });
    }

    fn nav_button(&mut self, ui: &mut egui::Ui, target: GuiView, label: &str) {
        let active = self.view == target;
        let fill = if active { BG_CARD } else { Color32::TRANSPARENT };
        let text_color = if active {
            SPOTIFY_BRIGHT
        } else {
            TEXT_SECONDARY
        };
        let btn = egui::Button::new(RichText::new(label).size(13.5).color(text_color).strong())
            .fill(fill)
            .rounding(Rounding::same(8.0))
            .min_size(Vec2::new(ui.available_width(), 32.0));
        if ui.add(btn).clicked() {
            self.view = target;
            if self.view == GuiView::SearchSongs
                && self.online_results.is_empty()
                && !self.online_loading
            {
                self.trigger_online_search();
            }
        }
        ui.add_space(2.0);
    }

    fn draw_top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            // Rounded Search Pill
            Frame::none()
                .fill(BG_CARD)
                .rounding(Rounding::same(18.0))
                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                .inner_margin(Margin::symmetric(12.0, 5.0))
                .show(ui, |ui| {
                    ui.set_width(320.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("🔍").color(TEXT_MUTED));
                        let te = egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Filter library: song, artist, album...")
                            .frame(false)
                            .desired_width(260.0);
                        ui.add(te);
                        if !self.search_query.is_empty()
                            && ui
                                .add(egui::Button::new("x").frame(false))
                                .clicked()
                        {
                            self.search_query.clear();
                        }
                    });
                });

            ui.add_space(10.0);

            if small_pill_btn(
                ui,
                &format!(
                    "Sort: {} ({})",
                    self.data.sort_field.label(),
                    if self.data.sort_asc { "ASC" } else { "DESC" }
                ),
                BG_CARD,
                TEXT_SECONDARY,
            )
            .clicked()
            {
                self.data.sort_field = self.data.sort_field.next();
                self.sort_tracks();
                self.save_local_config();
            }

            if small_pill_btn(ui, "Flip", BG_CARD, TEXT_SECONDARY).clicked() {
                self.data.sort_asc = !self.data.sort_asc;
                self.sort_tracks();
                self.save_local_config();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if small_pill_btn(ui, "Rescan", BG_CARD, TEXT_PRIMARY).clicked() {
                    self.trigger_rescan();
                }
                if small_pill_btn(ui, "+ Cari Lagu", SPOTIFY_GREEN, Color32::BLACK).clicked() {
                    self.view = GuiView::SearchSongs;
                    if self.online_results.is_empty() && !self.online_loading {
                        self.trigger_online_search();
                    }
                }
            });
        });
    }

    fn draw_main_content(&mut self, ui: &mut egui::Ui, snap: &AudioSnapshot) {
        // Full-width active download / status banner (never truncates long song titles!)
        if !self.active_downloads.is_empty() {
            Frame::none()
                .fill(Color32::from_rgb(20, 44, 28))
                .rounding(Rounding::same(8.0))
                .stroke(Stroke::new(1.0_f32, SPOTIFY_GREEN))
                .inner_margin(Margin::symmetric(12.0, 8.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for dl_title in &self.active_downloads {
                        ui.horizontal_wrapped(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(if self.remote.is_some() {
                                    format!("Menyimpan ke Server: {}", dl_title)
                                } else {
                                    format!("Mengunduh: {}", dl_title)
                                })
                                .size(12.5)
                                .strong()
                                .color(SPOTIFY_BRIGHT),
                            );
                        });
                    }
                });
            ui.add_space(8.0);
        } else if let Some((ref msg, ts)) = self.toast {
            if ts.elapsed() < Duration::from_secs(6) {
                Frame::none()
                    .fill(BG_CARD)
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::symmetric(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(msg)
                                .size(12.0)
                                .color(SPOTIFY_BRIGHT),
                        );
                    });
                ui.add_space(8.0);
            }
        }

        match self.view.clone() {
            GuiView::SearchSongs => self.draw_search_songs_view(ui),
            GuiView::Folders => self.draw_folders_view(ui),
            _ => self.draw_track_list_view(ui, snap),
        }
    }

    fn draw_track_list_view(&mut self, ui: &mut egui::Ui, snap: &AudioSnapshot) {
        let track_count = self.visible_track_refs().len();
        let (title, subtitle) = match self.view {
            GuiView::AllSongs => (
                "All Songs".to_string(),
                format!(
                    "{} tracks • Drag & drop MP3/FLAC/WAV/OGG/M4A files here anytime",
                    track_count
                ),
            ),
            GuiView::LikedSongs => (
                "Liked Songs".to_string(),
                format!("{} favorite tracks", track_count),
            ),
            GuiView::Queue => (
                "Play Queue".to_string(),
                format!("{} tracks queued up next", track_count),
            ),
            GuiView::Playlist(idx) => {
                let name = self
                    .data
                    .playlists
                    .get(idx)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Playlist".to_string());
                (name, format!("Custom Playlist • {} tracks", track_count))
            }
            _ => (String::new(), String::new()),
        };

        // View Hero Header
        let mut play_all = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(&title).size(26.0).strong().color(TEXT_PRIMARY));
                ui.label(RichText::new(&subtitle).size(12.5).color(TEXT_SECONDARY));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let GuiView::Playlist(idx) = self.view {
                    if small_pill_btn(ui, "Delete Playlist", BG_CARD, ACCENT_LIVE).clicked() {
                        self.handle_playlist_op("delete", None, Some(idx), None);
                    }
                    if small_pill_btn(ui, "Rename", BG_CARD, TEXT_PRIMARY).clicked() {
                        let cur = self
                            .data
                            .playlists
                            .get(idx)
                            .map(|p| p.name.clone())
                            .unwrap_or_default();
                        self.rename_playlist_modal = Some((idx, cur));
                    }
                }
                if self.view == GuiView::Queue
                    && !self.queue.is_empty()
                    && small_pill_btn(ui, "Clear Queue", BG_CARD, ACCENT_WARN).clicked()
                {
                    self.queue.clear();
                }
                if track_count > 0
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("  ▶  Play All  ")
                                    .size(13.5)
                                    .strong()
                                    .color(Color32::BLACK),
                            )
                            .fill(SPOTIFY_GREEN)
                            .rounding(Rounding::same(18.0))
                            .min_size(Vec2::new(100.0, 34.0)),
                        )
                        .clicked()
                {
                    play_all = true;
                }
            });
        });

        if play_all {
            let list = self.visible_tracks();
            self.play_track_in_context(list, 0);
        }

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(6.0);

        if track_count == 0 {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("No songs here yet")
                        .size(18.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Klik 'Cari Lagu +' untuk mencari lagu Indonesia & menyimpannya ke server, atau drag & drop file MP3/FLAC langsung ke jendela ini!",
                    )
                    .color(TEXT_SECONDARY),
                );
            });
            return;
        }

        // Scrollable Track Table — borrows tracks by reference (zero per-frame Track cloning!)
        let mut play_idx: Option<usize> = None;
        let mut like_track: Option<Track> = None;
        let mut queue_track: Option<Track> = None;
        let mut add_pl_track: Option<Track> = None;
        let mut delete_track_req: Option<Track> = None;
        let mut remove_idx: Option<(usize, PathBuf)> = None;

        {
            let tracks = self.visible_track_refs();
            ScrollArea::vertical().id_salt("main_tracks").show(ui, |ui| {
                for (idx, track) in tracks.iter().enumerate() {
                    let is_playing = snap.current_id.as_deref() == Some(track.id.as_str());
                    let is_liked = self.is_liked(&track.path);
                    let row_bg = if is_playing {
                        Color32::from_rgb(24, 42, 30)
                    } else if idx % 2 == 1 {
                        Color32::from_rgb(21, 21, 21)
                    } else {
                        Color32::TRANSPARENT
                    };

                    Frame::none()
                        .fill(row_bg)
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let play_txt =
                                    if is_playing && snap.status == PlaybackStatus::Playing {
                                        "||"
                                    } else {
                                        "▶"
                                    };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(play_txt)
                                                .size(12.0)
                                                .strong()
                                                .color(if is_playing {
                                                    SPOTIFY_BRIGHT
                                                } else {
                                                    TEXT_SECONDARY
                                                }),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .min_size(Vec2::new(26.0, 26.0)),
                                    )
                                    .clicked()
                                {
                                    play_idx = Some(idx);
                                }

                                let title_w = (ui.available_width() - 290.0).max(190.0);
                                let title_resp = ui.allocate_ui_with_layout(
                                    Vec2::new(title_w, 34.0),
                                    Layout::top_down(Align::Min),
                                    |ui| {
                                        let r1 = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&track.title)
                                                        .size(13.5)
                                                        .strong()
                                                        .color(if is_playing {
                                                            SPOTIFY_BRIGHT
                                                        } else {
                                                            TEXT_PRIMARY
                                                        }),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_text(&track.title);
                                        let sub = track.display_subtitle();
                                        let r2 = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&sub)
                                                        .size(11.5)
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_text(&sub);
                                        r1.double_clicked() || r2.double_clicked()
                                    },
                                );
                                if title_resp.inner {
                                    play_idx = Some(idx);
                                }

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if let GuiView::Playlist(pl_idx) = self.view {
                                        if small_pill_btn(ui, "×", BG_CARD, TEXT_MUTED)
                                            .on_hover_text("Hapus dari Playlist")
                                            .clicked()
                                        {
                                            remove_idx = Some((pl_idx, track.path.clone()));
                                        }
                                    } else if self.view == GuiView::Queue {
                                        if small_pill_btn(ui, "×", BG_CARD, TEXT_MUTED)
                                            .on_hover_text("Hapus dari Play Queue")
                                            .clicked()
                                        {
                                            remove_idx = Some((idx, track.path.clone()));
                                        }
                                    } else if small_pill_btn(ui, "Del", BG_CARD, ACCENT_LIVE)
                                        .on_hover_text("Hapus lagu secara permanen")
                                        .clicked()
                                    {
                                        delete_track_req = Some((*track).clone());
                                    }

                                    if small_pill_btn(ui, "+PL", BG_CARD, TEXT_SECONDARY)
                                        .on_hover_text("Tambah ke Playlist")
                                        .clicked()
                                    {
                                        add_pl_track = Some((*track).clone());
                                    }
                                    if small_pill_btn(ui, "+Q", BG_CARD, TEXT_SECONDARY)
                                        .on_hover_text("Tambah ke Play Queue")
                                        .clicked()
                                    {
                                        queue_track = Some((*track).clone());
                                    }
                                    let heart_col = if is_liked {
                                        SPOTIFY_BRIGHT
                                    } else {
                                        TEXT_MUTED
                                    };
                                    if small_pill_btn(ui, "♥", BG_CARD, heart_col)
                                        .on_hover_text(if is_liked {
                                            "Hapus dari Liked Songs"
                                        } else {
                                            "Tambah ke Liked Songs"
                                        })
                                        .clicked()
                                    {
                                        like_track = Some((*track).clone());
                                    }

                                    let dur_str = if track.is_live {
                                        "LIVE".to_string()
                                    } else {
                                        format_duration(track.duration_secs)
                                    };
                                    ui.label(
                                        RichText::new(dur_str).size(12.0).color(if track.is_live {
                                            ACCENT_LIVE
                                        } else {
                                            TEXT_SECONDARY
                                        }),
                                    );

                                    ui.add_space(6.0);

                                    Frame::none()
                                        .fill(Color32::from_rgb(34, 34, 34))
                                        .rounding(Rounding::same(4.0))
                                        .inner_margin(Margin::symmetric(6.0, 2.0))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(&track.format)
                                                    .size(10.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        });
                                });
                            });
                        });
                    ui.add_space(2.0);
                }
            });
        }

        if let Some(i) = play_idx {
            let owned_tracks = self.visible_tracks();
            if self.view == GuiView::Queue {
                if let Some(t) = owned_tracks.get(i).cloned() {
                    if let Some(pos) = self.queue.iter().position(|q| q.id == t.id) {
                        self.queue.remove(pos);
                    }
                    self.start_track(t, true);
                }
            } else {
                self.play_track_in_context(owned_tracks, i);
            }
        }
        if let Some(t) = like_track {
            self.toggle_like(&t);
        }
        if let Some(t) = queue_track {
            self.set_toast(format!("Queued: {}", t.title));
            self.queue.push_back(t);
        }
        if let Some(t) = add_pl_track {
            if self.data.playlists.is_empty() {
                self.new_playlist_input.clear();
                self.show_new_playlist_modal = true;
                self.set_toast("Create your first playlist!");
            } else {
                self.add_to_playlist_track = Some(t);
            }
        }
        if let Some(t) = delete_track_req {
            self.confirm_delete_track = Some(t);
        }
        if let Some((idx, path)) = remove_idx {
            if self.view == GuiView::Queue {
                if idx < self.queue.len() {
                    self.queue.remove(idx);
                }
            } else {
                self.handle_playlist_op("remove_track", None, Some(idx), Some(path));
            }
        }
    }

    fn draw_search_songs_view(&mut self, ui: &mut egui::Ui) {
        let on_server = self.remote.is_some();
        ui.label(
            RichText::new(if on_server {
                "Cari Lagu & Simpan ke Server"
            } else {
                "Cari Lagu & Simpan ke Portable Library"
            })
            .size(25.0)
            .strong()
            .color(TEXT_PRIMARY),
        );
        ui.label(
            RichText::new(if on_server {
                "Cari lagu Indonesia maupun luar negeri, lalu klik 'Simpan ke Server' agar tersimpan di Windows Server kamu dan bisa diputar kapan saja."
            } else {
                "Cari lagu Indonesia maupun luar negeri, lalu klik 'Simpan' agar tersimpan di folder downloads/ portable kamu."
            })
            .size(12.5)
            .color(TEXT_SECONDARY),
        );
        ui.add_space(10.0);

        // One-click yt-dlp.exe auto-installer banner if missing
        let has_ytdlp = if on_server {
            self.remote_ytdlp
        } else {
            self.local_ytdlp
        };
        if !has_ytdlp {
            Frame::none()
                .fill(Color32::from_rgb(42, 34, 18))
                .rounding(Rounding::same(10.0))
                .inner_margin(Margin::same(12.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Mesin download (yt-dlp.exe) belum terpasang")
                                    .strong()
                                    .color(ACCENT_WARN),
                            );
                            ui.label(
                                RichText::new(if on_server {
                                    "Klik tombol di kanan agar server otomatis mengunduh yt-dlp.exe resmi (1x saja) supaya tombol Putar & Simpan ke Server aktif."
                                } else {
                                    "Klik tombol di kanan untuk mengunduh yt-dlp.exe portable (1x saja) supaya tombol Putar & Simpan aktif."
                                })
                                .size(11.5)
                                .color(TEXT_SECONDARY),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.ytdlp_installing {
                                ui.spinner();
                                ui.label(RichText::new("Mengunduh...").color(SPOTIFY_BRIGHT));
                            } else if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(if on_server {
                                            " + Pasang yt-dlp.exe ke Server "
                                        } else {
                                            " + Pasang yt-dlp.exe "
                                        })
                                        .strong()
                                        .color(Color32::BLACK),
                                    )
                                    .fill(SPOTIFY_GREEN)
                                    .rounding(Rounding::same(16.0)),
                                )
                                .clicked()
                            {
                                self.trigger_install_ytdlp();
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }

        // Song Search Input
        let mut do_search = false;
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.online_query)
                    .hint_text("Ketik judul lagu / artis Indo (mis. Tulus, Sheila On 7, Dewa 19, Hindia, Mahalini)...")
                    .desired_width(480.0),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                do_search = true;
            }
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("   Cari Lagu   ").strong().color(Color32::BLACK),
                    )
                    .fill(SPOTIFY_GREEN)
                    .rounding(Rounding::same(16.0)),
                )
                .clicked()
            {
                do_search = true;
            }
        });

        ui.add_space(8.0);

        // Quick Indonesian Music Chips
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Populer Indo:").size(11.5).color(TEXT_MUTED));
            for chip in [
                "Pop Indonesia Terbaru",
                "Sheila On 7",
                "Tulus",
                "Dewa 19",
                "Noah",
                "Hindia",
                "Nadin Amizah",
                "Mahalini",
                "Lagu Galau Indonesia",
                "Dangdut Koplo",
            ] {
                if small_pill_btn(ui, chip, BG_CARD, TEXT_SECONDARY).clicked() {
                    self.online_query = chip.to_string();
                    do_search = true;
                }
            }
        });

        if do_search {
            self.trigger_online_search();
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        if self.online_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Mencari lagu...").color(SPOTIFY_BRIGHT));
            });
            return;
        }
        if let Some(ref err) = self.online_error {
            ui.label(RichText::new(err).color(ACCENT_WARN));
            return;
        }

        let mut play_item: Option<OnlineTrack> = None;
        let mut dl_item: Option<OnlineTrack> = None;

        ScrollArea::vertical().id_salt("online_results").show(ui, |ui| {
            for (idx, item) in self.online_results.iter().enumerate() {
                let row_bg = if idx % 2 == 1 {
                    Color32::from_rgb(23, 23, 23)
                } else {
                    BG_CARD
                };
                Frame::none()
                    .fill(row_bg)
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("▶").strong().color(Color32::BLACK),
                                    )
                                    .fill(SPOTIFY_GREEN)
                                    .rounding(Rounding::same(14.0))
                                    .min_size(Vec2::new(28.0, 28.0)),
                                )
                                .clicked()
                            {
                                play_item = Some(item.clone());
                            }
                            ui.add_space(6.0);
                            let title_w = (ui.available_width() - 230.0).max(200.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(title_w, 34.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&item.title)
                                                .size(13.5)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&item.title);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&item.artist)
                                                .size(11.5)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&item.artist);
                                },
                            );

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if small_pill_btn(
                                    ui,
                                    if on_server {
                                        "+ Simpan ke Server"
                                    } else {
                                        "+ Simpan Lokal"
                                    },
                                    SPOTIFY_GREEN,
                                    Color32::BLACK,
                                )
                                .clicked()
                                {
                                    dl_item = Some(item.clone());
                                }
                                ui.add_space(6.0);
                                let dur = if item.duration_secs > 0 {
                                    format_duration(item.duration_secs)
                                } else {
                                    "--:--".to_string()
                                };
                                ui.label(RichText::new(dur).size(11.5).color(TEXT_MUTED));
                            });
                        });
                    });
                ui.add_space(4.0);
            }
        });

        if let Some(it) = play_item {
            self.trigger_play_online(it);
        }
        if let Some(it) = dl_item {
            self.trigger_download(it);
        }
    }

    fn draw_folders_view(&mut self, ui: &mut egui::Ui) {
        let mode_label = if self.remote.is_some() {
            "Windows Server Folders & Upload"
        } else {
            "Local Music Folders & Portable Import"
        };
        ui.label(
            RichText::new(mode_label)
                .size(24.0)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(10.0);

        // Add Folder Card
        Frame::none()
            .fill(BG_CARD)
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(if self.remote.is_some() {
                        "Add Music Folder Path on Server (e.g. D:\\Music):"
                    } else {
                        "Add Local Music Folder Path (e.g. D:\\Music):"
                    })
                    .strong()
                    .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.add_folder_input)
                            .hint_text("D:\\Music")
                            .desired_width(420.0),
                    );
                    if small_pill_btn(ui, "+ Add Folder", SPOTIFY_GREEN, Color32::BLACK).clicked() {
                        let path = self.add_folder_input.clone();
                        self.add_folder_input.clear();
                        self.handle_folder_add(path);
                    }
                });
            });

        ui.add_space(10.0);

        // Upload / Import Single File Card
        Frame::none()
            .fill(BG_CARD)
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(if self.remote.is_some() {
                        "Upload Audio File from Laptop to Windows Server (or Drag & Drop onto window!)"
                    } else {
                        "Import Audio File into Portable downloads/ (or Drag & Drop onto window!)"
                    })
                    .strong()
                    .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.upload_path_input)
                            .hint_text("C:\\Users\\You\\Downloads\\song.mp3")
                            .desired_width(420.0),
                    );
                    if small_pill_btn(
                        ui,
                        if self.remote.is_some() {
                            "Upload to Server"
                        } else {
                            "Import File"
                        },
                        BG_HOVER,
                        SPOTIFY_BRIGHT,
                    )
                    .clicked()
                    {
                        let p = PathBuf::from(self.upload_path_input.trim().trim_matches('"'));
                        self.upload_path_input.clear();
                        self.import_or_upload_file(p);
                    }
                });
            });

        // Remote 1-Click Server Self-Update Card (only when connected to server!)
        if self.remote.is_some() {
            ui.add_space(10.0);
            Frame::none()
                .fill(Color32::from_rgb(22, 36, 28))
                .rounding(Rounding::same(10.0))
                .stroke(Stroke::new(1.0_f32, SPOTIFY_GREEN))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Update spotlite-server.exe Jarak Jauh (1-Klik / Drag & Drop)")
                            .strong()
                            .color(SPOTIFY_BRIGHT),
                    );
                    ui.label(
                        RichText::new(
                            "Pilih/tarik file spotlite-server.exe terbaru ke jendela ini — server otomatis menukar file & restart diam-diam tanpa perlu buka RDP/CMD!",
                        )
                        .size(11.5)
                        .color(TEXT_SECONDARY),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.server_exe_input)
                                .hint_text("D:\\coding\\rename-this\\target\\release\\spotlite-server.exe")
                                .desired_width(440.0),
                        );
                        if small_pill_btn(
                            ui,
                            "Update Server Sekarang",
                            SPOTIFY_GREEN,
                            Color32::BLACK,
                        )
                        .clicked()
                        {
                            let p = PathBuf::from(self.server_exe_input.trim().trim_matches('"'));
                            self.trigger_server_update(p);
                        }
                    });
                });
        }

        ui.add_space(14.0);
        ui.label(
            RichText::new("Configured Folders:")
                .size(13.0)
                .strong()
                .color(TEXT_SECONDARY),
        );
        ui.add_space(6.0);

        let folders = self.data.folders.clone();
        let mut to_remove: Option<PathBuf> = None;
        ScrollArea::vertical().id_salt("folders_list").show(ui, |ui| {
            for f in &folders {
                Frame::none()
                    .fill(BG_CARD)
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(f.display().to_string()).color(TEXT_PRIMARY));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if small_pill_btn(ui, "Remove", BG_HOVER, ACCENT_LIVE).clicked() {
                                    to_remove = Some(f.clone());
                                }
                            });
                        });
                    });
                ui.add_space(4.0);
            }
        });
        if let Some(f) = to_remove {
            self.handle_folder_remove(f);
        }
    }

    fn draw_player_dock(&mut self, ui: &mut egui::Ui, snap: &AudioSnapshot) {
        let total_w = ui.available_width();
        let left_w = (total_w * 0.30).max(200.0);
        let right_w = (total_w * 0.24).max(170.0);
        let center_w = (total_w - left_w - right_w - 24.0).max(240.0);

        ui.horizontal_centered(|ui| {
            // --- LEFT: Cover Art + Track Info ---
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, 66.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    // 54x54 Cover Art Box
                    let art_rect_size = Vec2::splat(54.0);
                    let tex_opt = self
                        .active_track
                        .as_ref()
                        .and_then(|t| self.art_cache.get(&t.id))
                        .and_then(|o| o.as_ref());

                    if let Some(tex) = tex_opt {
                        ui.add(
                            egui::Image::new((tex.id(), art_rect_size))
                                .rounding(Rounding::same(6.0)),
                        );
                    } else {
                        let (rect, _) = ui.allocate_exact_size(art_rect_size, Sense::hover());
                        ui.painter()
                            .rect_filled(rect, Rounding::same(6.0), Color32::from_rgb(35, 58, 44));
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "♪",
                            egui::FontId::proportional(24.0),
                            SPOTIFY_BRIGHT,
                        );
                    }

                    ui.add_space(10.0);

                    if let Some(track) = self.active_track.clone() {
                        let info_w = (ui.available_width() - 4.0).max(120.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(info_w, 58.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&track.title)
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&track.title);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&track.artist)
                                            .size(11.5)
                                            .color(TEXT_SECONDARY),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&track.artist);
                                ui.horizontal(|ui| {
                                    let liked = self.is_liked(&track.path);
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("♥").color(if liked {
                                                    SPOTIFY_BRIGHT
                                                } else {
                                                    TEXT_MUTED
                                                }),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        self.toggle_like(&track);
                                    }
                                    if snap.buffering {
                                        ui.label(
                                            RichText::new("Buffering...")
                                                .size(10.5)
                                                .color(ACCENT_WARN),
                                        );
                                    } else if snap.is_live {
                                        ui.label(
                                            RichText::new("● LIVE")
                                                .size(10.5)
                                                .strong()
                                                .color(ACCENT_LIVE),
                                        );
                                    }
                                });
                            },
                        );
                    } else {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Nothing playing")
                                    .size(13.0)
                                    .strong()
                                    .color(TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new("Pilih lagu atau klik Cari Lagu +")
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                        });
                    }
                },
            );

            ui.add_space(12.0);

            // --- CENTER: Transport Buttons + Seek Slider ---
            ui.allocate_ui_with_layout(
                Vec2::new(center_w, 66.0),
                Layout::top_down(Align::Center),
                |ui| {
                    ui.horizontal(|ui| {
                        let shf_col = if self.data.shuffle {
                            SPOTIFY_BRIGHT
                        } else {
                            TEXT_MUTED
                        };
                        if ui
                            .add(egui::Button::new(RichText::new("SHF").size(11.0).color(shf_col)).frame(false))
                            .clicked()
                        {
                            self.data.shuffle = !self.data.shuffle;
                            self.save_local_config();
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(egui::Button::new(RichText::new("|<").size(14.0).color(TEXT_PRIMARY)).frame(false))
                            .clicked()
                        {
                            self.play_previous();
                        }
                        ui.add_space(6.0);

                        // Signature Green Circular Play/Pause Button
                        let play_icon = if snap.status == PlaybackStatus::Playing {
                            "||"
                        } else {
                            "▶"
                        };
                        let play_btn = egui::Button::new(
                            RichText::new(play_icon)
                                .size(15.0)
                                .strong()
                                .color(Color32::BLACK),
                        )
                        .fill(SPOTIFY_GREEN)
                        .rounding(Rounding::same(18.0))
                        .min_size(Vec2::splat(34.0));
                        if ui.add(play_btn).clicked() {
                            if snap.status == PlaybackStatus::Stopped {
                                let list = self.visible_tracks();
                                if !list.is_empty() {
                                    self.play_track_in_context(list, 0);
                                }
                            } else {
                                self.audio.toggle_pause();
                            }
                        }

                        ui.add_space(6.0);
                        if ui
                            .add(egui::Button::new(RichText::new(">|").size(14.0).color(TEXT_PRIMARY)).frame(false))
                            .clicked()
                        {
                            self.play_next(false);
                        }
                        ui.add_space(8.0);
                        let rpt_col = if self.data.repeat != RepeatMode::Off {
                            SPOTIFY_BRIGHT
                        } else {
                            TEXT_MUTED
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!("RPT:{}", self.data.repeat.label()))
                                        .size(11.0)
                                        .color(rpt_col),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            self.data.repeat = self.data.repeat.next();
                            self.save_local_config();
                        }

                        // Subtle animated equalizer bars when playing!
                        if snap.status == PlaybackStatus::Playing {
                            ui.add_space(10.0);
                            draw_mini_visualizer(ui);
                        }
                    });

                    ui.add_space(4.0);

                    // Progress / Seek Slider
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format_duration(snap.position_secs))
                                .size(11.0)
                                .color(TEXT_SECONDARY),
                        );

                        if snap.is_live {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("━━━━━━━━  LIVE RADIO STREAM  ━━━━━━━━")
                                    .size(11.0)
                                    .color(SPOTIFY_GREEN),
                            );
                        } else {
                            let max_secs = snap.duration_secs.max(1) as f32;
                            let mut pos_val =
                                self.seek_drag_secs.unwrap_or(snap.position_secs as f32);
                            let slider_w = (center_w - 92.0).max(120.0);
                            ui.spacing_mut().slider_width = slider_w;
                            let resp = ui.add(
                                egui::Slider::new(&mut pos_val, 0.0..=max_secs)
                                    .show_value(false),
                            );
                            if resp.dragged() {
                                self.seek_drag_secs = Some(pos_val);
                            } else if resp.drag_stopped() || resp.clicked() {
                                self.audio.seek_to(pos_val.round() as u64);
                                self.seek_drag_secs = None;
                            }
                            ui.label(
                                RichText::new(format_duration(snap.duration_secs))
                                    .size(11.0)
                                    .color(TEXT_SECONDARY),
                            );
                        }
                    });
                },
            );

            ui.add_space(12.0);

            // --- RIGHT: Volume & Audio Status ---
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, 66.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    let pct = (snap.volume * 100.0).round() as u32;
                    ui.label(
                        RichText::new(if snap.muted {
                            "MUTE".to_string()
                        } else {
                            format!("{:>3}%", pct)
                        })
                        .size(11.5)
                        .color(if snap.muted { ACCENT_LIVE } else { TEXT_SECONDARY }),
                    );

                    let mut vol = snap.volume.clamp(0.0, 1.0);
                    ui.spacing_mut().slider_width = 90.0;
                    if ui
                        .add(egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false))
                        .changed()
                    {
                        self.audio.set_volume(vol);
                        self.data.volume = vol;
                        self.save_local_config();
                    }

                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(if snap.muted { "🔇" } else { "🔊" })
                                    .color(TEXT_PRIMARY),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        self.audio.toggle_mute();
                    }
                },
            );
        });
    }

    fn draw_modals(&mut self, ctx: &egui::Context) {
        // Connect to Windows Server 2012 Modal
        if self.show_server_modal {
            egui::Window::new("Connect to SpotLite Server (Windows Server 2012)")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_min_width(400.0);
                    ui.label(
                        RichText::new(
                            "Enter the address printed by spotlite-server.exe on your Windows Server:",
                        )
                        .color(TEXT_SECONDARY),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.server_url_input)
                            .hint_text("http://103.x.x.x:8787")
                            .desired_width(380.0),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Access Password / Token (if server uses --token):")
                            .color(TEXT_SECONDARY),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.server_token_input)
                            .password(true)
                            .hint_text("(optional)")
                            .desired_width(380.0),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if small_pill_btn(ui, "Connect", SPOTIFY_GREEN, Color32::BLACK).clicked() {
                            let u = self.server_url_input.clone();
                            let t = if self.server_token_input.trim().is_empty() {
                                None
                            } else {
                                Some(self.server_token_input.clone())
                            };
                            self.connect_server(u, t);
                        }
                        if small_pill_btn(ui, "Cancel", BG_HOVER, TEXT_PRIMARY).clicked() {
                            self.show_server_modal = false;
                        }
                    });
                });
        }

        // New Playlist Modal
        if self.show_new_playlist_modal {
            egui::Window::new("Create New Playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_min_width(320.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_playlist_input)
                            .hint_text("My Chill Mix")
                            .desired_width(300.0),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if small_pill_btn(ui, "Create", SPOTIFY_GREEN, Color32::BLACK).clicked() {
                            let name = self.new_playlist_input.clone();
                            self.show_new_playlist_modal = false;
                            self.handle_playlist_op("create", Some(name), None, None);
                        }
                        if small_pill_btn(ui, "Cancel", BG_HOVER, TEXT_PRIMARY).clicked() {
                            self.show_new_playlist_modal = false;
                        }
                    });
                });
        }

        // Rename Playlist Modal
        if let Some((idx, mut buf)) = self.rename_playlist_modal.clone() {
            let mut close = false;
            let mut confirm = false;
            egui::Window::new("Rename Playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_min_width(320.0);
                    ui.add(egui::TextEdit::singleline(&mut buf).desired_width(300.0));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if small_pill_btn(ui, "Save", SPOTIFY_GREEN, Color32::BLACK).clicked() {
                            confirm = true;
                            close = true;
                        }
                        if small_pill_btn(ui, "Cancel", BG_HOVER, TEXT_PRIMARY).clicked() {
                            close = true;
                        }
                    });
                });
            if confirm {
                self.handle_playlist_op("rename", Some(buf.clone()), Some(idx), None);
            }
            self.rename_playlist_modal = if close { None } else { Some((idx, buf)) };
        }

        // Add Track to Playlist Picker Modal
        if let Some(track) = self.add_to_playlist_track.clone() {
            let mut close = false;
            let mut chosen: Option<usize> = None;
            egui::Window::new(format!("Add '{}' to Playlist", truncate_str(&track.title, 28)))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_min_width(300.0);
                    for (i, pl) in self.data.playlists.iter().enumerate() {
                        if small_pill_btn(
                            ui,
                            &format!("{} ({} tracks)", pl.name, pl.tracks.len()),
                            BG_CARD,
                            TEXT_PRIMARY,
                        )
                        .clicked()
                        {
                            chosen = Some(i);
                            close = true;
                        }
                        ui.add_space(4.0);
                    }
                    ui.add_space(6.0);
                    if small_pill_btn(ui, "Close", BG_HOVER, TEXT_SECONDARY).clicked() {
                        close = true;
                    }
                });
            if let Some(pl_idx) = chosen {
                self.handle_playlist_op("add_track", None, Some(pl_idx), Some(track.path));
            }
            if close {
                self.add_to_playlist_track = None;
            }
        }

        // Confirm Permanent Delete Modal
        if let Some(track) = self.confirm_delete_track.clone() {
            let mut close = false;
            let mut confirm = false;
            let on_server = self.remote.is_some();
            egui::Window::new("Hapus Lagu Permanen?")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_min_width(360.0);
                    ui.label(
                        RichText::new(&track.title)
                            .size(14.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(if on_server {
                            "File lagu ini akan dihapus secara permanen dari Windows Server, Liked Songs, dan semua Playlist."
                        } else {
                            "File lagu ini akan dihapus secara permanen dari folder lokal, Liked Songs, dan semua Playlist."
                        })
                        .size(12.0)
                        .color(TEXT_SECONDARY),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if small_pill_btn(ui, "  Hapus Permanen  ", ACCENT_LIVE, Color32::WHITE)
                            .clicked()
                        {
                            confirm = true;
                            close = true;
                        }
                        if small_pill_btn(ui, "  Batal  ", BG_HOVER, TEXT_PRIMARY).clicked() {
                            close = true;
                        }
                    });
                });
            if close {
                self.confirm_delete_track = None;
            }
            if confirm {
                self.trigger_delete_track(track);
            }
        }
    }
}

fn configure_spotify_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_CARD;
    visuals.panel_fill = BG_MAIN;
    visuals.extreme_bg_color = BG_SIDEBAR;
    visuals.selection.bg_fill = SPOTIFY_GREEN;
    visuals.selection.stroke = Stroke::new(1.0_f32, SPOTIFY_BRIGHT);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = BG_CARD;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.bg_fill = SPOTIFY_GREEN;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::BLACK);
    ctx.set_visuals(visuals);
}

fn small_pill_btn(
    ui: &mut egui::Ui,
    label: &str,
    fill: Color32,
    text_color: Color32,
) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(text_color).strong())
            .fill(fill)
            .rounding(Rounding::same(14.0)),
    )
}

fn draw_mini_visualizer(ui: &mut egui::Ui) {
    let t = ui.input(|i| i.time);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(26.0, 18.0), Sense::hover());
    for i in 0..5 {
        let phase = t * (4.5 + i as f64 * 1.1) + i as f64 * 1.3;
        let h = ((phase.sin() * 0.5 + 0.5) as f32 * 14.0).max(3.0);
        let x = rect.min.x + i as f32 * 5.0;
        let bar = egui::Rect::from_min_max(
            egui::pos2(x, rect.max.y - h),
            egui::pos2(x + 3.0, rect.max.y),
        );
        ui.painter()
            .rect_filled(bar, Rounding::same(1.5), SPOTIFY_BRIGHT);
    }
}

fn fetch_image_bytes(url: &str) -> Option<Vec<u8>> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(8))
        .build();
    let resp = agent.get(url).call().ok()?;
    let mut buf = Vec::new();
    use std::io::Read;
    resp.into_reader().take(2 * 1024 * 1024).read_to_end(&mut buf).ok()?;
    if buf.is_empty() {
        None
    } else {
        Some(buf)
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else if max_chars <= 3 {
        s.chars().take(max_chars).collect()
    } else {
        let mut out: String = s.chars().take(max_chars - 3).collect();
        out.push_str("...");
        out
    }
}
