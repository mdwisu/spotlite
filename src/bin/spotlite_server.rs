use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use spotlite::app::App;
use spotlite::audio::{AudioEngine, PlaybackStatus};
use spotlite::library;
use spotlite::online;
use spotlite::server::{self, ServerState};
use spotlite::ui;
use std::fs;
use std::io::{self, BufRead, Stdout};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

struct ServerCli {
    host: String,
    port: u16,
    folders: Vec<PathBuf>,
    token: Option<String>,
    read_only: bool,
    background: bool,
    bg_worker: bool,
    startup_delay_ms: u64,
    stop_bg: bool,
    tui_mode: bool,
    serve_with_tui: bool,
    ascii_mode: bool,
    no_mouse: bool,
    use_appdata: bool,
    data_path: Option<PathBuf>,
}

enum ParseOutcome {
    Run(ServerCli),
    ExitOk,
    ExitErr(String),
}

fn parse_args() -> ParseOutcome {
    let mut args = std::env::args().skip(1);
    let mut opts = ServerCli {
        host: "0.0.0.0".to_string(),
        port: 8787,
        folders: Vec::new(),
        token: None,
        read_only: false,
        background: false,
        bg_worker: false,
        startup_delay_ms: 0,
        stop_bg: false,
        tui_mode: false,
        serve_with_tui: false,
        ascii_mode: false,
        no_mouse: false,
        use_appdata: false,
        data_path: None,
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return ParseOutcome::ExitOk;
            }
            "-V" | "--version" => {
                println!("spotlite-server {}", env!("CARGO_PKG_VERSION"));
                return ParseOutcome::ExitOk;
            }
            "-b" | "--background" | "--daemon" => opts.background = true,
            "--bg-worker" => opts.bg_worker = true,
            "--startup-delay-ms" => {
                if let Some(ms) = args.next().and_then(|s| s.parse::<u64>().ok()) {
                    opts.startup_delay_ms = ms.min(10_000);
                }
            }
            "--stop" => opts.stop_bg = true,
            "--read-only" => opts.read_only = true,
            "--tui" => opts.tui_mode = true,
            "--serve" => opts.serve_with_tui = true,
            "--ascii" => opts.ascii_mode = true,
            "--no-mouse" => opts.no_mouse = true,
            "--appdata" => opts.use_appdata = true,
            "--portable" => opts.use_appdata = false,
            "--token" | "-t" => match args.next() {
                Some(t) => opts.token = Some(t),
                None => return ParseOutcome::ExitErr("--token requires a password/token".into()),
            },
            "--host" => match args.next() {
                Some(h) => opts.host = h,
                None => return ParseOutcome::ExitErr("--host requires an IP address".into()),
            },
            "--port" | "-p" => match args.next().and_then(|s| s.parse::<u16>().ok()) {
                Some(p) => opts.port = p,
                None => return ParseOutcome::ExitErr("--port requires a valid port number".into()),
            },
            "--data" => match args.next() {
                Some(p) => opts.data_path = Some(PathBuf::from(p)),
                None => return ParseOutcome::ExitErr("--data requires a file path".into()),
            },
            other if other.starts_with('-') => {
                return ParseOutcome::ExitErr(format!(
                    "Unknown option '{}'. Run 'spotlite-server --help' for usage.",
                    other
                ));
            }
            path => opts.folders.push(PathBuf::from(path)),
        }
    }

    ParseOutcome::Run(opts)
}

fn print_help() {
    println!(
        "SpotLite Server {} - Ultra-lightweight portable Music Server & TUI for Windows Server 2012+\n\
         \n\
         USAGE:\n\
         \x20 spotlite-server [OPTIONS] [MUSIC_FOLDERS...]\n\
         \n\
         OPTIONS:\n\
         \x20 -b, --background  Run silently in the background with NO console window\n\
         \x20 --stop            Stop the silent background server\n\
         \x20 -t, --token <PW>  Protect server with an access password/token (saved to config)\n\
         \x20 --read-only       Allow listening/searching only (block uploads & playlist edits)\n\
         \x20 --host <IP>       Bind address (default: 0.0.0.0 for LAN/internet access)\n\
         \x20 -p, --port <PORT> TCP port (default: 8787)\n\
         \x20 --tui             Launch local terminal player UI instead of server\n\
         \x20 --serve           Also keep LAN streaming server active when running --tui\n\
         \x20 --ascii           Pure 7-bit ASCII borders in --tui mode\n\
         \x20 --no-mouse        Disable mouse capture in --tui mode\n\
         \x20 --appdata         Store config in %APPDATA% instead of portable folder\n\
         \x20 --data <PATH>     Custom JSON database/cache file path\n\
         \x20 -h, --help        Show help\n\
         \x20 -V, --version     Show version\n\
         \n\
         EXAMPLES:\n\
         \x20 spotlite-server --background --token rahasia123 D:\\music\n\
         \x20 spotlite-server --stop",
        env!("CARGO_PKG_VERSION")
    );
}

fn pid_file_path(data_path: &Path) -> PathBuf {
    data_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("spotlite-server.pid"))
        .unwrap_or_else(|| PathBuf::from("spotlite-server.pid"))
}

