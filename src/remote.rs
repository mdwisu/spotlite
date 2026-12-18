use crate::model::{LibraryPayload, OnlineTrack, ServerInfo};
use crate::online;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// Lightweight HTTP client for connecting `spotlite.exe` (laptop) to `spotlite-server.exe` (Windows Server 2012).
#[derive(Debug, Clone)]
pub struct RemoteClient {
    pub base_url: String,
    pub token: Option<String>,
}

impl RemoteClient {
    pub fn new(raw_url: &str) -> Self {
        Self::with_token(raw_url, None)
    }

    pub fn with_token(raw_url: &str, token: Option<String>) -> Self {
        let mut url = raw_url.trim().trim_end_matches('/').to_string();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            url = format!("http://{}", url);
        }
        let clean_token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Self {
            base_url: url,
            token: clean_token,
        }
    }

    fn agent() -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(6))
            .timeout_read(Duration::from_secs(30))
            .user_agent("SpotLite-Desktop/0.2")
            .build()
    }

    fn apply_auth(&self, req: ureq::Request) -> ureq::Request {
        if let Some(ref tok) = self.token {
            req.set("X-SpotLite-Token", tok)
        } else {
            req
        }
    }

    pub fn ping(&self) -> Result<ServerInfo, String> {
        let url = format!("{}/api/info", self.base_url);
        let resp = self
            .apply_auth(Self::agent().get(&url))
            .call()
            .map_err(|e| format!("Cannot reach server {}: {}", self.base_url, e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| format!("Invalid server response: {}", e))
    }

    pub fn fetch_library(&self) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/library", self.base_url);
        let resp = self
            .apply_auth(Self::agent().get(&url))
            .call()
            .map_err(|e| format!("Server error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload =
            serde_json::from_str(&text).map_err(|e| format!("Invalid library JSON: {}", e))?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn rescan(&self) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/rescan", self.base_url);
        let resp = self
            .apply_auth(Self::agent().post(&url))
            .call()
            .map_err(|e| format!("Rescan error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn delete_track(&self, track_id: &str) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/tracks/delete", self.base_url);
        let body = serde_json::json!({ "id": track_id });
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body.to_string())
            .map_err(|e| format!("Gagal menghapus lagu di server: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn toggle_like(&self, path: &Path) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/like", self.base_url);
        let body = serde_json::json!({ "path": path });
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body.to_string())
            .map_err(|e| format!("Like error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn add_folder(&self, path: &str) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/folders/add", self.base_url);
        let body = serde_json::json!({ "path": path });
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body.to_string())
            .map_err(|e| format!("Add folder error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn remove_folder(&self, path: &Path) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/folders/remove", self.base_url);
        let body = serde_json::json!({ "path": path });
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body.to_string())
            .map_err(|e| format!("Remove folder error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn playlist_action(
        &self,
        action: &str,
        name: Option<&str>,
        index: Option<usize>,
        track_path: Option<&Path>,
    ) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/playlists", self.base_url);
        let body = serde_json::json!({
            "action": action,
            "name": name,
            "index": index,
            "track_path": track_path,
        });
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body.to_string())
            .map_err(|e| format!("Playlist error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn search_songs(&self, query: &str) -> Result<Vec<OnlineTrack>, String> {
        let url = format!(
            "{}/api/online/search?q={}",
            self.base_url,
            online::url_encode(query)
        );
        let resp = self
            .apply_auth(Self::agent().get(&url))
            .call()
            .map_err(|e| format!("Search error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| format!("Search JSON error: {}", e))
    }

    pub fn proxy_online_stream_url(&self, page_url: &str) -> String {
        let mut url = format!(
            "{}/api/online/proxy?page_url={}",
            self.base_url,
            online::url_encode(page_url)
        );
        if let Some(ref tok) = self.token {
            url.push_str("&token=");
            url.push_str(&online::url_encode(tok));
        }
        url
    }

    pub fn resolve_stream_url(&self, page_url: &str) -> Result<String, String> {
        let url = format!("{}/api/online/resolve", self.base_url);
        let body = serde_json::json!({ "page_url": page_url });
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body.to_string())
            .map_err(|e| format!("Resolve stream error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        v.get("stream_url")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| "No stream_url returned by server".to_string())
    }

    pub fn install_ytdlp_on_server(&self) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/online/install-ytdlp", self.base_url);
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(180))
            .user_agent("SpotLite-Desktop/0.2")
            .build();
        let resp = self
            .apply_auth(agent.post(&url))
            .call()
            .map_err(|e| format!("Install yt-dlp error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload =
            serde_json::from_value(v.get("library").cloned().unwrap_or_default())
                .map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn save_online_track(&self, track: &OnlineTrack) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/online/save", self.base_url);
        let body = serde_json::to_string(track).map_err(|e| e.to_string())?;
        let resp = self
            .apply_auth(Self::agent().post(&url).set("Content-Type", "application/json"))
            .send_string(&body)
            .map_err(|e| format!("Save stream error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn download_to_server(&self, track: &OnlineTrack) -> Result<(String, LibraryPayload), String> {
        let url = format!("{}/api/online/download", self.base_url);
        let body = serde_json::to_string(track).map_err(|e| e.to_string())?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(180))
            .user_agent("SpotLite-Desktop/0.2")
            .build();
        let resp = self
            .apply_auth(agent.post(&url).set("Content-Type", "application/json"))
            .send_string(&body)
            .map_err(|e| format!("Download error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let saved_path = v
            .get("saved_path")
            .and_then(|s| s.as_str())
            .unwrap_or("downloads/")
            .to_string();
        let mut payload: LibraryPayload =
            serde_json::from_value(v.get("library").cloned().unwrap_or_default())
                .map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok((saved_path, payload))
    }

    pub fn update_server_binary(&self, exe_path: &Path) -> Result<LibraryPayload, String> {
        let url = format!("{}/api/server/update", self.base_url);
        let file = File::open(exe_path)
            .map_err(|e| format!("Tidak dapat membuka {}: {}", exe_path.display(), e))?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(120))
            .user_agent("SpotLite-Desktop/0.2")
            .build();
        self.apply_auth(agent.post(&url).set("Content-Type", "application/octet-stream"))
            .send(file)
            .map_err(|e| format!("Upload update server gagal: {}", e))?;

        // Give the server ~1.3s to swap exe and restart silently, then auto-reconnect!
        for attempt in 0..8 {
            std::thread::sleep(Duration::from_millis(if attempt == 0 { 1300 } else { 600 }));
            if let Ok(payload) = self.fetch_library() {
                return Ok(payload);
            }
        }
        Err("Server sedang restart — klik 'Rescan' beberapa detik lagi.".to_string())
    }

    pub fn upload_file_to_server(&self, local_path: &Path) -> Result<LibraryPayload, String> {
        let filename = local_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Invalid filename".to_string())?;
        let url = format!(
            "{}/api/upload?filename={}",
            self.base_url,
            online::url_encode(filename)
        );
        let file = File::open(local_path).map_err(|e| format!("Cannot read file: {}", e))?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(180))
            .build();
        let resp = self
            .apply_auth(agent.post(&url).set("Content-Type", "application/octet-stream"))
            .send(file)
            .map_err(|e| format!("Upload error: {}", e))?;
        let text = resp.into_string().map_err(|e| e.to_string())?;
        let mut payload: LibraryPayload = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.rewrite_track_stream_urls(&mut payload);
        Ok(payload)
    }

    pub fn fetch_cover_art(&self, track_id: &str) -> Option<Vec<u8>> {
        let url = format!("{}/api/art/{}", self.base_url, track_id);
        let resp = self.apply_auth(Self::agent().get(&url)).call().ok()?;
        let mut buf = Vec::new();
        resp.into_reader()
            .take(4 * 1024 * 1024)
            .read_to_end(&mut buf)
            .ok()?;
        if buf.is_empty() {
            None
        } else {
            Some(buf)
        }
    }

    fn rewrite_track_stream_urls(&self, payload: &mut LibraryPayload) {
        let token_suffix = self
            .token
            .as_deref()
            .map(|t| format!("?token={}", online::url_encode(t)))
            .unwrap_or_default();
        for t in &mut payload.tracks {
            if t.stream_url.is_none() && t.page_url.is_none() {
                t.stream_url = Some(format!(
                    "{}/api/stream/{}{}",
                    self.base_url, t.id, token_suffix
                ));
            }
        }
    }
}
