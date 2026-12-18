use crate::model::{normalize_path_key, stable_id, PersistedData, Track};
use lofty::prelude::{Accessor, AudioFile, TaggedFileExt};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};
use walkdir::WalkDir;

pub const SUPPORTED_EXTENSIONS: &[&str] = &["mp3", "flac", "ogg", "wav", "m4a", "aac", "mp4"];

pub fn is_supported_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|s| s.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(false)
}

/// Portable by default: stores `spotlite_data.json` right beside the executable.
/// Falls back to OS appdata only if `--appdata` is requested or exe dir isn't writable.
pub fn resolve_data_path(explicit: Option<&Path>, use_appdata: bool) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }

    if !use_appdata {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("spotlite_data.json");
            }
        }
        return PathBuf::from("spotlite_data.json");
    }

    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("spotlite").join("data.json");
        }
    }

    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("spotlite").join("data.json");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("spotlite")
                .join("data.json");
        }
    }

    PathBuf::from("spotlite_data.json")
}

/// Portable `downloads` folder located next to `spotlite_data.json`.
pub fn resolve_downloads_dir(data_path: &Path) -> PathBuf {
    data_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("downloads"))
        .unwrap_or_else(|| PathBuf::from("downloads"))
}

/// Find the OS default Music directory if it exists.
pub fn default_music_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let music = PathBuf::from(profile).join("Music");
            if music.is_dir() {
                return Some(music);
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let music = PathBuf::from(home).join("Music");
            if music.is_dir() {
                return Some(music);
            }
        }
    }
    None
}

pub fn load_data(path: &Path) -> PersistedData {
    let mut data: PersistedData = match fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => PersistedData::default(),
    };
    for t in &mut data.cached_tracks {
        t.ensure_id();
    }
    for t in &mut data.saved_streams {
        t.ensure_id();
    }
    data
}

pub fn save_data(path: &Path, data: &PersistedData) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating config dir: {}", e))?;
        }
    }
    let json =
        serde_json::to_string_pretty(data).map_err(|e| format!("Serialize error: {}", e))?;
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, &json).is_ok() && fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = fs::remove_file(&tmp);
    fs::write(path, json).map_err(|e| format!("Save error: {}", e))
}

#[derive(Debug, Clone)]
pub struct ScanStats {
    pub total: usize,
    pub from_cache: usize,
    pub newly_parsed: usize,
    pub elapsed_ms: u128,
}

/// Recursively scan configured folders for audio files, reusing unchanged cache entries.
pub fn scan_folders(folders: &[PathBuf], cache: &[Track]) -> (Vec<Track>, ScanStats) {
    let start = Instant::now();
    let mut cache_map: HashMap<String, &Track> = HashMap::with_capacity(cache.len());
    for t in cache {
        cache_map.insert(normalize_path_key(&t.path), t);
    }

    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut tracks: Vec<Track> = Vec::new();
    let mut from_cache = 0usize;
    let mut newly_parsed = 0usize;

    for folder in folders {
        if !folder.exists() {
            continue;
        }
        if folder.is_file() {
            if is_supported_audio(folder) {
                process_file(
                    folder,
                    &cache_map,
                    &mut seen,
                    &mut tracks,
                    &mut from_cache,
                    &mut newly_parsed,
                );
            }
            continue;
        }

        for entry in WalkDir::new(folder).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !is_supported_audio(path) {
                continue;
            }
            process_file(
                path,
                &cache_map,
                &mut seen,
                &mut tracks,
                &mut from_cache,
                &mut newly_parsed,
            );
        }
    }

    let stats = ScanStats {
        total: tracks.len(),
        from_cache,
        newly_parsed,
        elapsed_ms: start.elapsed().as_millis(),
    };
    (tracks, stats)
}

/// Combine local scanned tracks and saved online streams/radio stations without duplicates.
pub fn merge_tracks(mut local: Vec<Track>, saved_streams: &[Track]) -> Vec<Track> {
    let mut seen: HashMap<String, ()> = HashMap::with_capacity(local.len() + saved_streams.len());
    for t in &mut local {
        t.ensure_id();
        seen.insert(t.id.clone(), ());
    }
    for s in saved_streams {
        let mut t = s.clone();
        t.ensure_id();
        if !seen.contains_key(&t.id) {
            seen.insert(t.id.clone(), ());
            local.push(t);
        }
    }
    local
}

