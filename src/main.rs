#![cfg_attr(all(not(debug_assertions), not(test)), windows_subsystem = "windows")]

use spotlite::gui::SpotLiteGui;
use spotlite::library;
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut folders: Vec<PathBuf> = Vec::new();
    let mut initial_server: Option<String> = None;
    let mut initial_token: Option<String> = None;
    let mut use_appdata = false;
    let mut explicit_data: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server" | "-s" => {
                if let Some(u) = args.next() {
                    initial_server = Some(u);
                }
            }
            "--token" | "-t" => {
                if let Some(t) = args.next() {
                    initial_token = Some(t);
                }
            }
            "--appdata" => use_appdata = true,
            "--portable" => use_appdata = false,
            "--data" => {
                if let Some(p) = args.next() {
                    explicit_data = Some(PathBuf::from(p));
                }
            }
            other if other.starts_with('-') => {}
            path => folders.push(PathBuf::from(path)),
        }
    }

    let data_path = library::resolve_data_path(explicit_data.as_deref(), use_appdata);
    if let Err(e) = SpotLiteGui::launch(data_path, folders, initial_server, initial_token) {
        eprintln!("SpotLite error: {}", e);
        std::process::exit(1);
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use spotlite::app::{App, Focus, InputMode, NavItem};
    use spotlite::audio::{AudioEngine, PlaybackStatus};
    use spotlite::library;
    use spotlite::model::{format_duration, RepeatMode, Rng64, SortField};
    use spotlite::online;
    use spotlite::remote::RemoteClient;
    use spotlite::server::{self, ServerState};
    use spotlite::ui;
    use std::fs;
    use std::io::Write;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlite_test_{}_{}", label, nonce));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_wav(path: &PathBuf, duration_secs: u32) {
        let sample_rate: u32 = 8000;
        let num_samples = sample_rate * duration_secs;
        let data_size = num_samples * 2;
        let file_size = 36 + data_size;

        let mut buf = Vec::with_capacity((44 + data_size) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&file_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            let t = i as f32 / sample_rate as f32;
            let sample = ((t * 440.0 * std::f32::consts::TAU).sin() * 4000.0) as i16;
            buf.extend_from_slice(&sample.to_le_bytes());
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(&buf).unwrap();
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn test_format_duration_and_url_helpers() {
        assert_eq!(format_duration(0), "00:00");
        assert_eq!(format_duration(65), "01:05");
        assert_eq!(format_duration(3661), "1:01:01");

        let direct = online::make_url_track("https://example.com/My%20Song.mp3", None);
        assert_eq!(direct.title, "My Song.mp3");
        assert!(!direct.is_live);

        let radio = online::make_url_track("https://stream.radio.id/live", Some("Prambors FM"));
        assert_eq!(radio.title, "Prambors FM");
        assert!(radio.is_live);

        let yt = online::make_url_track("https://youtu.be/dQw4w9WgXcQ", Some("Classic"));
        assert_eq!(yt.source, "YouTube");
        assert!(yt.page_url.is_some());

        assert_eq!(online::parse_hms_duration("04:15"), 255);
        assert_eq!(online::parse_hms_duration("1:02:05"), 3725);
        assert_eq!(online::parse_hms_duration("4.32"), 272);
        assert_eq!(online::parse_hms_duration("1.02.15"), 3735);

        let single = spotlite::model::OnlineTrack {
            title: "Last Child - Duka (Official Lyric Video)".to_string(),
            artist: "LAST CHILD".to_string(),
            album: "YouTube".to_string(),
            duration_secs: 272,
            stream_url: String::new(),
            page_url: None,
            cover_url: None,
            source: "YouTube".to_string(),
            is_live: false,
        };
        assert!(online::is_single_song_candidate(&single));

        let compilation = spotlite::model::OnlineTrack {
            title: "10 Lagu VIRGOUN & LAST CHILD Full Album".to_string(),
            duration_secs: 2400,
            ..single
        };
        assert!(!online::is_single_song_candidate(&compilation));
    }

    #[test]
    fn test_filename_fallback_and_rng_shuffle() {
        assert_eq!(
            library::parse_filename_fallback(&PathBuf::from(
                "D:/Music/Queen - Bohemian Rhapsody.mp3"
            )),
            ("Queen".to_string(), "Bohemian Rhapsody".to_string())
        );
        assert_eq!(
            library::parse_filename_fallback(&PathBuf::from("D:/Music/01 - Intro.flac")),
            ("Unknown Artist".to_string(), "Intro".to_string())
        );

        let mut rng = Rng64::with_seed(42);
        let mut items: Vec<usize> = (0..20).collect();
        rng.shuffle(&mut items);
        let mut sorted = items.clone();
        sorted.sort();
        assert_eq!(sorted, (0..20).collect::<Vec<_>>());
        assert_ne!(items, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn test_scan_cache_and_portable_paths() {
        let dir = make_temp_dir("scan");
        let wav1 = dir.join("Daft Punk - Harder Better.wav");
        let wav2 = dir.join("Nujabes - Feather.wav");
        write_test_wav(&wav1, 2);
        write_test_wav(&wav2, 3);

        let (tracks1, stats1) = library::scan_folders(std::slice::from_ref(&dir), &[]);
        assert_eq!(tracks1.len(), 2);
        assert_eq!(stats1.newly_parsed, 2);
        assert_eq!(stats1.from_cache, 0);

        let (tracks2, stats2) = library::scan_folders(std::slice::from_ref(&dir), &tracks1);
        assert_eq!(tracks2.len(), 2);
        assert_eq!(stats2.from_cache, 2);

        let dl = library::resolve_downloads_dir(&dir.join("spotlite_data.json"));
        assert_eq!(dl, dir.join("downloads"));

        // Regression test: scanning nested folder + \\?\ verbatim prefix must NEVER duplicate tracks!
        let sub = dir.join("downloads");
        fs::create_dir_all(&sub).unwrap();
        write_test_wav(&sub.join("Hindia - Evaluasi.wav"), 2);
        let verbatim = PathBuf::from(format!(r"\\?\{}", dir.display()));
        let (deduped, _) = library::scan_folders(&[verbatim, dir.clone(), sub], &[]);
        assert_eq!(deduped.len(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_lan_server_and_remote_client_end_to_end() {
        let dir = make_temp_dir("lan");
        let wav = dir.join("Server Artist - Remote Hit.wav");
        write_test_wav(&wav, 2);

        // Pick an ephemeral free localhost port
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let bind = format!("127.0.0.1:{}", port);
        let data_file = dir.join("spotlite_data.json");
        let state = Arc::new(Mutex::new(ServerState::load(
            data_file,
            vec![dir.clone()],
            Some("secret-token-123".to_string()),
            false,
        )));
        let _srv = server::start_server_background(&bind, state).unwrap();
        std::thread::sleep(Duration::from_millis(60));

        // Verify unauthenticated request is rejected with 401
        let unauth = RemoteClient::new(&format!("http://{}", bind));
        assert!(unauth.ping().is_err());

        // Verify authenticated client succeeds end-to-end
        let client = RemoteClient::with_token(
            &format!("http://{}", bind),
            Some("secret-token-123".to_string()),
        );
        let info = client.ping().unwrap();
        assert_eq!(info.track_count, 1);

        let lib = client.fetch_library().unwrap();
        assert_eq!(lib.tracks.len(), 1);
        let track = &lib.tracks[0];
        assert_eq!(track.title, "Remote Hit");
        assert!(track.stream_url.as_deref().unwrap().contains("/api/stream/"));

        // Verify HTTP Range streaming (206 Partial Content) works for seeking!
        let stream_url = track.stream_url.as_ref().unwrap();
        let resp = ureq::get(stream_url)
            .set("Range", "bytes=0-43")
            .call()
            .unwrap();
        assert_eq!(resp.status(), 206);
        let mut hdr = [0u8; 44];
        use std::io::Read;
        resp.into_reader().read_exact(&mut hdr).unwrap();
        assert_eq!(&hdr[0..4], b"RIFF");

        // Verify remote Like, Playlist creation, and Upload to server!
        let lib2 = client.toggle_like(&track.path).unwrap();
        assert_eq!(lib2.liked.len(), 1);

        let lib3 = client
            .playlist_action("create", Some("Server Chill"), None, None)
            .unwrap();
        assert_eq!(lib3.playlists.len(), 1);
        assert_eq!(lib3.playlists[0].name, "Server Chill");

        let upload_src = dir.join("Laptop Track.wav");
        write_test_wav(&upload_src, 1);
        let lib4 = client.upload_file_to_server(&upload_src).unwrap();
        let uploaded = lib4
            .tracks
            .iter()
            .find(|t| t.title == "Laptop Track")
            .cloned()
            .unwrap();

        // Verify remote permanent delete removes file & cleans library
        let lib5 = client.delete_track(&uploaded.id).unwrap();
        assert!(!lib5.tracks.iter().any(|t| t.id == uploaded.id));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_tui_app_and_renderer_80x24() {
        let dir = make_temp_dir("tui");
        let wav1 = dir.join("Artist A - Alpha Song.wav");
        let wav2 = dir.join("Artist B - Beta Song.wav");
        write_test_wav(&wav1, 2);
        write_test_wav(&wav2, 2);

        let data_file = dir.join("spotlite_data.json");
        let audio = AudioEngine::new(0.75);
        let mut app = App::new(data_file, vec![dir.clone()], false, audio);
        assert_eq!(app.tracks.len(), 2);
        assert_eq!(app.nav, NavItem::AllSongs);

        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(app.data.liked.len(), 1);

        app.handle_key(key(KeyCode::Char('o')));
        assert_eq!(app.data.sort_field, SortField::Artist);
        app.handle_key(key(KeyCode::Char('r')));
        assert_eq!(app.data.repeat, RepeatMode::All);

        for (w, h, ascii) in [(80, 24, false), (80, 24, true), (120, 36, false)] {
            app.ascii_mode = ascii;
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        }

        app.focus = Focus::Sidebar;
        app.handle_key(key(KeyCode::Char('?')));
        assert_eq!(app.input_mode, InputMode::Help);
        let _ = PlaybackStatus::Stopped;

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(all(windows, feature = "gui"))]
    #[test]
    fn test_windows_media_foundation_decoder_reads_and_seeks() {
        use rodio::Source;
        let dir = make_temp_dir("mf");
        let wav = dir.join("MF Test.wav");
        write_test_wav(&wav, 2);

        let mut src = spotlite::mf_audio::MfAudioSource::open(&wav, None).unwrap();
        assert_eq!(src.channels(), 1);
        assert_eq!(src.sample_rate(), 8000);
        let first_samples: Vec<f32> = (&mut src).take(1000).collect();
        assert_eq!(first_samples.len(), 1000);
        assert!(first_samples.iter().any(|s| s.abs() > 0.01));
        src.try_seek(Duration::from_secs(1)).unwrap();
        assert!(src.next().is_some());

        let _ = fs::remove_dir_all(&dir);
    }
}
