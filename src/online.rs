use crate::model::OnlineTrack;
use serde_json::Value;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Format selector strictly preferring Symphonia-supported codecs (M4A/AAC/MP3) without needing FFmpeg.
const YTDLP_AUDIO_FORMAT: &str =
    "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio[ext=mp3]/bestaudio[ext=mp4]/140/bestaudio";

pub fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36")
        .build()
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Locate `yt-dlp` next to the current executable, in current dir, or in system PATH.
pub fn find_ytdlp() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["yt-dlp.exe", "yt-dlp_x86.exe", "yt-dlp"]
    } else {
        &["yt-dlp"]
    };

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for name in names {
            let candidate = cwd.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for dir in path_var.split(sep) {
            for name in names {
                let candidate = Path::new(dir).join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

/// Download official portable `yt-dlp.exe` right next to the current executable (one-click setup).
pub fn install_ytdlp_next_to_exe() -> Result<PathBuf, String> {
    let target_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let (download_url, file_name) = if cfg!(windows) {
        (
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
            "yt-dlp.exe",
        )
    } else {
        (
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp",
            "yt-dlp",
        )
    };

    let dest = target_dir.join(file_name);
    let tmp = target_dir.join(format!("{}.tmp", file_name));

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .user_agent("SpotLite/0.2")
        .build();

    let resp = agent
        .get(download_url)
        .call()
        .map_err(|e| format!("Gagal mengunduh yt-dlp: {}", e))?;

    let mut reader = resp.into_reader();
    let mut file = File::create(&tmp).map_err(|e| format!("Gagal membuat file yt-dlp: {}", e))?;
    io::copy(&mut reader, &mut file).map_err(|e| format!("Gagal menulis yt-dlp: {}", e))?;
    drop(file);

    fs::rename(&tmp, &dest)
        .or_else(|_| {
            fs::copy(&tmp, &dest)?;
            fs::remove_file(&tmp)
        })
        .map_err(|e| format!("Gagal memindahkan yt-dlp: {}", e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
    }

    Ok(dest)
}

fn hidden_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Fast pure-Rust YouTube song search (prioritizing Indonesian region `hl=id&gl=ID`).
/// Falls back to `yt-dlp --flat-playlist` if HTML extraction returns empty.
pub fn search_songs(query: &str, limit: usize) -> Result<Vec<OnlineTrack>, String> {
    let q = query.trim();
    let effective_query = if q.is_empty() {
        "lagu pop indonesia terbaru official audio"
    } else {
        q
    };

    match search_youtube_web(effective_query, limit) {
        Ok(list) if !list.is_empty() => Ok(list),
        web_res => {
            if find_ytdlp().is_some() {
                search_youtube_ytdlp(effective_query, limit)
            } else {
                web_res
            }
        }
    }
}

/// Pure-Rust YouTube search via `ytInitialData` JSON (fast ~300ms, zero external binaries needed).
fn search_youtube_web(query: &str, limit: usize) -> Result<Vec<OnlineTrack>, String> {
    let url = format!(
        "https://www.youtube.com/results?search_query={}&hl=id&gl=ID",
        url_encode(query)
    );
    let resp = http_agent()
        .get(&url)
        .set("Accept-Language", "id-ID,id;q=0.9,en-US;q=0.8")
        .call()
        .map_err(|e| format!("Gagal mencari lagu: {}", e))?;

    let html = resp
        .into_string()
        .map_err(|e| format!("Gagal membaca hasil pencarian: {}", e))?;

    let json_str = extract_yt_initial_data(&html)
        .ok_or_else(|| "Format hasil pencarian tidak dikenali.".to_string())?;
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Parse JSON error: {}", e))?;

    let mut raw_results = Vec::new();
    collect_video_renderers(&root, &mut raw_results, limit.saturating_mul(2).max(40));

    let q_lower = query.to_lowercase();
    let wants_long = ["full album", "kompilasi", "nonstop", "playlist", "1 jam", "medley"]
        .iter()
        .any(|kw| q_lower.contains(kw));

    if wants_long {
        raw_results.truncate(limit);
        return Ok(raw_results);
    }

    // Prioritize clean single songs (1–10 minutes, non-compilation) at the top
    let mut singles = Vec::new();
    let mut others = Vec::new();
    for track in raw_results {
        if is_single_song_candidate(&track) {
            singles.push(track);
        } else {
            others.push(track);
        }
    }
    if singles.len() < limit {
        singles.extend(others.into_iter().take(limit - singles.len()));
    } else {
        singles.truncate(limit);
    }
    Ok(singles)
}

pub fn is_single_song_candidate(track: &OnlineTrack) -> bool {
    // Reject obvious multi-song compilations / full-album mixes / shorts
    if track.duration_secs > 0 && !(60..=660).contains(&track.duration_secs) {
        return false;
    }
    let t = track.title.to_lowercase();
    let blocked = [
        "full album",
        "kompilasi",
        "nonstop",
        "non stop",
        "best of ",
        "10 lagu",
        "15 lagu",
        "20 lagu",
        "30 lagu",
        "playlist ",
        "1 jam",
        "2 jam",
        "1 hour",
        "sped up",
        "speed up",
        "slowed + reverb",
    ];
    !blocked.iter().any(|b| t.contains(b))
}

fn extract_yt_initial_data(html: &str) -> Option<&str> {
    let markers = [
        "var ytInitialData = ",
        "window[\"ytInitialData\"] = ",
        "ytInitialData = ",
    ];
    for marker in markers {
        if let Some(start_idx) = html.find(marker) {
            let rest = &html[start_idx + marker.len()..];
            if let Some(end) = find_balanced_json_end(rest) {
                return Some(&rest[..=end]);
            }
        }
    }
    None
}

fn find_balanced_json_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn collect_video_renderers(val: &Value, out: &mut Vec<OnlineTrack>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer").and_then(|v| v.as_object()) {
                if let Some(track) = parse_video_renderer(vr) {
                    if !out.iter().any(|t| t.page_url == track.page_url) {
                        out.push(track);
                    }
                }
                return;
            }
            for v in map.values() {
                collect_video_renderers(v, out, limit);
                if out.len() >= limit {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_video_renderers(v, out, limit);
                if out.len() >= limit {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn parse_video_renderer(vr: &serde_json::Map<String, Value>) -> Option<OnlineTrack> {
    let video_id = vr.get("videoId")?.as_str()?;
    if video_id.is_empty() {
        return None;
    }
    let title = vr
        .get("title")
        .and_then(|t| {
            t.get("runs")
                .and_then(|r| r.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("text"))
                .and_then(|s| s.as_str())
                .or_else(|| t.get("simpleText").and_then(|s| s.as_str()))
        })?
        .trim()
        .to_string();

    let artist = vr
        .get("ownerText")
        .or_else(|| vr.get("longBylineText"))
        .and_then(|t| {
            t.get("runs")
                .and_then(|r| r.as_array())
                .and_then(|a| a.first())
                .and_then(|f| f.get("text"))
                .and_then(|s| s.as_str())
        })
        .unwrap_or("YouTube")
        .trim()
        .to_string();

    let dur_str = vr
        .get("lengthText")
        .and_then(|l| l.get("simpleText"))
        .and_then(|s| s.as_str())
        .unwrap_or("");
    let duration_secs = parse_hms_duration(dur_str);
    // Skip live streams / shorts with 0 duration if possible
    if dur_str.is_empty() {
        return None;
    }

    let cover_url = Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", video_id));
    let page_url = Some(format!("https://www.youtube.com/watch?v={}", video_id));

    Some(OnlineTrack {
        title,
        artist,
        album: "YouTube".to_string(),
        duration_secs,
        stream_url: String::new(),
        page_url,
        cover_url,
        source: "YouTube".to_string(),
        is_live: false,
    })
}

pub fn parse_hms_duration(s: &str) -> u64 {
    // Support both ":" ("04:32") and Indonesian "." ("4.32", "1.02.15") separators
    let parts: Vec<u64> = s
        .trim()
        .split([':', '.'])
        .filter_map(|p| p.trim().parse::<u64>().ok())
        .collect();
    match parts.as_slice() {
        [m, sec] => m * 60 + sec,
        [h, m, sec] => h * 3600 + m * 60 + sec,
        _ => 0,
    }
}

/// Fallback YouTube search via `yt-dlp.exe`.
fn search_youtube_ytdlp(query: &str, limit: usize) -> Result<Vec<OnlineTrack>, String> {
    let ytdlp = find_ytdlp().ok_or_else(|| {
        "yt-dlp.exe belum terpasang. Klik tombol 'Pasang yt-dlp.exe' untuk instalasi otomatis."
            .to_string()
    })?;

    let search_arg = format!("ytsearch{}:{}", limit.clamp(1, 20), query);
    let output = hidden_command(&ytdlp)
        .args(["--flat-playlist", "--dump-json", "--no-warnings", &search_arg])
        .output()
        .map_err(|e| format!("Gagal menjalankan yt-dlp: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("yt-dlp error: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut results = Vec::new();
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let webpage = v
            .get("webpage_url")
            .or_else(|| v.get("url"))
            .and_then(|x| x.as_str())
            .map(|s| {
                if s.starts_with("http") {
                    s.to_string()
                } else {
                    format!("https://www.youtube.com/watch?v={}", s)
                }
            })
            .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={}", id));

        let title = v
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("Untitled")
            .trim()
            .to_string();
        let artist = v
            .get("channel")
            .or_else(|| v.get("uploader"))
            .and_then(|x| x.as_str())
            .unwrap_or("YouTube")
            .trim()
            .to_string();
        let duration_secs = v
            .get("duration")
            .and_then(|x| x.as_f64())
            .map(|d| d.max(0.0) as u64)
            .unwrap_or(0);
        let cover_url = if !id.is_empty() {
            Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", id))
        } else {
            None
        };

        results.push(OnlineTrack {
            title,
            artist,
            album: "YouTube".to_string(),
            duration_secs,
            stream_url: String::new(),
            page_url: Some(webpage),
            cover_url,
            source: "YouTube".to_string(),
            is_live: false,
        });
    }

    Ok(results)
}

/// Resolve a direct playable M4A/MP3 audio stream URL via `yt-dlp`.
pub fn resolve_ytdlp_stream_url(page_url: &str) -> Result<String, String> {
    let ytdlp = find_ytdlp().ok_or_else(|| {
        "yt-dlp.exe belum terpasang. Klik 'Pasang yt-dlp.exe' di menu Cari Lagu.".to_string()
    })?;

    let output = hidden_command(&ytdlp)
        .args([
            "-f",
            YTDLP_AUDIO_FORMAT,
            "--no-playlist",
            "--no-warnings",
            "-g",
            page_url,
        ])
        .output()
        .map_err(|e| format!("Gagal menjalankan yt-dlp: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("yt-dlp resolve error: {}", stderr.trim()));
    }

    let url = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();

    if url.starts_with("http") {
        Ok(url)
    } else {
        Err("yt-dlp tidak menemukan stream audio yang didukung.".to_string())
    }
}

/// Build an OnlineTrack from a pasted direct audio URL or YouTube link.
pub fn make_url_track(raw_url: &str, custom_title: Option<&str>) -> OnlineTrack {
    let url = raw_url.trim().to_string();
    let lower = url.to_ascii_lowercase();
    let is_yt = lower.contains("youtube.com/")
        || lower.contains("youtu.be/")
        || lower.contains("soundcloud.com/");

    let title = custom_title
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            url.rsplit('/')
                .next()
                .and_then(|seg| seg.split('?').next())
                .filter(|s| !s.is_empty())
                .map(|s| s.replace("%20", " "))
                .unwrap_or_else(|| "External Stream".to_string())
        });

    if is_yt {
        OnlineTrack {
            title,
            artist: "YouTube".to_string(),
            album: "Online".to_string(),
            duration_secs: 0,
            stream_url: String::new(),
            page_url: Some(url),
            cover_url: None,
            source: "YouTube".to_string(),
            is_live: false,
        }
    } else {
        let has_file_ext = [".mp3", ".flac", ".ogg", ".wav", ".m4a", ".aac"]
            .iter()
            .any(|ext| lower.contains(ext));
        OnlineTrack {
            title,
            artist: "External URL".to_string(),
            album: if has_file_ext {
                "Direct Audio".to_string()
            } else {
                "Live Stream".to_string()
            },
            duration_secs: 0,
            stream_url: url,
            page_url: None,
            cover_url: None,
            source: "URL".to_string(),
            is_live: !has_file_ext,
        }
    }
}

/// Download a song into the portable `downloads/` folder (strictly preferring M4A/MP3 playable in pure Rust).
pub fn download_track(track: &OnlineTrack, downloads_dir: &Path) -> Result<PathBuf, String> {
    if track.is_live {
        return Err("Live stream tidak bisa disimpan sebagai file.".to_string());
    }
    fs::create_dir_all(downloads_dir)
        .map_err(|e| format!("Gagal membuat folder downloads: {}", e))?;

    if let Some(ref page_url) = track.page_url {
        let ytdlp = find_ytdlp().ok_or_else(|| {
            "yt-dlp.exe belum terpasang di server. Klik tombol 'Pasang yt-dlp.exe' dulu!".to_string()
        })?;
        let base_name = build_download_basename(&track.artist, &track.title);
        let template = downloads_dir.join(format!("{}.%(ext)s", base_name));
        let output = hidden_command(&ytdlp)
            .args([
                "-f",
                YTDLP_AUDIO_FORMAT,
                "--no-playlist",
                "--no-warnings",
                "--print",
                "after_move:filepath",
                "-o",
                &template.to_string_lossy(),
                page_url,
            ])
            .output()
            .map_err(|e| format!("yt-dlp download error: {}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("yt-dlp gagal: {}", stderr.trim()));
        }
        let printed = String::from_utf8_lossy(&output.stdout)
            .lines()
            .last()
            .unwrap_or("")
            .trim()
            .to_string();
        if !printed.is_empty() && Path::new(&printed).exists() {
            return Ok(PathBuf::from(printed));
        }
        for ext in ["m4a", "mp3", "mp4", "ogg", "wav", "flac", "aac"] {
            let candidate = downloads_dir.join(format!("{}.{}", base_name, ext));
            if candidate.exists() {
                return Ok(candidate);
            }
        }
        return Err("Download selesai, tetapi file hasil tidak ditemukan.".to_string());
    }

    if track.stream_url.is_empty() {
        return Err("URL audio tidak tersedia.".to_string());
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent("SpotLite/0.2")
        .build();
    let resp = agent
        .get(&track.stream_url)
        .call()
        .map_err(|e| format!("Download HTTP error: {}", e))?;

    let ext = guess_extension(resp.header("content-type"), &track.stream_url);
    let base_name = build_download_basename(&track.artist, &track.title);
    let dest = downloads_dir.join(format!("{}.{}", base_name, ext));
    let tmp = downloads_dir.join(format!("{}.{}.part", base_name, ext));

    let mut reader = resp.into_reader();
    let mut file = File::create(&tmp).map_err(|e| format!("Gagal membuat file: {}", e))?;
    io::copy(&mut reader, &mut file).map_err(|e| format!("Gagal menulis file: {}", e))?;
    drop(file);

    fs::rename(&tmp, &dest)
        .or_else(|_| {
            fs::copy(&tmp, &dest)?;
            fs::remove_file(&tmp)
        })
        .map_err(|e| format!("Gagal menyimpan file: {}", e))?;

    Ok(dest)
}

fn build_download_basename(artist: &str, title: &str) -> String {
    let a = artist.trim();
    let t = title.trim();
    let lower_a = a.to_lowercase();
    let lower_t = t.to_lowercase();
    // Avoid duplicating artist name when YouTube title already starts with "Artist - ..."
    if a.is_empty()
        || a.eq_ignore_ascii_case("youtube")
        || a.eq_ignore_ascii_case("unknown artist")
        || lower_t.starts_with(&lower_a)
    {
        sanitize_filename(t)
    } else {
        sanitize_filename(&format!("{} - {}", a, t))
    }
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "track".to_string()
    } else if trimmed.len() > 120 {
        trimmed.chars().take(120).collect()
    } else {
        trimmed.to_string()
    }
}

fn guess_extension(content_type: Option<&str>, url: &str) -> &'static str {
    if let Some(ct) = content_type {
        let ct = ct.to_ascii_lowercase();
        if ct.contains("flac") {
            return "flac";
        }
        if ct.contains("ogg") || ct.contains("vorbis") {
            return "ogg";
        }
        if ct.contains("wav") {
            return "wav";
        }
        if ct.contains("mp4") || ct.contains("m4a") {
            return "m4a";
        }
        if ct.contains("aac") {
            return "aac";
        }
        if ct.contains("mpeg") || ct.contains("mp3") {
            return "mp3";
        }
    }
    let lower = url.to_ascii_lowercase();
    for ext in ["flac", "ogg", "wav", "m4a", "aac", "mp3"] {
        if lower.contains(&format!(".{}", ext)) {
            return ext;
        }
    }
    "mp3"
}