fn log_file_path(data_path: &Path) -> PathBuf {
    data_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("spotlite-server.log"))
        .unwrap_or_else(|| PathBuf::from("spotlite-server.log"))
}

fn stop_background_server(data_path: &Path) {
    let pid_path = pid_file_path(data_path);
    let Ok(raw) = fs::read_to_string(&pid_path) else {
        println!("No running background SpotLite Server found ({} missing).", pid_path.display());
        return;
    };
    let pid = raw.trim();
    if pid.is_empty() {
        let _ = fs::remove_file(&pid_path);
        println!("PID file was empty; cleaned up.");
        return;
    }

    #[cfg(windows)]
    let status = Command::new("taskkill")
        .args(["/PID", pid, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    #[cfg(not(windows))]
    let status = Command::new("kill").arg(pid).status();

    let _ = fs::remove_file(&pid_path);
    match status {
        Ok(s) if s.success() => println!("Stopped SpotLite background server (PID {}).", pid),
        _ => println!("Background server (PID {}) was already stopped; cleaned up PID file.", pid),
    }
}

fn spawn_detached_background(opts: &ServerCli, data_path: &Path) {
    // Auto-stop any existing background instance first so `--background` always restarts cleanly!
    let pid_path = pid_file_path(data_path);
    if pid_path.exists() {
        stop_background_server(data_path);
        std::thread::sleep(Duration::from_millis(350));
    }

    let Ok(exe) = std::env::current_exe() else {
        eprintln!("Error: cannot locate current executable path.");
        std::process::exit(1);
    };

    let mut cmd = Command::new(exe);
    cmd.arg("--bg-worker")
        .arg("--host")
        .arg(&opts.host)
        .arg("--port")
        .arg(opts.port.to_string())
        .arg("--data")
        .arg(data_path);

    if let Some(ref tok) = opts.token {
        cmd.arg("--token").arg(tok);
    }
    if opts.read_only {
        cmd.arg("--read-only");
    }
    for f in &opts.folders {
        cmd.arg(f);
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            let pid_path = pid_file_path(data_path);
            let _ = fs::write(&pid_path, pid.to_string());
            let lan_ip = server::detect_lan_ip().unwrap_or_else(|| "<IP-SERVER>".to_string());
            println!(
                "SpotLite Server berjalan diam-diam di background (PID: {}).",
                pid
            );
            println!("  Laptop Connect : http://{}:{}", lan_ip, opts.port);
            println!("  Log File       : {}", log_file_path(data_path).display());
            println!("  Stop Server    : spotlite-server.exe --stop");
        }
        Err(e) => {
            eprintln!("Failed to start background server: {}", e);
            std::process::exit(1);
        }
    }
}

fn main() {
    let opts = match parse_args() {
        ParseOutcome::Run(o) => o,
        ParseOutcome::ExitOk => return,
        ParseOutcome::ExitErr(msg) => {
            eprintln!("Error: {}", msg);
            std::process::exit(1);
        }
    };

    let data_path = library::resolve_data_path(opts.data_path.as_deref(), opts.use_appdata);

    // Clean up any leftover `.exe.old` from a previous remote self-update
    if let Ok(cur_exe) = std::env::current_exe() {
        let old_exe = cur_exe.with_extension("exe.old");
        if old_exe.exists() {
            let _ = fs::remove_file(&old_exe);
        }
    }

    if opts.startup_delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(opts.startup_delay_ms));
    }

    if opts.stop_bg {
        stop_background_server(&data_path);
        return;
    }

    if opts.background && !opts.bg_worker {
        spawn_detached_background(&opts, &data_path);
        return;
    }

    let bind_addr = format!("{}:{}", opts.host, opts.port);

    if opts.tui_mode {
        if opts.serve_with_tui {
            let st = Arc::new(Mutex::new(ServerState::load(
                data_path.clone(),
                opts.folders.clone(),
                opts.token.clone(),
                opts.read_only,
            )));
            if let Err(e) = server::start_server_background(&bind_addr, st) {
                eprintln!("Warning: could not start LAN server: {}", e);
            }
        }
        run_tui_mode(data_path, opts.folders, opts.ascii_mode, !opts.no_mouse);
        return;
    }

    // Load library + start HTTP server
    let mut initial_state = ServerState::load(
        data_path.clone(),
        opts.folders,
        opts.token,
        opts.read_only,
    );
    initial_state.restart_cfg = server::RestartConfig {
        host: opts.host.clone(),
        port: opts.port,
        read_only: opts.read_only,
    };
    let state = Arc::new(Mutex::new(initial_state));
    let (track_count, folder_count, downloads_dir, has_token, read_only) = {
        let st = state.lock().unwrap();
        (
            st.tracks.len(),
            st.data.folders.len(),
            st.downloads_dir.clone(),
            st.api_token.is_some(),
            st.read_only,
        )
    };

    let server_handle = match server::start_server_background(&bind_addr, Arc::clone(&state)) {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::write(log_file_path(&data_path), format!("ERROR: {}\n", e));
            if !opts.bg_worker {
                eprintln!("Error: {}", e);
            }
            std::process::exit(1);
        }
    };

    let lan_ip = server::detect_lan_ip().unwrap_or_else(|| "<IP-SERVER-KAMU>".to_string());
    let ytdlp_status = if online::find_ytdlp().is_some() {
        "FOUND (YouTube/SoundCloud search & download enabled!)"
    } else {
        "Not found (optional: drop yt-dlp.exe next to spotlite-server.exe)"
    };
    let auth_status = if has_token {
        "ENABLED (protected by access token)"
    } else {
        "OFF (recommend: --token <password> for public IP!)"
    };

    let banner = format!(
        "==================================================================\n\
         \x20 SpotLite Portable Server v{} (Windows Server 2012+ Ready)\n\
         ==================================================================\n\
         \x20 Local Address  : http://127.0.0.1:{}\n\
         \x20 Laptop Connect : http://{}:{}\n\
         \x20 Auth Token     : {}\n\
         \x20 Access Mode    : {}\n\
         \x20 Portable Data  : {}\n\
         \x20 Downloads Dir  : {}\n\
         \x20 Library        : {} songs across {} folder(s)\n\
         \x20 yt-dlp Status  : {}\n\
         ------------------------------------------------------------------\n\
         \x20 Windows Firewall (1x as Admin):\n\
         \x20 netsh advfirewall firewall add rule name=\"SpotLite\" dir=in action=allow protocol=TCP localport={}\n\
         ==================================================================\n",
        env!("CARGO_PKG_VERSION"),
        opts.port,
        lan_ip,
        opts.port,
        auth_status,
        if read_only { "READ-ONLY" } else { "FULL ACCESS" },
        data_path.display(),
        downloads_dir.display(),
        track_count,
        folder_count,
        ytdlp_status,
        opts.port
    );

    let _ = fs::write(log_file_path(&data_path), &banner);
    let _ = fs::write(pid_file_path(&data_path), std::process::id().to_string());

    if opts.bg_worker {
        // Silent background daemon: wait cleanly on HTTP server thread (0% idle CPU, no console!)
        let _ = server_handle.join();
        let _ = fs::remove_file(pid_file_path(&data_path));
        return;
    }

    print!("{}", banner);
    println!("  Commands: [r] Rescan   [q] Quit   (Tip: run with --background to hide CMD)");

    let stdin = io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        match line.trim().to_ascii_lowercase().as_str() {
            "r" | "rescan" => {
                let count = state.lock().unwrap().rescan();
                println!("[SpotLite] Rescanned library: {} songs ready.", count);
            }
            "q" | "quit" | "exit" => {
                println!("[SpotLite] Shutting down server cleanly...");
                let _ = fs::remove_file(pid_file_path(&data_path));
                break;
            }
            "" => {}
            other => {
                println!(
                    "[SpotLite] Unknown command '{}'. Use 'r' to rescan or 'q' to quit.",
                    other
                );
            }
        }
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    mouse_enabled: bool,
}

