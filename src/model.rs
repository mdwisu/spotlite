use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Stable 64-bit FNV-1a hex ID (zero external dependencies).
pub fn stable_id(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:016x}", hash)
}

/// Represents a local or online/remote audio track.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Track {
    #[serde(default)]
    pub id: String,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u64,
    pub format: String,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub modified_secs: u64,
    /// If present, audio is streamed over HTTP instead of read from local disk.
    #[serde(default)]
    pub stream_url: Option<String>,
    /// Optional external page URL (e.g. YouTube URL for yt-dlp resolution).
    #[serde(default)]
    pub page_url: Option<String>,
    /// True for infinite live streams (internet radio).
    #[serde(default)]
    pub is_live: bool,
    /// Optional artwork URL (for online tracks/radio).
    #[serde(default)]
    pub cover_url: Option<String>,
    /// True if embedded album art exists in the local audio file.
    #[serde(default)]
    pub has_art: bool,
}

impl Track {
    pub fn ensure_id(&mut self) {
        if self.id.is_empty() {
            let key = self
                .stream_url
                .as_deref()
                .or(self.page_url.as_deref())
                .map(|u| u.to_string())
                .unwrap_or_else(|| normalize_path_key(&self.path));
            self.id = stable_id(&key);
        }
    }

    pub fn is_online(&self) -> bool {
        self.stream_url.is_some() || self.page_url.is_some()
    }

    pub fn display_subtitle(&self) -> String {
        if self.album.is_empty() || self.album == "Unknown Album" {
            self.artist.clone()
        } else {
            format!("{} - {}", self.artist, self.album)
        }
    }

    pub fn matches_query(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        self.title.to_lowercase().contains(query_lower)
            || self.artist.to_lowercase().contains(query_lower)
            || self.album.to_lowercase().contains(query_lower)
            || self.format.to_lowercase().contains(query_lower)
            || self
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_lowercase().contains(query_lower))
                .unwrap_or(false)
    }
}

/// Online search result from Audius, Radio Browser, YouTube (yt-dlp), or Direct URL.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OnlineTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u64,
    pub stream_url: String,
    #[serde(default)]
    pub page_url: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    /// "Audius", "Radio", "YouTube", or "URL"
    pub source: String,
    #[serde(default)]
    pub is_live: bool,
}

impl OnlineTrack {
    pub fn to_saved_track(&self) -> Track {
        let key = self
            .page_url
            .as_deref()
            .unwrap_or(self.stream_url.as_str());
        let id = stable_id(key);
        Track {
            id: id.clone(),
            path: PathBuf::from(format!("stream://{}", id)),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            duration_secs: self.duration_secs,
            format: if self.is_live {
                "LIVE".to_string()
            } else {
                self.source.to_ascii_uppercase()
            },
            file_size: 0,
            modified_secs: 0,
            stream_url: if self.stream_url.is_empty() {
                None
            } else {
                Some(self.stream_url.clone())
            },
            page_url: self.page_url.clone(),
            is_live: self.is_live,
            cover_url: self.cover_url.clone(),
            has_art: false,
        }
    }
}

/// User-defined playlist referencing track paths (or `stream://<id>` for saved online tracks).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Playlist {
    pub name: String,
    pub tracks: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RepeatMode::Off => "OFF",
            RepeatMode::All => "ALL",
            RepeatMode::One => "ONE",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum SortField {
    #[default]
    Title,
    Artist,
    Album,
    Duration,
}

impl SortField {
    pub fn next(self) -> Self {
        match self {
            SortField::Title => SortField::Artist,
            SortField::Artist => SortField::Album,
            SortField::Album => SortField::Duration,
            SortField::Duration => SortField::Title,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortField::Title => "Title",
            SortField::Artist => "Artist",
            SortField::Album => "Album",
            SortField::Duration => "Duration",
        }
    }
}

/// Persisted application data (config + library cache + saved online streams).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedData {
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    #[serde(default)]
    pub liked: Vec<PathBuf>,
    #[serde(default)]
    pub playlists: Vec<Playlist>,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat: RepeatMode,
    #[serde(default)]
    pub sort_field: SortField,
    #[serde(default = "default_true")]
    pub sort_asc: bool,
    #[serde(default)]
    pub cached_tracks: Vec<Track>,
    #[serde(default)]
    pub saved_streams: Vec<Track>,
    #[serde(default)]
    pub remote_server: Option<String>,
    #[serde(default)]
    pub api_token: Option<String>,
}

fn default_volume() -> f32 {
    0.8
}

fn default_true() -> bool {
    true
}

impl Default for PersistedData {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            liked: Vec::new(),
            playlists: Vec::new(),
            volume: default_volume(),
            shuffle: false,
            repeat: RepeatMode::Off,
            sort_field: SortField::Title,
            sort_asc: true,
            cached_tracks: Vec::new(),
            saved_streams: Vec::new(),
            remote_server: None,
            api_token: None,
        }
    }
}

/// Metadata returned by `/api/info` on SpotLite Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    pub track_count: usize,
    pub folder_count: usize,
    pub ytdlp_available: bool,
}

/// Full library snapshot returned by `/api/library` on SpotLite Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryPayload {
    pub tracks: Vec<Track>,
    pub liked: Vec<PathBuf>,
    pub playlists: Vec<Playlist>,
    pub folders: Vec<PathBuf>,
    pub ytdlp_available: bool,
}

/// Format seconds as MM:SS or H:MM:SS.
pub fn format_duration(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{:02}:{:02}", mins, secs)
    }
}

pub fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        let stripped = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{}", rest))
            .unwrap_or_else(|| {
                raw.strip_prefix(r"\\?\")
                    .unwrap_or(raw.as_ref())
                    .to_string()
            });
        stripped.replace('/', r"\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

/// Normalize path comparison cleanly across platforms (case-insensitive & `\\?\`-safe on Windows).
pub fn paths_equal(a: &Path, b: &Path) -> bool {
    normalize_path_key(a) == normalize_path_key(b)
}

/// Strip Windows `\\?\` verbatim prefix for clean display & storage.
pub fn clean_path_buf(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", rest));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// Minimal zero-dependency PRNG (xorshift64*) for Fisher-Yates shuffle.
#[derive(Debug, Clone)]
pub struct Rng64 {
    state: u64,
}

impl Rng64 {
    pub fn from_time() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self::with_seed(nanos ^ 0xA076_1D64_78BD_642F)
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        if slice.len() <= 1 {
            return;
        }
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}
