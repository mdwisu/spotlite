use crate::library;
use crate::model::{
    clean_path_buf, normalize_path_key, paths_equal, LibraryPayload, OnlineTrack, PersistedData,
    Playlist, ServerInfo, Track,
};
use crate::online;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const MAX_UPLOAD_BYTES: u64 = 150 * 1024 * 1024; // 150 MB safety cap
const MAX_SERVER_BIN_BYTES: u64 = 30 * 1024 * 1024; // 30 MB max for server self-update binary

#[derive(Debug, Clone)]
pub struct RestartConfig {
    pub host: String,
    pub port: u16,
    pub read_only: bool,
}

impl Default for RestartConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8787,
            read_only: false,
        }
    }
}

pub struct ServerState {
    pub data_path: PathBuf,
    pub downloads_dir: PathBuf,
    pub data: PersistedData,
    pub tracks: Vec<Track>,
    pub api_token: Option<String>,
    pub read_only: bool,
    pub restart_cfg: RestartConfig,
}

impl ServerState {
    pub fn load(
        data_path: PathBuf,
        cli_folders: Vec<PathBuf>,
        cli_token: Option<String>,
        read_only: bool,
    ) -> Self {
        let downloads_dir = library::resolve_downloads_dir(&data_path);
        let mut data = library::load_data(&data_path);
        let mut dirty = false;

        if let Some(tok) = cli_token {
            let clean = tok.trim().to_string();
            let next = if clean.is_empty() { None } else { Some(clean) };
            if data.api_token != next {
                data.api_token = next;
                dirty = true;
            }
        }

        for folder in cli_folders {
            let resolved = clean_path_buf(folder.canonicalize().unwrap_or(folder));
            if !data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                data.folders.push(resolved);
                dirty = true;
            }
        }

        // Clean & deduplicate existing folders (removing redundant \\?\ prefixes or subfolders)
        let prev_len = data.folders.len();
        let mut deduped_folders: Vec<PathBuf> = Vec::new();
        for f in data.folders.drain(..) {
            let cleaned = clean_path_buf(f);
            if !deduped_folders.iter().any(|x| paths_equal(x, &cleaned)) {
                deduped_folders.push(cleaned);
            }
        }
        data.folders = deduped_folders;
        if data.folders.len() != prev_len {
            dirty = true;
        }

        // Portable convenience: automatically include the folder where spotlite_data.json lives (e.g. D:\music)!
        if let Some(base_dir) = data_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        {
            let resolved = clean_path_buf(
                base_dir
                    .canonicalize()
                    .unwrap_or_else(|_| base_dir.to_path_buf()),
            );
            if !data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                data.folders.push(resolved);
                dirty = true;
            }
        }

        // Only add downloads_dir separately if no existing parent folder already covers it
        let downloads_clean = clean_path_buf(
            downloads_dir
                .canonicalize()
                .unwrap_or_else(|_| downloads_dir.clone()),
        );
        if downloads_clean.is_dir() && !is_covered_by_folders(&downloads_clean, &data.folders) {
            data.folders.push(downloads_clean);
            dirty = true;
        }

        if data.folders.is_empty() {
            if let Some(music_dir) = library::default_music_dir() {
                data.folders.push(music_dir);
                dirty = true;
            }
        }

        let (local, stats) = library::scan_folders(&data.folders, &data.cached_tracks);
        if stats.newly_parsed > 0 || local.len() != data.cached_tracks.len() {
            data.cached_tracks = local.clone();
            dirty = true;
        }
        let tracks = library::merge_tracks(local, &data.saved_streams);
        let api_token = data.api_token.clone();

        let mut st = Self {
            data_path,
            downloads_dir,
            data,
            tracks,
            api_token,
            read_only,
            restart_cfg: RestartConfig {
                read_only,
                ..Default::default()
            },
        };
        if dirty {
            st.save();
        }
        st
    }

    pub fn save(&mut self) {
        self.data.cached_tracks = self
            .tracks
            .iter()
            .filter(|t| !t.is_online())
            .cloned()
            .collect();
        let _ = library::save_data(&self.data_path, &self.data);
    }

    pub fn rescan(&mut self) -> usize {
        let downloads_clean = clean_path_buf(
            self.downloads_dir
                .canonicalize()
                .unwrap_or_else(|_| self.downloads_dir.clone()),
        );
        if downloads_clean.is_dir() && !is_covered_by_folders(&downloads_clean, &self.data.folders) {
            self.data.folders.push(downloads_clean);
        }
        let (local, _) = library::scan_folders(&self.data.folders, &self.data.cached_tracks);
        self.data.cached_tracks = local.clone();
        self.tracks = library::merge_tracks(local, &self.data.saved_streams);
        self.save();
        self.tracks.len()
    }

    pub fn payload(&self) -> LibraryPayload {
        LibraryPayload {
            tracks: self.tracks.clone(),
            liked: self.data.liked.clone(),
            playlists: self.data.playlists.clone(),
            folders: self.data.folders.clone(),
            ytdlp_available: online::find_ytdlp().is_some(),
        }
    }

    pub fn find_by_id(&self, id: &str) -> Option<Track> {
        self.tracks.iter().find(|t| t.id == id).cloned()
    }
}