impl TerminalGuard {
    fn init(enable_mouse: bool) -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        if enable_mouse {
            let _ = execute!(stdout, EnableMouseCapture);
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self {
            terminal,
            mouse_enabled: enable_mouse,
        })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        if self.mouse_enabled {
            let _ = execute!(self.terminal.backend_mut(), DisableMouseCapture);
        }
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

fn run_tui_mode(
    data_path: PathBuf,
    folders: Vec<PathBuf>,
    ascii_mode: bool,
    enable_mouse: bool,
) {
    let saved = library::load_data(&data_path);
    let audio = AudioEngine::new(saved.volume);
    let mut app = App::new(data_path, folders, ascii_mode, audio);

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        if enable_mouse {
            let _ = execute!(stdout, DisableMouseCapture);
        }
        let _ = execute!(stdout, LeaveAlternateScreen);
        default_hook(info);
    }));

    let mut guard = match TerminalGuard::init(enable_mouse) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("Failed to initialize terminal UI: {}", e);
            std::process::exit(1);
        }
    };

    let mut needs_redraw = true;
    while !app.should_quit {
        app.tick();
        if needs_redraw {
            if guard.terminal.draw(|f| ui::draw(f, &mut app)).is_err() {
                break;
            }
            needs_redraw = false;
        }
        let snap = app.audio.snapshot();
        let poll_ms = if snap.status == PlaybackStatus::Playing {
            200
        } else {
            500
        };
        if event::poll(Duration::from_millis(poll_ms)).unwrap_or(false) {
            if let Ok(ev) = event::read() {
                match ev {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        app.handle_key(key);
                        needs_redraw = true;
                    }
                    Event::Mouse(mouse) => {
                        app.handle_mouse(mouse);
                        needs_redraw = true;
                    }
                    Event::Resize(_, _) => needs_redraw = true,
                    _ => {}
                }
            }
        } else if snap.status == PlaybackStatus::Playing || app.status_message.is_some() {
            needs_redraw = true;
        }
    }

    if app.dirty_config {
        app.save_config();
    }
    app.audio.stop();
}