fn process_file(
    path: &Path,
    cache_map: &HashMap<String, &Track>,
    seen: &mut HashMap<String, usize>,
    tracks: &mut Vec<Track>,
    from_cache: &mut usize,
    newly_parsed: &mut usize,
) {
    let key = normalize_path_key(path);
    if seen.contains_key(&key) {
        return;
    }

    let (file_size, modified_secs) = match fs::metadata(path) {
        Ok(meta) => {
            let size = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (size, mtime)
        }
        Err(_) => (0, 0),
    };

    if let Some(cached) = cache_map.get(&key) {
        if cached.file_size == file_size && cached.modified_secs == modified_secs {
            let mut t = (*cached).clone();
            t.ensure_id();
            seen.insert(key, tracks.len());
            tracks.push(t);
            *from_cache += 1;
            return;
        }
    }

    let track = read_track_metadata(path, file_size, modified_secs);
    seen.insert(key, tracks.len());
    tracks.push(track);
    *newly_parsed += 1;
}

pub fn read_track_metadata(path: &Path, file_size: u64, modified_secs: u64) -> Track {
    let format = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "AUDIO".to_string());

    let (fallback_artist, fallback_title) = parse_filename_fallback(path);
    let fallback_album = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("downloads"))
        .unwrap_or_else(|| "Library".to_string());

    let mut title = fallback_title;
    let mut artist = fallback_artist;
    let mut album = fallback_album;
    let mut duration_secs = 0u64;
    let mut has_art = false;

    if let Ok(tagged_file) = lofty::read_from_path(path) {
        duration_secs = tagged_file.properties().duration().as_secs();
        if let Some(tag) = tagged_file
            .primary_tag()
            .or_else(|| tagged_file.first_tag())
        {
            if let Some(t) = tag.title() {
                let s = t.trim();
                if !s.is_empty() {
                    title = s.to_string();
                }
            }
            if let Some(a) = tag.artist() {
                let s = a.trim();
                if !s.is_empty() {
                    artist = s.to_string();
                }
            }
            if let Some(al) = tag.album() {
                let s = al.trim();
                if !s.is_empty() {
                    album = s.to_string();
                }
            }
            has_art = !tag.pictures().is_empty();
        }
    }

    let id = stable_id(&normalize_path_key(path));

    Track {
        id,
        path: crate::model::clean_path_buf(path.to_path_buf()),
        title,
        artist,
        album,
        duration_secs,
        format,
        file_size,
        modified_secs,
        stream_url: None,
        page_url: None,
        is_live: false,
        cover_url: None,
        has_art,
    }
}

/// Extract embedded album art bytes & MIME type from a local audio file.
pub fn extract_cover_art(path: &Path) -> Option<(Vec<u8>, String)> {
    let tagged_file = lofty::read_from_path(path).ok()?;
    let tag = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag())?;
    let pic = tag.pictures().first()?;
    let mime = pic
        .mime_type()
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| "image/jpeg".to_string());
    Some((pic.data().to_vec(), mime))
}

/// Extract clean (Artist, Title) fallback from filenames like "Artist - Title.mp3" or "01. Title.mp3".
pub fn parse_filename_fallback(path: &Path) -> (String, String) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .trim();

    if let Some((left, right)) = stem.split_once(" - ") {
        let left = left.trim();
        let right = right.trim();
        if !left.is_empty() && left.chars().all(|c| c.is_ascii_digit()) && !right.is_empty() {
            return ("Unknown Artist".to_string(), right.to_string());
        }
        if !left.is_empty() && !right.is_empty() {
            return (left.to_string(), right.to_string());
        }
    }

    let cleaned = if let Some((num, rest)) = stem.split_once(". ") {
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) && !rest.trim().is_empty() {
            rest.trim()
        } else {
            stem
        }
    } else {
        stem
    };

    ("Unknown Artist".to_string(), cleaned.to_string())
}
