use crate::audio::{AudioEngine, AudioSnapshot, PlaybackStatus};
use crate::library::{self, ScanStats};
use crate::model::{
    paths_equal, PersistedData, Playlist, RepeatMode, Rng64, SortField, Track,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavItem {
    AllSongs,
    LikedSongs,
    Queue,
    Folders,
    Playlist(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Main,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
    AddFolder,
    NewPlaylist,
    RenamePlaylist(usize),
    AddToPlaylist { track_path: PathBuf, selected: usize },
    Help,
}

/// Interactive hit regions recorded during rendering for mouse support.
#[derive(Debug, Default, Clone)]
pub struct UiRegions {
    pub sidebar: Rect,
    pub main_list: Rect,
    pub main_table_body: Rect,
    pub progress_bar: Rect,
    pub volume_bar: Rect,
    pub btn_prev: Rect,
    pub btn_play: Rect,
    pub btn_next: Rect,
    pub search_bar: Rect,
}

pub struct App {
    pub data_path: PathBuf,
    pub data: PersistedData,
    pub tracks: Vec<Track>,
    pub audio: AudioEngine,
    pub ascii_mode: bool,

    pub focus: Focus,
    pub nav: NavItem,
    pub sidebar_index: usize,
    pub main_index: usize,
    pub main_scroll: usize,

    pub input_mode: InputMode,
    pub input_buffer: String,
    pub search_query: String,

    pub queue: VecDeque<PathBuf>,
    pub play_context: Vec<PathBuf>,
    pub context_cursor: usize,
    pub history: Vec<PathBuf>,

    pub active_generation: u64,
    pub handled_finish_generation: u64,
    pub last_audio_error: Option<String>,

    pub status_message: Option<(String, Instant)>,
    pub should_quit: bool,
    pub dirty_config: bool,
    pub regions: UiRegions,

    rng: Rng64,
    last_click: Option<(usize, Instant)>,
}

impl App {
    pub fn new(
        data_path: PathBuf,
        cli_folders: Vec<PathBuf>,
        ascii_mode: bool,
        audio: AudioEngine,
    ) -> Self {
        let mut data = library::load_data(&data_path);
        let mut dirty_config = false;

        // Add any folders passed via CLI arguments
        for folder in cli_folders {
            let resolved = folder.canonicalize().unwrap_or(folder);
            if !data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                data.folders.push(resolved);
                dirty_config = true;
            }
        }

        // First-run convenience: auto-add user's default Music folder if it exists
        if data.folders.is_empty() {
            if let Some(music_dir) = library::default_music_dir() {
                data.folders.push(music_dir);
                dirty_config = true;
            }
        }

        let (local_tracks, stats) = library::scan_folders(&data.folders, &data.cached_tracks);
        if stats.newly_parsed > 0 || local_tracks.len() != data.cached_tracks.len() {
            data.cached_tracks = local_tracks.clone();
            dirty_config = true;
        }
        let tracks = library::merge_tracks(local_tracks, &data.saved_streams);

        let mut app = Self {
            data_path,
            data,
            tracks,
            audio,
            ascii_mode,
            focus: Focus::Main,
            nav: NavItem::AllSongs,
            sidebar_index: 0,
            main_index: 0,
            main_scroll: 0,
            input_mode: InputMode::Normal,
            input_buffer: String::new(),
            search_query: String::new(),
            queue: VecDeque::new(),
            play_context: Vec::new(),
            context_cursor: 0,
            history: Vec::new(),
            active_generation: 0,
            handled_finish_generation: 0,
            last_audio_error: None,
            status_message: None,
            should_quit: false,
            dirty_config,
            regions: UiRegions::default(),
            rng: Rng64::from_time(),
            last_click: None,
        };

        app.sort_tracks();
        app.set_scan_status(&stats);
        if app.dirty_config {
            app.save_config();
        }
        app
    }

    fn set_scan_status(&mut self, stats: &ScanStats) {
        if self.data.folders.is_empty() {
            self.set_status("Welcome to SpotLite! Press [f] to add a music folder or [?] for help.");
        } else if stats.total == 0 {
            self.set_status("No audio files found yet. Press [f] to add a music folder.");
        } else {
            self.set_status(format!(
                "Loaded {} tracks ({} cached, {} scanned) in {}ms",
                stats.total, stats.from_cache, stats.newly_parsed, stats.elapsed_ms
            ));
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_message = Some((msg.into(), Instant::now()));
    }

    pub fn active_status(&self) -> Option<&str> {
        self.status_message.as_ref().and_then(|(msg, ts)| {
            if ts.elapsed() < Duration::from_secs(6) {
                Some(msg.as_str())
            } else {
                None
            }
        })
    }

    pub fn save_config(&mut self) {
        self.data.cached_tracks = self
            .tracks
            .iter()
            .filter(|t| !t.is_online())
            .cloned()
            .collect();
        if let Err(e) = library::save_data(&self.data_path, &self.data) {
            self.set_status(format!("Warning: could not save config: {}", e));
        } else {
            self.dirty_config = false;
        }
    }

    pub fn rescan_library(&mut self) {
        let (local, stats) = library::scan_folders(&self.data.folders, &self.tracks);
        self.tracks = library::merge_tracks(local, &self.data.saved_streams);
        self.sort_tracks();
        self.clamp_main_selection();
        self.dirty_config = true;
        self.save_config();
        self.set_scan_status(&stats);
    }

    pub fn sort_tracks(&mut self) {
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
                    .then_with(|| a.album.to_lowercase().cmp(&b.album.to_lowercase()))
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

    /// Build the ordered list of sidebar items.
    pub fn sidebar_items(&self) -> Vec<NavItem> {
        let mut items = vec![
            NavItem::AllSongs,
            NavItem::LikedSongs,
            NavItem::Queue,
            NavItem::Folders,
        ];
        for i in 0..self.data.playlists.len() {
            items.push(NavItem::Playlist(i));
        }
        items
    }

    pub fn find_track(&self, path: &Path) -> Option<&Track> {
        self.tracks.iter().find(|t| paths_equal(&t.path, path))
    }

    pub fn is_liked(&self, path: &Path) -> bool {
        self.data.liked.iter().any(|p| paths_equal(p, path))
    }

    pub fn toggle_like(&mut self, path: &Path) {
        if let Some(pos) = self.data.liked.iter().position(|p| paths_equal(p, path)) {
            self.data.liked.remove(pos);
            let name = self
                .find_track(path)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Track".into());
            self.set_status(format!("Removed from Liked Songs: {}", name));
        } else {
            self.data.liked.push(path.to_path_buf());
            let name = self
                .find_track(path)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Track".into());
            self.set_status(format!("Added to Liked Songs: {}", name));
        }
        self.dirty_config = true;
        self.save_config();
        self.clamp_main_selection();
    }

    /// Return the visible tracks for track-based views (filtered by search query).
    pub fn visible_tracks(&self) -> Vec<&Track> {
        let q = self.search_query.trim().to_lowercase();
        match self.nav {
            NavItem::AllSongs => self
                .tracks
                .iter()
                .filter(|t| t.matches_query(&q))
                .collect(),
            NavItem::LikedSongs => self
                .tracks
                .iter()
                .filter(|t| self.is_liked(&t.path) && t.matches_query(&q))
                .collect(),
            NavItem::Playlist(idx) => {
                let Some(pl) = self.data.playlists.get(idx) else {
                    return Vec::new();
                };
                pl.tracks
                    .iter()
                    .filter_map(|p| self.find_track(p))
                    .filter(|t| t.matches_query(&q))
                    .collect()
            }
            NavItem::Queue => self
                .queue
                .iter()
                .filter_map(|p| self.find_track(p))
                .filter(|t| t.matches_query(&q))
                .collect(),
            NavItem::Folders => Vec::new(),
        }
    }

    pub fn main_item_count(&self) -> usize {
        match self.nav {
            NavItem::Folders => self.data.folders.len(),
            _ => self.visible_tracks().len(),
        }
    }

    pub fn clamp_main_selection(&mut self) {
        let count = self.main_item_count();
        if count == 0 {
            self.main_index = 0;
            self.main_scroll = 0;
        } else if self.main_index >= count {
            self.main_index = count - 1;
        }
    }

    pub fn current_track(&self, snap: &AudioSnapshot) -> Option<&Track> {
        snap.current_path.as_deref().and_then(|p| self.find_track(p))
    }

    /// Play a specific track and rebuild the active playback context from the current view.
    pub fn play_from_current_view(&mut self, index: usize) {
        if self.nav == NavItem::Queue {
            let paths: Vec<PathBuf> = self
                .visible_tracks()
                .into_iter()
                .map(|t| t.path.clone())
                .collect();
            if let Some(target) = paths.get(index).cloned() {
                if let Some(q_pos) = self.queue.iter().position(|p| paths_equal(p, &target)) {
                    self.queue.remove(q_pos);
                }
                self.start_track(target, true);
                self.clamp_main_selection();
            }
            return;
        }

        let paths: Vec<PathBuf> = self
            .visible_tracks()
            .into_iter()
            .map(|t| t.path.clone())
            .collect();
        let Some(selected_path) = paths.get(index).cloned() else {
            return;
        };

        self.rebuild_play_context(paths, &selected_path);
        self.start_track(selected_path, true);
    }

    fn rebuild_play_context(&mut self, mut paths: Vec<PathBuf>, anchor: &Path) {
        if self.data.shuffle {
            self.rng.shuffle(&mut paths);
            if let Some(pos) = paths.iter().position(|p| paths_equal(p, anchor)) {
                paths.swap(0, pos);
            }
            self.play_context = paths;
            self.context_cursor = 0;
        } else {
            let pos = paths
                .iter()
                .position(|p| paths_equal(p, anchor))
                .unwrap_or(0);
            self.play_context = paths;
            self.context_cursor = pos;
        }
    }

    fn start_track(&mut self, path: PathBuf, push_previous_to_history: bool) {
        if push_previous_to_history {
            let snap = self.audio.snapshot();
            if let Some(prev) = snap.current_path {
                if !paths_equal(&prev, &path) {
                    self.history.push(prev);
                    if self.history.len() > 200 {
                        self.history.remove(0);
                    }
                }
            }
        }
        let (title, track_opt) = match self.find_track(&path).cloned() {
            Some(t) => (t.title.clone(), Some(t)),
            None => (path.display().to_string(), None),
        };
        self.active_generation = if let Some(t) = track_opt {
            self.audio.play_track(&t)
        } else {
            self.audio.play(path, 0)
        };
        self.set_status(format!("Playing: {}", title));
    }

    pub fn play_next(&mut self, auto_advance: bool) {
        let snap = self.audio.snapshot();

        // Repeat One: replay current track automatically on end-of-track
        if auto_advance && self.data.repeat == RepeatMode::One {
            if let Some(cur) = snap.current_path {
                self.start_track(cur, false);
                return;
            }
        }

        // Priority 1: explicit Play Queue (just like Spotify)
        if let Some(queued) = self.queue.pop_front() {
            self.start_track(queued, true);
            if self.nav == NavItem::Queue {
                self.clamp_main_selection();
            }
            return;
        }

        // Priority 2: current play context
        if self.play_context.is_empty() {
            let fallback: Vec<PathBuf> = self.tracks.iter().map(|t| t.path.clone()).collect();
            if fallback.is_empty() {
                return;
            }
            self.play_context = fallback;
            if self.data.shuffle {
                self.rng.shuffle(&mut self.play_context);
            }
            self.context_cursor = 0;
            let next = self.play_context[0].clone();
            self.start_track(next, true);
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
        } else {
            self.set_status("End of playlist.");
        }
    }

    pub fn play_previous(&mut self) {
        let snap = self.audio.snapshot();
        // Spotify behavior: if played > 3 seconds, restart current track first
        if snap.status != PlaybackStatus::Stopped && snap.position_secs > 3 {
            self.audio.seek_to(0);
            self.set_status("Restarted current track");
            return;
        }

        if let Some(prev) = self.history.pop() {
            if let Some(pos) = self.play_context.iter().position(|p| paths_equal(p, &prev)) {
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

    pub fn toggle_shuffle(&mut self) {
        self.data.shuffle = !self.data.shuffle;
        let snap = self.audio.snapshot();
        if let Some(cur) = snap.current_path {
            if !self.play_context.is_empty() {
                if self.data.shuffle {
                    self.rng.shuffle(&mut self.play_context);
                    if let Some(pos) = self.play_context.iter().position(|p| paths_equal(p, &cur)) {
                        self.play_context.swap(0, pos);
                    }
                    self.context_cursor = 0;
                } else {
                    // Restore library order for current context
                    let cur_paths: Vec<PathBuf> =
                        self.tracks.iter().map(|t| t.path.clone()).collect();
                    let pos = cur_paths
                        .iter()
                        .position(|p| paths_equal(p, &cur))
                        .unwrap_or(0);
                    self.play_context = cur_paths;
                    self.context_cursor = pos;
                }
            }
        }
        self.dirty_config = true;
        self.save_config();
        self.set_status(if self.data.shuffle {
            "Shuffle: ON"
        } else {
            "Shuffle: OFF"
        });
    }

    pub fn cycle_repeat(&mut self) {
        self.data.repeat = self.data.repeat.next();
        self.dirty_config = true;
        self.save_config();
        self.set_status(format!("Repeat: {}", self.data.repeat.label()));
    }

    /// Called periodically from the main loop to handle track auto-advance & audio errors.
    pub fn tick(&mut self) {
        let snap = self.audio.snapshot();

        if snap.last_error != self.last_audio_error {
            self.last_audio_error = snap.last_error.clone();
            if let Some(ref err) = snap.last_error {
                self.set_status(format!("Audio: {}", err));
            }
        }

        if self.active_generation != 0
            && snap.finished_generation == self.active_generation
            && self.handled_finish_generation != self.active_generation
        {
            self.handled_finish_generation = self.active_generation;
            self.play_next(true);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        // Ctrl+C always quits cleanly
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match self.input_mode.clone() {
            InputMode::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter | KeyCode::F(1)
                ) {
                    self.input_mode = InputMode::Normal;
                }
            }
            InputMode::Search => self.handle_search_key(key),
            InputMode::AddFolder => self.handle_text_modal_key(key, TextModalAction::AddFolder),
            InputMode::NewPlaylist => self.handle_text_modal_key(key, TextModalAction::NewPlaylist),
            InputMode::RenamePlaylist(idx) => {
                self.handle_text_modal_key(key, TextModalAction::RenamePlaylist(idx))
            }
            InputMode::AddToPlaylist {
                track_path,
                selected,
            } => self.handle_add_to_playlist_key(key, track_path, selected),
            InputMode::Normal => self.handle_normal_key(key),
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.search_query.clear();
                self.input_mode = InputMode::Normal;
                self.clamp_main_selection();
            }
            KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
                self.focus = Focus::Main;
                self.clamp_main_selection();
            }
            KeyCode::Backspace => {
                self.search_query.pop();
                self.main_index = 0;
                self.main_scroll = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_query.push(c);
                self.main_index = 0;
                self.main_scroll = 0;
            }
            _ => {}
        }
    }

    fn handle_text_modal_key(&mut self, key: KeyEvent, action: TextModalAction) {
        match key.code {
            KeyCode::Esc => {
                self.input_buffer.clear();
                self.input_mode = InputMode::Normal;
            }
            KeyCode::Backspace => {
                self.input_buffer.pop();
            }
            KeyCode::Enter => {
                let raw = self.input_buffer.trim().trim_matches('"').to_string();
                self.input_buffer.clear();
                self.input_mode = InputMode::Normal;
                if raw.is_empty() {
                    return;
                }
                match action {
                    TextModalAction::AddFolder => {
                        let path = PathBuf::from(&raw);
                        if !path.exists() {
                            self.set_status(format!("Path does not exist: {}", raw));
                            return;
                        }
                        let resolved = path.canonicalize().unwrap_or(path);
                        if self.data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                            self.set_status("Folder is already in library.");
                            return;
                        }
                        self.data.folders.push(resolved);
                        self.rescan_library();
                    }
                    TextModalAction::NewPlaylist => {
                        if self
                            .data
                            .playlists
                            .iter()
                            .any(|p| p.name.eq_ignore_ascii_case(&raw))
                        {
                            self.set_status(format!("Playlist '{}' already exists.", raw));
                            return;
                        }
                        self.data.playlists.push(Playlist {
                            name: raw.clone(),
                            tracks: Vec::new(),
                        });
                        let new_idx = self.data.playlists.len() - 1;
                        self.nav = NavItem::Playlist(new_idx);
                        self.sidebar_index = 4 + new_idx;
                        self.main_index = 0;
                        self.dirty_config = true;
                        self.save_config();
                        self.set_status(format!("Created playlist '{}'", raw));
                    }
                    TextModalAction::RenamePlaylist(idx) => {
                        if let Some(pl) = self.data.playlists.get_mut(idx) {
                            pl.name = raw.clone();
                            self.dirty_config = true;
                            self.save_config();
                            self.set_status(format!("Renamed playlist to '{}'", raw));
                        }
                    }
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input_buffer.push(c);
            }
            _ => {}
        }
    }

    fn handle_add_to_playlist_key(&mut self, key: KeyEvent, track_path: PathBuf, selected: usize) {
        let count = self.data.playlists.len();
        if count == 0 {
            self.input_mode = InputMode::NewPlaylist;
            self.input_buffer.clear();
            self.set_status("No playlists yet — enter a name for your first playlist!");
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.input_mode = InputMode::Normal;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let next = selected.saturating_sub(1);
                self.input_mode = InputMode::AddToPlaylist {
                    track_path,
                    selected: next,
                };
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let next = (selected + 1).min(count - 1);
                self.input_mode = InputMode::AddToPlaylist {
                    track_path,
                    selected: next,
                };
            }
            KeyCode::Enter => {
                if let Some(pl) = self.data.playlists.get_mut(selected) {
                    let name = pl.name.clone();
                    if pl.tracks.iter().any(|p| paths_equal(p, &track_path)) {
                        self.set_status(format!("Already in playlist '{}'", name));
                    } else {
                        pl.tracks.push(track_path);
                        self.dirty_config = true;
                        self.save_config();
                        self.set_status(format!("Added to playlist '{}'", name));
                    }
                }
                self.input_mode = InputMode::Normal;
            }
            _ => {}
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') | KeyCode::F(10) => {
                self.should_quit = true;
            }
            KeyCode::Char('?') | KeyCode::F(1) => {
                self.input_mode = InputMode::Help;
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::Main,
                    Focus::Main => Focus::Sidebar,
                };
            }
            // Quick view switching
            KeyCode::Char('1') => self.select_sidebar_index(0),
            KeyCode::Char('2') => self.select_sidebar_index(1),
            KeyCode::Char('3') => self.select_sidebar_index(2),
            KeyCode::Char('4') => self.select_sidebar_index(3),

            // Navigation
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home | KeyCode::Char('g') => self.jump_selection(true),
            KeyCode::End | KeyCode::Char('G') => self.jump_selection(false),

            // Activate selection
            KeyCode::Enter => match self.focus {
                Focus::Sidebar => {
                    self.select_sidebar_index(self.sidebar_index);
                    self.focus = Focus::Main;
                }
                Focus::Main => {
                    if self.nav != NavItem::Folders && self.main_item_count() > 0 {
                        self.play_from_current_view(self.main_index);
                    }
                }
            },

            // Playback controls
            KeyCode::Char(' ') => {
                let snap = self.audio.snapshot();
                if snap.status == PlaybackStatus::Stopped {
                    if self.nav != NavItem::Folders && self.main_item_count() > 0 {
                        self.play_from_current_view(self.main_index);
                    } else if !self.tracks.is_empty() {
                        let first = self.tracks[0].path.clone();
                        self.start_track(first, true);
                    }
                } else {
                    self.audio.toggle_pause();
                }
            }
            KeyCode::Char('x') => {
                self.audio.stop();
                self.set_status("Stopped playback");
            }
            KeyCode::Char('>') | KeyCode::Char('N') => self.play_next(false),
            KeyCode::Char('<') | KeyCode::Char('P') => self.play_previous(),
            KeyCode::Right => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.play_next(false);
                } else {
                    self.audio.seek_relative(5);
                }
            }
            KeyCode::Left => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.play_previous();
                } else {
                    self.audio.seek_relative(-5);
                }
            }
            KeyCode::Char(']') => self.audio.seek_relative(15),
            KeyCode::Char('[') => self.audio.seek_relative(-15),

            // Volume
            KeyCode::Char('+') | KeyCode::Char('=') => {
                let v = self.audio.adjust_volume(0.05);
                self.data.volume = v;
                self.dirty_config = true;
                self.set_status(format!("Volume: {}%", (v * 100.0).round() as u32));
            }
            KeyCode::Char('-') | KeyCode::Char('_') => {
                let v = self.audio.adjust_volume(-0.05);
                self.data.volume = v;
                self.dirty_config = true;
                self.set_status(format!("Volume: {}%", (v * 100.0).round() as u32));
            }
            KeyCode::Char('m') => {
                self.audio.toggle_mute();
            }

            // Shuffle & Repeat
            KeyCode::Char('s') => self.toggle_shuffle(),
            KeyCode::Char('r') => self.cycle_repeat(),

            // Search
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Search;
            }
            KeyCode::Esc => {
                if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.clamp_main_selection();
                    self.set_status("Cleared search filter");
                }
            }

            // Like selected or currently playing track
            KeyCode::Char('l') => {
                let target = self.selected_track_path().or_else(|| self.audio.snapshot().current_path);
                if let Some(p) = target {
                    self.toggle_like(&p);
                }
            }

            // Enqueue selected track
            KeyCode::Char('e') => {
                if let Some(p) = self.selected_track_path() {
                    let title = self
                        .find_track(&p)
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| "Track".into());
                    self.queue.push_back(p);
                    self.set_status(format!("Added to Queue: {} ({} queued)", title, self.queue.len()));
                }
            }

            // Add selected track to playlist
            KeyCode::Char('a') => {
                if let Some(p) = self.selected_track_path() {
                    if self.data.playlists.is_empty() {
                        self.input_mode = InputMode::NewPlaylist;
                        self.input_buffer.clear();
                        self.set_status("Create a playlist first (press Enter to confirm)");
                    } else {
                        self.input_mode = InputMode::AddToPlaylist {
                            track_path: p,
                            selected: 0,
                        };
                    }
                }
            }

            // New Playlist / Rename Playlist / Add Folder
            KeyCode::Char('n') => {
                self.input_buffer.clear();
                self.input_mode = InputMode::NewPlaylist;
            }
            KeyCode::Char('E') => {
                if let NavItem::Playlist(idx) = self.nav {
                    if let Some(pl) = self.data.playlists.get(idx) {
                        self.input_buffer = pl.name.clone();
                        self.input_mode = InputMode::RenamePlaylist(idx);
                    }
                }
            }
            KeyCode::Char('f') => {
                self.input_buffer.clear();
                self.input_mode = InputMode::AddFolder;
            }

            // Rescan library / Reconnect audio
            KeyCode::Char('R') | KeyCode::F(5) => self.rescan_library(),
            KeyCode::Char('A') => {
                self.audio.reconnect();
                self.set_status("Reconnecting audio output device...");
            }

            // Sorting
            KeyCode::Char('o') => {
                self.data.sort_field = self.data.sort_field.next();
                self.sort_tracks();
                self.dirty_config = true;
                self.save_config();
                self.set_status(format!(
                    "Sorted by {} ({})",
                    self.data.sort_field.label(),
                    if self.data.sort_asc { "ASC" } else { "DESC" }
                ));
            }
            KeyCode::Char('O') => {
                self.data.sort_asc = !self.data.sort_asc;
                self.sort_tracks();
                self.dirty_config = true;
                self.save_config();
                self.set_status(format!(
                    "Sorted by {} ({})",
                    self.data.sort_field.label(),
                    if self.data.sort_asc { "ASC" } else { "DESC" }
                ));
            }

            // Clear queue
            KeyCode::Char('C') => {
                if !self.queue.is_empty() {
                    self.queue.clear();
                    self.clamp_main_selection();
                    self.set_status("Cleared Play Queue");
                }
            }

            // Delete selected item
            KeyCode::Char('d') | KeyCode::Delete => self.delete_selected(),

            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.input_mode != InputMode::Normal {
            return;
        }
        let x = mouse.column;
        let y = mouse.row;

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if rect_contains(self.regions.sidebar, x, y) {
                    self.focus = Focus::Sidebar;
                    self.move_selection(-1);
                } else if rect_contains(self.regions.main_list, x, y) {
                    self.focus = Focus::Main;
                    self.move_selection(-3);
                }
            }
            MouseEventKind::ScrollDown => {
                if rect_contains(self.regions.sidebar, x, y) {
                    self.focus = Focus::Sidebar;
                    self.move_selection(1);
                } else if rect_contains(self.regions.main_list, x, y) {
                    self.focus = Focus::Main;
                    self.move_selection(3);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // Click Search Bar
                if rect_contains(self.regions.search_bar, x, y) {
                    self.input_mode = InputMode::Search;
                    return;
                }
                // Click Player Controls
                if rect_contains(self.regions.btn_prev, x, y) {
                    self.play_previous();
                    return;
                }
                if rect_contains(self.regions.btn_play, x, y) {
                    let snap = self.audio.snapshot();
                    if snap.status == PlaybackStatus::Stopped && self.main_item_count() > 0 && self.nav != NavItem::Folders {
                        self.play_from_current_view(self.main_index);
                    } else {
                        self.audio.toggle_pause();
                    }
                    return;
                }
                if rect_contains(self.regions.btn_next, x, y) {
                    self.play_next(false);
                    return;
                }
                // Click Progress Bar to seek
                if rect_contains(self.regions.progress_bar, x, y) && self.regions.progress_bar.width > 0 {
                    let snap = self.audio.snapshot();
                    if snap.duration_secs > 0 {
                        let rel = x.saturating_sub(self.regions.progress_bar.x) as f64
                            / self.regions.progress_bar.width as f64;
                        let target = (rel * snap.duration_secs as f64).round() as u64;
                        self.audio.seek_to(target);
                    }
                    return;
                }
                // Click Volume Bar
                if rect_contains(self.regions.volume_bar, x, y) && self.regions.volume_bar.width > 0 {
                    let rel = (x.saturating_sub(self.regions.volume_bar.x) + 1) as f32
                        / self.regions.volume_bar.width as f32;
                    let v = (rel.clamp(0.0, 1.0) * 100.0).round() / 100.0;
                    self.audio.set_volume(v);
                    self.data.volume = v;
                    self.dirty_config = true;
                    return;
                }
                // Click Sidebar
                if rect_contains(self.regions.sidebar, x, y) {
                    self.focus = Focus::Sidebar;
                    let rel_y = y.saturating_sub(self.regions.sidebar.y + 1) as usize;
                    // Row 0..4 are LIBRARY items; row 4 is spacer/PLAYLISTS header; 6+ are playlists
                    if rel_y < 4 {
                        self.select_sidebar_index(rel_y);
                    } else if rel_y >= 6 {
                        let pl_idx = rel_y - 6;
                        if pl_idx < self.data.playlists.len() {
                            self.select_sidebar_index(4 + pl_idx);
                        }
                    }
                    return;
                }
                // Click Main Track Table
                if rect_contains(self.regions.main_table_body, x, y) {
                    self.focus = Focus::Main;
                    let row = y.saturating_sub(self.regions.main_table_body.y) as usize;
                    let idx = self.main_scroll + row;
                    if idx < self.main_item_count() {
                        let now = Instant::now();
                        let is_double = self
                            .last_click
                            .map(|(prev_idx, ts)| {
                                prev_idx == idx && now.duration_since(ts) < Duration::from_millis(450)
                            })
                            .unwrap_or(false);
                        self.main_index = idx;
                        self.last_click = Some((idx, now));
                        if is_double && self.nav != NavItem::Folders {
                            self.play_from_current_view(idx);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn selected_track_path(&self) -> Option<PathBuf> {
        if self.nav == NavItem::Folders {
            return None;
        }
        self.visible_tracks()
            .get(self.main_index)
            .map(|t| t.path.clone())
    }

    pub fn select_sidebar_index(&mut self, idx: usize) {
        let items = self.sidebar_items();
        if let Some(&item) = items.get(idx) {
            self.sidebar_index = idx;
            self.nav = item;
            self.main_index = 0;
            self.main_scroll = 0;
        }
    }

    fn move_selection(&mut self, delta: isize) {
        match self.focus {
            Focus::Sidebar => {
                let len = self.sidebar_items().len();
                if len == 0 {
                    return;
                }
                let next = (self.sidebar_index as isize + delta).clamp(0, (len - 1) as isize) as usize;
                self.select_sidebar_index(next);
            }
            Focus::Main => {
                let len = self.main_item_count();
                if len == 0 {
                    return;
                }
                self.main_index =
                    (self.main_index as isize + delta).clamp(0, (len - 1) as isize) as usize;
            }
        }
    }

    fn jump_selection(&mut self, top: bool) {
        match self.focus {
            Focus::Sidebar => {
                let len = self.sidebar_items().len();
                if len > 0 {
                    self.select_sidebar_index(if top { 0 } else { len - 1 });
                }
            }
            Focus::Main => {
                let len = self.main_item_count();
                if len > 0 {
                    self.main_index = if top { 0 } else { len - 1 };
                }
            }
        }
    }

    fn delete_selected(&mut self) {
        if self.focus == Focus::Sidebar {
            if let NavItem::Playlist(idx) = self.nav {
                if idx < self.data.playlists.len() {
                    let removed = self.data.playlists.remove(idx);
                    self.select_sidebar_index(0);
                    self.dirty_config = true;
                    self.save_config();
                    self.set_status(format!("Deleted playlist '{}'", removed.name));
                }
            }
            return;
        }

        match self.nav {
            NavItem::Folders => {
                if self.main_index < self.data.folders.len() {
                    let removed = self.data.folders.remove(self.main_index);
                    self.rescan_library();
                    self.set_status(format!("Removed folder: {}", removed.display()));
                }
            }
            NavItem::Queue => {
                if let Some(target) = self.selected_track_path() {
                    if let Some(pos) = self.queue.iter().position(|p| paths_equal(p, &target)) {
                        self.queue.remove(pos);
                        self.clamp_main_selection();
                        self.set_status("Removed track from Queue");
                    }
                }
            }
            NavItem::Playlist(idx) => {
                if let Some(target) = self.selected_track_path() {
                    if let Some(pl) = self.data.playlists.get_mut(idx) {
                        if let Some(pos) = pl.tracks.iter().position(|p| paths_equal(p, &target)) {
                            pl.tracks.remove(pos);
                            let name = pl.name.clone();
                            self.dirty_config = true;
                            self.save_config();
                            self.clamp_main_selection();
                            self.set_status(format!("Removed track from '{}'", name));
                        }
                    }
                }
            }
            NavItem::LikedSongs => {
                if let Some(target) = self.selected_track_path() {
                    self.toggle_like(&target);
                }
            }
            NavItem::AllSongs => {
                self.set_status("Use [f]/Folders to manage music directories.");
            }
        }
    }
}

enum TextModalAction {
    AddFolder,
    NewPlaylist,
    RenamePlaylist(usize),
}

fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.x.saturating_add(rect.width)
        && y >= rect.y
        && y < rect.y.saturating_add(rect.height)
}