/// Detect the primary LAN IPv4 address without sending any packets (works offline & on Server 2012).
pub fn detect_lan_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    let ip = addr.ip().to_string();
    if ip != "0.0.0.0" && ip != "127.0.0.1" {
        Some(ip)
    } else {
        None
    }
}

/// Start the LAN HTTP streaming & API server (blocking or spawned on a background thread).
pub fn start_server_background(
    bind_addr: &str,
    state: Arc<Mutex<ServerState>>,
) -> Result<thread::JoinHandle<()>, String> {
    let server = Server::http(bind_addr)
        .map_err(|e| format!("Failed to bind HTTP server on {}: {}", bind_addr, e))?;

    let handle = thread::Builder::new()
        .name("spotlite-http-server".into())
        .spawn(move || {
            for request in server.incoming_requests() {
                let st = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("spotlite-req".into())
                    .spawn(move || handle_request(request, st));
            }
        })
        .map_err(|e| format!("Failed spawning server thread: {}", e))?;

    Ok(handle)
}

fn json_header() -> Header {
    Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap()
}

fn cors_header() -> Header {
    Header::from_bytes("Access-Control-Allow-Origin", "*").unwrap()
}

fn respond_json<T: Serialize>(req: Request, status: u16, value: &T) {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    let resp = Response::from_string(body)
        .with_status_code(StatusCode(status))
        .with_header(json_header())
        .with_header(cors_header());
    let _ = req.respond(resp);
}

fn respond_err(req: Request, status: u16, msg: impl Into<String>) {
    let payload = serde_json::json!({ "error": msg.into() });
    respond_json(req, status, &payload);
}

fn read_body_string(req: &mut Request, max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::new();
    req.as_reader()
        .take(max_bytes as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Read body error: {}", e))?;
    String::from_utf8(buf).map_err(|e| format!("UTF-8 error: {}", e))
}

fn split_url(raw: &str) -> (&str, &str) {
    match raw.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw, ""),
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn mime_for_audio(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        _ => "application/octet-stream",
    }
}

fn handle_request(mut req: Request, state: Arc<Mutex<ServerState>>) {
    let method = req.method().clone();
    let raw_url = req.url().to_string();
    let (path, query) = split_url(&raw_url);

    // Handle CORS preflight
    if method == Method::Options {
        let resp = Response::empty(204)
            .with_header(cors_header())
            .with_header(Header::from_bytes("Access-Control-Allow-Methods", "GET, POST, OPTIONS").unwrap())
            .with_header(Header::from_bytes("Access-Control-Allow-Headers", "Content-Type, X-SpotLite-Token").unwrap());
        let _ = req.respond(resp);
        return;
    }

    // Enforce API token on all /api/* routes when configured
    if path.starts_with("/api/") {
        let (expected_token, read_only) = {
            let st = state.lock().unwrap();
            (st.api_token.clone(), st.read_only)
        };
        if let Some(expected) = expected_token {
            let header_tok = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-SpotLite-Token"))
                .map(|h| h.value.as_str().to_string());
            let query_tok = query_param(query, "token");
            let provided = header_tok.or(query_tok).unwrap_or_default();
            if !constant_time_eq(expected.as_bytes(), provided.as_bytes()) {
                respond_err(req, 401, "Unauthorized: invalid or missing SpotLite access token");
                return;
            }
        }
        if read_only && method == Method::Post {
            respond_err(req, 403, "Server is running in read-only mode");
            return;
        }
    }

    match (&method, path) {
        (Method::Get, "/") => {
            let html = r#"<!doctype html>
<html><head><meta charset="utf-8"><title>SpotLite Server</title>
<style>body{font-family:system-ui,sans-serif;background:#121212;color:#eee;max-width:680px;margin:40px auto;padding:0 20px}
.card{background:#181818;border:1px solid #2a2a2a;border-radius:12px;padding:24px}
h1{color:#1DB954;margin-top:0}code{background:#242424;padding:3px 7px;border-radius:5px;color:#1ED760}
</style></head><body><div class="card"><h1>SpotLite Server Running</h1>
<p>Hubungkan aplikasi desktop <code>spotlite.exe</code> di laptop kamu ke alamat ini untuk streaming semua lagu dengan RAM sangat ringan (~30 MB, tanpa browser).</p>
<p>API endpoints aktif: <code>/api/info</code>, <code>/api/library</code>, <code>/api/stream/{id}</code>, <code>/api/art/{id}</code>, <code>/api/online/search</code></p>
</div></body></html>"#;
            let resp = Response::from_string(html)
                .with_header(Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap());
            let _ = req.respond(resp);
        }

        (Method::Get, "/api/info") => {
            let st = state.lock().unwrap();
            let info = ServerInfo {
                name: "SpotLite Server".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                track_count: st.tracks.len(),
                folder_count: st.data.folders.len(),
                ytdlp_available: online::find_ytdlp().is_some(),
            };
            respond_json(req, 200, &info);
        }

        (Method::Get, "/api/library") => {
            let st = state.lock().unwrap();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Post, "/api/rescan") => {
            let mut st = state.lock().unwrap();
            st.rescan();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Get, p) if p.starts_with("/api/stream/") => {
            let id = &p["/api/stream/".len()..];
            let track = {
                let st = state.lock().unwrap();
                st.find_by_id(id)
            };
            let Some(track) = track else {
                respond_err(req, 404, "Track not found");
                return;
            };
            if let Some(ref stream_url) = track.stream_url {
                let resp = Response::empty(302)
                    .with_header(Header::from_bytes("Location", stream_url.as_str()).unwrap())
                    .with_header(cors_header());
                let _ = req.respond(resp);
                return;
            }
            serve_audio_file(req, &track.path);
        }

        (Method::Get, p) if p.starts_with("/api/art/") => {
            let id = &p["/api/art/".len()..];
            let track = {
                let st = state.lock().unwrap();
                st.find_by_id(id)
            };
            let Some(track) = track else {
                let _ = req.respond(Response::empty(404));
                return;
            };
            if !track.is_online() {
                if let Some((bytes, mime)) = library::extract_cover_art(&track.path) {
                    let resp = Response::from_data(bytes)
                        .with_header(Header::from_bytes("Content-Type", mime).unwrap())
                        .with_header(Header::from_bytes("Cache-Control", "public, max-age=86400").unwrap())
                        .with_header(cors_header());
                    let _ = req.respond(resp);
                    return;
                }
            }
            let _ = req.respond(Response::empty(404));
        }

        (Method::Post, "/api/tracks/delete") => {
            let Ok(body) = read_body_string(&mut req, 16 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            #[derive(Deserialize)]
            struct DeleteReq {
                id: String,
            }
            let Ok(input) = serde_json::from_str::<DeleteReq>(&body) else {
                respond_err(req, 400, "Invalid JSON");
                return;
            };
            let mut st = state.lock().unwrap();
            let Some(track) = st.find_by_id(&input.id) else {
                respond_err(req, 404, "Track not found");
                return;
            };
            if track.is_online() {
                st.data.saved_streams.retain(|t| t.id != track.id);
            } else if track.path.exists() {
                if let Err(e) = fs::remove_file(&track.path) {
                    respond_err(req, 500, format!("Gagal menghapus file di server: {}", e));
                    return;
                }
            }
            st.data.liked.retain(|p| !paths_equal(p, &track.path));
            for pl in &mut st.data.playlists {
                pl.tracks.retain(|p| !paths_equal(p, &track.path));
            }
            st.rescan();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Post, "/api/like") => {
            let Ok(body) = read_body_string(&mut req, 16 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            #[derive(Deserialize)]
            struct LikeReq {
                path: PathBuf,
            }
            let Ok(input) = serde_json::from_str::<LikeReq>(&body) else {
                respond_err(req, 400, "Invalid JSON");
                return;
            };
            let mut st = state.lock().unwrap();
            if let Some(pos) = st.data.liked.iter().position(|p| paths_equal(p, &input.path)) {
                st.data.liked.remove(pos);
            } else {
                st.data.liked.push(input.path);
            }
            st.save();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Post, "/api/folders/add") => {
            let Ok(body) = read_body_string(&mut req, 16 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            #[derive(Deserialize)]
            struct FolderReq {
                path: PathBuf,
            }
            let Ok(input) = serde_json::from_str::<FolderReq>(&body) else {
                respond_err(req, 400, "Invalid JSON");
                return;
            };
            if !input.path.exists() {
                respond_err(req, 400, format!("Path does not exist on server: {}", input.path.display()));
                return;
            }
            let resolved = clean_path_buf(input.path.canonicalize().unwrap_or(input.path));
            let mut st = state.lock().unwrap();
            if !st.data.folders.iter().any(|f| paths_equal(f, &resolved)) {
                st.data.folders.push(resolved);
            }
            st.rescan();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Post, "/api/folders/remove") => {
            let Ok(body) = read_body_string(&mut req, 16 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            #[derive(Deserialize)]
            struct FolderReq {
                path: PathBuf,
            }
            let Ok(input) = serde_json::from_str::<FolderReq>(&body) else {
                respond_err(req, 400, "Invalid JSON");
                return;
            };
            let mut st = state.lock().unwrap();
            st.data.folders.retain(|f| !paths_equal(f, &input.path));
            st.rescan();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Post, "/api/playlists") => {
            let Ok(body) = read_body_string(&mut req, 32 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            #[derive(Deserialize)]
            struct PlaylistAction {
                action: String,
                name: Option<String>,
                index: Option<usize>,
                track_path: Option<PathBuf>,
            }
            let Ok(act) = serde_json::from_str::<PlaylistAction>(&body) else {
                respond_err(req, 400, "Invalid JSON");
                return;
            };
            let mut st = state.lock().unwrap();
            match act.action.as_str() {
                "create" => {
                    if let Some(name) = act.name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                        if !st.data.playlists.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
                            st.data.playlists.push(Playlist { name, tracks: Vec::new() });
                        }
                    }
                }
                "rename" => {
                    if let (Some(idx), Some(name)) = (act.index, act.name) {
                        let name = name.trim().to_string();
                        if !name.is_empty() {
                            if let Some(pl) = st.data.playlists.get_mut(idx) {
                                pl.name = name;
                            }
                        }
                    }
                }
                "delete" => {
                    if let Some(idx) = act.index {
                        if idx < st.data.playlists.len() {
                            st.data.playlists.remove(idx);
                        }
                    }
                }
                "add_track" => {
                    if let (Some(idx), Some(tp)) = (act.index, act.track_path) {
                        if let Some(pl) = st.data.playlists.get_mut(idx) {
                            if !pl.tracks.iter().any(|p| paths_equal(p, &tp)) {
                                pl.tracks.push(tp);
                            }
                        }
                    }
                }
                "remove_track" => {
                    if let (Some(idx), Some(tp)) = (act.index, act.track_path) {
                        if let Some(pl) = st.data.playlists.get_mut(idx) {
                            pl.tracks.retain(|p| !paths_equal(p, &tp));
                        }
                    }
                }
                _ => {
                    respond_err(req, 400, "Unknown playlist action");
                    return;
                }
            }
            st.save();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Get, "/api/online/search") => {
            let q = query_param(query, "q").unwrap_or_default();
            match online::search_songs(&q, 25) {
                Ok(results) => respond_json(req, 200, &results),
                Err(e) => respond_err(req, 502, e),
            }
        }

        (Method::Get, "/api/online/proxy") => {
            let Some(page_url) = query_param(query, "page_url").filter(|s| !s.is_empty()) else {
                respond_err(req, 400, "Missing page_url");
                return;
            };
            let direct_url = match online::resolve_ytdlp_stream_url(&page_url) {
                Ok(u) => u,
                Err(e) => {
                    respond_err(req, 502, e);
                    return;
                }
            };

            let range_hdr = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Range"))
                .map(|h| h.value.as_str().to_string());

            let agent = ureq::AgentBuilder::new()
                .timeout_connect(std::time::Duration::from_secs(12))
                .timeout_read(std::time::Duration::from_secs(30))
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36")
                .build();

            let mut up_req = agent.get(&direct_url);
            if let Some(ref r) = range_hdr {
                up_req = up_req.set("Range", r);
            }

            let up_resp = match up_req.call() {
                Ok(r) => r,
                Err(e) => {
                    respond_err(req, 502, format!("Upstream stream error: {}", e));
                    return;
                }
            };

            let status = up_resp.status();
            let content_type = up_resp
                .header("content-type")
                .unwrap_or("audio/mp4")
                .to_string();
            let content_len = up_resp
                .header("content-length")
                .and_then(|s| s.parse::<usize>().ok());
            let content_range = up_resp.header("content-range").map(|s| s.to_string());

            let mut headers = vec![
                Header::from_bytes("Content-Type", content_type).unwrap(),
                Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
                cors_header(),
            ];
            if let Some(cr) = content_range {
                headers.push(Header::from_bytes("Content-Range", cr).unwrap());
            }

            let resp = Response::new(
                StatusCode(status),
                headers,
                up_resp.into_reader(),
                content_len,
                None,
            );
            let _ = req.respond(resp);
        }

        (Method::Post, "/api/online/resolve") => {
            let Ok(body) = read_body_string(&mut req, 16 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            #[derive(Deserialize)]
            struct ResolveReq {
                page_url: String,
            }
            let Ok(input) = serde_json::from_str::<ResolveReq>(&body) else {
                respond_err(req, 400, "Invalid JSON");
                return;
            };
            match online::resolve_ytdlp_stream_url(&input.page_url) {
                Ok(stream_url) => {
                    respond_json(req, 200, &serde_json::json!({ "stream_url": stream_url }))
                }
                Err(e) => respond_err(req, 500, e),
            }
        }

        (Method::Post, "/api/online/install-ytdlp") => {
            match online::install_ytdlp_next_to_exe() {
                Ok(path) => {
                    let st = state.lock().unwrap();
                    let resp = serde_json::json!({
                        "installed_path": path.display().to_string(),
                        "library": st.payload(),
                    });
                    respond_json(req, 200, &resp);
                }
                Err(e) => respond_err(req, 500, e),
            }
        }

        (Method::Post, "/api/online/save") => {
            let Ok(body) = read_body_string(&mut req, 64 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            let Ok(online_track) = serde_json::from_str::<OnlineTrack>(&body) else {
                respond_err(req, 400, "Invalid OnlineTrack JSON");
                return;
            };
            let saved = online_track.to_saved_track();
            let mut st = state.lock().unwrap();
            if !st.data.saved_streams.iter().any(|t| t.id == saved.id) {
                st.data.saved_streams.push(saved);
            }
            st.rescan();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        (Method::Post, "/api/online/download") => {
            let Ok(body) = read_body_string(&mut req, 64 * 1024) else {
                respond_err(req, 400, "Invalid body");
                return;
            };
            let Ok(online_track) = serde_json::from_str::<OnlineTrack>(&body) else {
                respond_err(req, 400, "Invalid OnlineTrack JSON");
                return;
            };
            let downloads_dir = {
                let st = state.lock().unwrap();
                st.downloads_dir.clone()
            };
            match online::download_track(&online_track, &downloads_dir) {
                Ok(saved_path) => {
                    let mut st = state.lock().unwrap();
                    st.rescan();
                    let resp = serde_json::json!({
                        "saved_path": saved_path.display().to_string(),
                        "library": st.payload(),
                    });
                    respond_json(req, 200, &resp);
                }
                Err(e) => respond_err(req, 500, e),
            }
        }

        (Method::Post, "/api/server/update") => {
            let mut bin_bytes = Vec::new();
            let mut limited = req.as_reader().take(MAX_SERVER_BIN_BYTES + 1);
            if let Err(e) = limited.read_to_end(&mut bin_bytes) {
                respond_err(req, 500, format!("Gagal membaca file update: {}", e));
                return;
            }
            if bin_bytes.len() as u64 > MAX_SERVER_BIN_BYTES {
                respond_err(req, 413, "File binary terlalu besar (> 30 MB)");
                return;
            }
            if bin_bytes.len() < 256 * 1024 || &bin_bytes[0..2] != b"MZ" {
                respond_err(
                    req,
                    400,
                    "File bukan executable Windows (.exe) yang valid",
                );
                return;
            }

            let Ok(cur_exe) = std::env::current_exe() else {
                respond_err(req, 500, "Tidak dapat mendeteksi lokasi executable server");
                return;
            };
            let new_exe = cur_exe.with_extension("exe.new");
            let old_exe = cur_exe.with_extension("exe.old");

            if let Err(e) = fs::write(&new_exe, &bin_bytes) {
                respond_err(req, 500, format!("Gagal menulis file update: {}", e));
                return;
            }

            // Windows allows renaming a running .exe while it's executing!
            let _ = fs::remove_file(&old_exe);
            if let Err(e) = fs::rename(&cur_exe, &old_exe) {
                let _ = fs::remove_file(&new_exe);
                respond_err(req, 500, format!("Gagal menukar exe lama: {}", e));
                return;
            }
            if let Err(e) = fs::rename(&new_exe, &cur_exe) {
                // Rollback if second rename fails
                let _ = fs::rename(&old_exe, &cur_exe);
                let _ = fs::remove_file(&new_exe);
                respond_err(req, 500, format!("Gagal memasang exe baru: {}", e));
                return;
            }

            let (data_path, restart_cfg) = {
                let st = state.lock().unwrap();
                (st.data_path.clone(), st.restart_cfg.clone())
            };

            respond_json(
                req,
                200,
                &serde_json::json!({ "status": "restarting" }),
            );

            // Spawn the new executable with a short startup delay so port frees cleanly, then exit old process
            thread::spawn(move || {
                thread::sleep(std::time::Duration::from_millis(150));
                let mut cmd = std::process::Command::new(&cur_exe);
                cmd.arg("--bg-worker")
                    .arg("--startup-delay-ms")
                    .arg("800")
                    .arg("--host")
                    .arg(&restart_cfg.host)
                    .arg("--port")
                    .arg(restart_cfg.port.to_string())
                    .arg("--data")
                    .arg(&data_path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                if restart_cfg.read_only {
                    cmd.arg("--read-only");
                }
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000 | 0x0000_0008); // CREATE_NO_WINDOW | DETACHED_PROCESS
                }
                let _ = cmd.spawn();
                std::process::exit(0);
            });
        }

        (Method::Post, "/api/upload") => {
            let filename = query_param(query, "filename").unwrap_or_else(|| "uploaded.mp3".to_string());
            let clean_name = online::sanitize_filename(&filename);
            if !library::is_supported_audio(Path::new(&clean_name)) {
                respond_err(req, 400, "Unsupported audio format (use MP3, FLAC, OGG, WAV, M4A, AAC)");
                return;
            }
            let downloads_dir = {
                let st = state.lock().unwrap();
                st.downloads_dir.clone()
            };
            if let Err(e) = fs::create_dir_all(&downloads_dir) {
                respond_err(req, 500, format!("Cannot create downloads dir: {}", e));
                return;
            }
            let dest = downloads_dir.join(&clean_name);
            let mut file = match File::create(&dest) {
                Ok(f) => f,
                Err(e) => {
                    respond_err(req, 500, format!("Cannot create file: {}", e));
                    return;
                }
            };
            let mut limited_reader = req.as_reader().take(MAX_UPLOAD_BYTES + 1);
            match std::io::copy(&mut limited_reader, &mut file) {
                Ok(written) if written > MAX_UPLOAD_BYTES => {
                    drop(file);
                    let _ = fs::remove_file(&dest);
                    respond_err(req, 413, "Upload exceeds 150 MB limit");
                    return;
                }
                Err(e) => {
                    drop(file);
                    let _ = fs::remove_file(&dest);
                    respond_err(req, 500, format!("Upload write failed: {}", e));
                    return;
                }
                Ok(_) => {}
            }
            drop(file);
            let mut st = state.lock().unwrap();
            st.rescan();
            let payload = st.payload();
            respond_json(req, 200, &payload);
        }

        _ => respond_err(req, 404, "Endpoint not found"),
    }
}

/// Serve a local audio file with full HTTP Range (`206 Partial Content`) support for seeking!
fn serve_audio_file(req: Request, path: &Path) {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            respond_err(req, 404, "Audio file missing on server disk");
            return;
        }
    };
    let total_len = match file.metadata() {
        Ok(m) => m.len(),
        Err(_) => {
            respond_err(req, 500, "Cannot stat audio file");
            return;
        }
    };
    let mime = mime_for_audio(path);

    let range_header = req
        .headers()
        .iter()
        .find(|h| h.field.equiv("Range"))
        .map(|h| h.value.as_str().to_string());

    if let Some(range_str) = range_header {
        if let Some((start, end)) = parse_byte_range(&range_str, total_len) {
            let chunk_len = end - start + 1;
            if file.seek(SeekFrom::Start(start)).is_ok() {
                let limited = file.take(chunk_len);
                let resp = Response::new(
                    StatusCode(206),
                    vec![
                        Header::from_bytes("Content-Type", mime).unwrap(),
                        Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
                        Header::from_bytes(
                            "Content-Range",
                            format!("bytes {}-{}/{}", start, end, total_len),
                        )
                        .unwrap(),
                        cors_header(),
                    ],
                    limited,
                    Some(chunk_len as usize),
                    None,
                );
                let _ = req.respond(resp);
                return;
            }
        }
    }

    let resp = Response::new(
        StatusCode(200),
        vec![
            Header::from_bytes("Content-Type", mime).unwrap(),
            Header::from_bytes("Accept-Ranges", "bytes").unwrap(),
            cors_header(),
        ],
        file,
        Some(total_len as usize),
        None,
    );
    let _ = req.respond(resp);
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.strip_prefix("bytes=")?;
    let (s, e) = spec.split_once('-')?;
    if s.is_empty() {
        let suffix: u64 = e.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s.parse().ok()?;
    let end: u64 = if e.is_empty() {
        total - 1
    } else {
        e.parse::<u64>().ok()?.min(total - 1)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_covered_by_folders(target: &Path, folders: &[PathBuf]) -> bool {
    let target_key = normalize_path_key(target);
    folders.iter().any(|f| {
        let fk = normalize_path_key(f);
        if target_key == fk {
            return true;
        }
        let prefix = if fk.ends_with('\\') || fk.ends_with('/') {
            fk
        } else {
            #[cfg(windows)]
            {
                format!("{}\\", fk)
            }
            #[cfg(not(windows))]
            {
                format!("{}/", fk)
            }
        };
        target_key.starts_with(&prefix)
    })
}
