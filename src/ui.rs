use crate::app::{App, Focus, InputMode, NavItem};
use crate::audio::{AudioSnapshot, PlaybackStatus};
use crate::model::{format_duration, paths_equal, RepeatMode};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Row, Table, Wrap};
use ratatui::Frame;

// Standard 16-color ANSI palette: crisp on modern Windows Terminal AND Windows Server 2012 conhost.exe.
const SPOTIFY_GREEN: Color = Color::Green;
const SPOTIFY_BRIGHT: Color = Color::LightGreen;
const TEXT_PRIMARY: Color = Color::White;
const TEXT_SECONDARY: Color = Color::Gray;
const TEXT_MUTED: Color = Color::DarkGray;
const ACCENT_WARN: Color = Color::Yellow;
const ACCENT_ERR: Color = Color::Red;
const ACCENT_INFO: Color = Color::Cyan;
const HIGHLIGHT_BG: Color = Color::DarkGray;

const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

struct Glyphs {
    play: &'static str,
    pause: &'static str,
    like_on: &'static str,
    like_off: &'static str,
    bar_fill: char,
    bar_head: char,
    bar_empty: char,
    vol_fill: char,
    vol_empty: char,
}

impl Glyphs {
    fn for_mode(ascii: bool) -> Self {
        if ascii {
            Self {
                play: ">",
                pause: "||",
                like_on: "<3",
                like_off: "  ",
                bar_fill: '=',
                bar_head: '>',
                bar_empty: '-',
                vol_fill: '#',
                vol_empty: '-',
            }
        } else {
            Self {
                play: ">",
                pause: "||",
                like_on: "<3",
                like_off: "  ",
                bar_fill: '=',
                bar_head: 'o',
                bar_empty: '-',
                vol_fill: '#',
                vol_empty: '.',
            }
        }
    }
}

fn styled_block<'a>(title: impl Into<String>, focused: bool, ascii: bool) -> Block<'a> {
    let border_color = if focused { SPOTIFY_GREEN } else { TEXT_MUTED };
    let mut b = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default()
                .fg(if focused { SPOTIFY_BRIGHT } else { TEXT_SECONDARY })
                .add_modifier(Modifier::BOLD),
        ));
    if ascii {
        b = b.border_set(ASCII_BORDER);
    }
    b
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let snap = app.audio.snapshot();
    let glyphs = Glyphs::for_mode(app.ascii_mode);
    let area = frame.area();

    // Vertical layout: Top Header (3) | Middle Content (Min 8) | Player Dock (5) | Status Bar (1)
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(5),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(frame, app, root[0]);

    // Middle horizontal split: Sidebar (24 cols or 20 on narrow screens) | Main Content
    let sidebar_width = if area.width < 90 { 20 } else { 24 };
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(sidebar_width), Constraint::Min(30)])
        .split(root[1]);

    app.regions.sidebar = body[0];
    app.regions.main_list = body[1];

    draw_sidebar(frame, app, body[0]);
    draw_main(frame, app, &snap, &glyphs, body[1]);
    draw_player_dock(frame, app, &snap, &glyphs, root[2]);
    draw_status_bar(frame, app, &snap, root[3]);

    // Render modal overlays on top
    match app.input_mode.clone() {
        InputMode::AddFolder => draw_input_modal(
            frame,
            "Add Music Folder",
            "Enter full folder path (e.g. D:\\Music or C:\\Users\\Admin\\Music):",
            &app.input_buffer,
            app.ascii_mode,
        ),
        InputMode::NewPlaylist => draw_input_modal(
            frame,
            "New Playlist",
            "Enter playlist name:",
            &app.input_buffer,
            app.ascii_mode,
        ),
        InputMode::RenamePlaylist(_) => draw_input_modal(
            frame,
            "Rename Playlist",
            "Enter new playlist name:",
            &app.input_buffer,
            app.ascii_mode,
        ),
        InputMode::AddToPlaylist { selected, .. } => {
            draw_playlist_picker_modal(frame, app, selected);
        }
        InputMode::Help => draw_help_modal(frame, app.ascii_mode),
        InputMode::Normal | InputMode::Search => {}
    }
}

fn draw_header(frame: &mut Frame, app: &mut App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(18),
            Constraint::Min(20),
            Constraint::Length(26),
        ])
        .split(area);

    app.regions.search_bar = chunks[1];

    // Brand badge
    let brand_block = styled_block("SPOTLITE", false, app.ascii_mode);
    let brand = Paragraph::new(Line::from(vec![
        Span::styled(
            " ((o)) ",
            Style::default()
                .fg(SPOTIFY_BRIGHT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "SpotLite",
            Style::default()
                .fg(TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
    ]))
    .block(brand_block)
    .alignment(Alignment::Center);
    frame.render_widget(brand, chunks[0]);

    // Search bar
    let searching = app.input_mode == InputMode::Search;
    let search_title = if searching {
        "Search (Enter: apply, Esc: clear)"
    } else {
        "Search [/]"
    };
    let search_text = if searching {
        Line::from(vec![
            Span::styled(&app.search_query, Style::default().fg(TEXT_PRIMARY)),
            Span::styled("_", Style::default().fg(SPOTIFY_BRIGHT)),
        ])
    } else if app.search_query.is_empty() {
        Line::from(Span::styled(
            "Press '/' to search songs, artists, or albums...",
            Style::default().fg(TEXT_MUTED),
        ))
    } else {
        Line::from(vec![
            Span::styled("Filter: ", Style::default().fg(SPOTIFY_GREEN)),
            Span::styled(
                &app.search_query,
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  (Esc to clear)", Style::default().fg(TEXT_MUTED)),
        ])
    };
    let search_widget =
        Paragraph::new(search_text).block(styled_block(search_title, searching, app.ascii_mode));
    frame.render_widget(search_widget, chunks[1]);

    // Library quick stats
    let stats_text = format!(
        "{} songs | {} liked",
        app.tracks.len(),
        app.data.liked.len()
    );
    let stats = Paragraph::new(Line::from(Span::styled(
        stats_text,
        Style::default().fg(TEXT_SECONDARY),
    )))
    .block(styled_block("Library", false, app.ascii_mode))
    .alignment(Alignment::Center);
    frame.render_widget(stats, chunks[2]);
}

fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let block = styled_block("Navigation", focused, app.ascii_mode);

    let mut items: Vec<ListItem> = Vec::new();
    let core_entries: [(NavItem, String); 4] = [
        (NavItem::AllSongs, format!("[1] All Songs ({})", app.tracks.len())),
        (NavItem::LikedSongs, format!("[2] Liked ({})", app.data.liked.len())),
        (NavItem::Queue, format!("[3] Queue ({})", app.queue.len())),
        (NavItem::Folders, format!("[4] Folders ({})", app.data.folders.len())),
    ];

    for (nav_item, label) in core_entries {
        let active = app.nav == nav_item;
        let style = if active && focused {
            Style::default()
                .fg(Color::Black)
                .bg(SPOTIFY_GREEN)
                .add_modifier(Modifier::BOLD)
        } else if active {
            Style::default()
                .fg(SPOTIFY_BRIGHT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT_PRIMARY)
        };
        let prefix = if active { "> " } else { "  " };
        items.push(ListItem::new(format!("{}{}", prefix, label)).style(style));
    }

    // Spacer + Playlist Section Header
    items.push(ListItem::new(""));
    items.push(
        ListItem::new("PLAYLISTS [n: new]").style(
            Style::default()
                .fg(TEXT_MUTED)
                .add_modifier(Modifier::BOLD),
        ),
    );

    if app.data.playlists.is_empty() {
        items.push(ListItem::new("  (none yet)").style(Style::default().fg(TEXT_MUTED)));
    } else {
        for (i, pl) in app.data.playlists.iter().enumerate() {
            let active = app.nav == NavItem::Playlist(i);
            let style = if active && focused {
                Style::default()
                    .fg(Color::Black)
                    .bg(SPOTIFY_GREEN)
                    .add_modifier(Modifier::BOLD)
            } else if active {
                Style::default()
                    .fg(SPOTIFY_BRIGHT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT_SECONDARY)
            };
            let prefix = if active { "> " } else { "  " };
            let label = format!("{}{} ({})", prefix, truncate(&pl.name, 14), pl.tracks.len());
            items.push(ListItem::new(label).style(style));
        }
    }

    let list = List::new(items).block(block);
    frame.render_widget(list, area);
}

fn draw_main(
    frame: &mut Frame,
    app: &mut App,
    snap: &AudioSnapshot,
    glyphs: &Glyphs,
    area: Rect,
) {
    let focused = app.focus == Focus::Main;
    match app.nav {
        NavItem::Folders => draw_folders_view(frame, app, focused, area),
        _ => draw_tracks_view(frame, app, snap, glyphs, focused, area),
    }
}

fn draw_folders_view(frame: &mut Frame, app: &mut App, focused: bool, area: Rect) {
    let title = format!(
        "Music Folders ({}) - [f] Add  [d] Remove  [R] Rescan",
        app.data.folders.len()
    );
    let block = styled_block(title, focused, app.ascii_mode);
    let inner = block.inner(area);
    app.regions.main_table_body = inner;

    if app.data.folders.is_empty() {
        let msg = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                "No music folders configured yet.",
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Press [f] to add a folder containing MP3, FLAC, OGG, WAV, or M4A files.",
                Style::default().fg(SPOTIFY_BRIGHT),
            )),
            Line::from(Span::styled(
                "Tip: You can also start SpotLite with a folder: spotlite.exe D:\\Music",
                Style::default().fg(TEXT_SECONDARY),
            )),
        ])
        .block(block)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });
        frame.render_widget(msg, area);
        return;
    }

    let visible_height = inner.height.max(1) as usize;
    adjust_scroll(app.main_index, &mut app.main_scroll, visible_height);

    let items: Vec<ListItem> = app
        .data
        .folders
        .iter()
        .enumerate()
        .skip(app.main_scroll)
        .take(visible_height)
        .map(|(i, folder)| {
            let exists = folder.exists();
            let selected = i == app.main_index;
            let status = if exists { "[OK]" } else { "[MISSING]" };
            let text = format!("  {}  {}", status, folder.display());
            let style = if selected && focused {
                Style::default()
                    .fg(Color::Black)
                    .bg(SPOTIFY_GREEN)
                    .add_modifier(Modifier::BOLD)
            } else if selected {
                Style::default().fg(SPOTIFY_BRIGHT).bg(HIGHLIGHT_BG)
            } else if !exists {
                Style::default().fg(ACCENT_ERR)
            } else {
                Style::default().fg(TEXT_PRIMARY)
            };
            ListItem::new(text).style(style)
        })
        .collect();

    let list = List::new(items).block(block);
    frame.render_widget(list, area);
}

fn draw_tracks_view(
    frame: &mut Frame,
    app: &mut App,
    snap: &AudioSnapshot,
    glyphs: &Glyphs,
    focused: bool,
    area: Rect,
) {
    let view_title = match app.nav {
        NavItem::AllSongs => format!(
            "All Songs - Sort: {} {} [o/O]",
            app.data.sort_field.label(),
            if app.data.sort_asc { "ASC" } else { "DESC" }
        ),
        NavItem::LikedSongs => "Liked Songs".to_string(),
        NavItem::Queue => "Play Queue - [d] Remove  [C] Clear".to_string(),
        NavItem::Playlist(idx) => {
            let name = app
                .data
                .playlists
                .get(idx)
                .map(|p| p.name.as_str())
                .unwrap_or("Playlist");
            format!("Playlist: {} - [E] Rename  [d] Remove Track", name)
        }
        NavItem::Folders => unreachable!(),
    };

    let block = styled_block(view_title, focused, app.ascii_mode);
    let inner = block.inner(area);

    if app.main_item_count() == 0 {
        app.regions.main_table_body = Rect::default();
        let (headline, hint) = if !app.search_query.is_empty() {
            (
                format!("No tracks matching \"{}\"", app.search_query),
                "Press [Esc] to clear your search filter.",
            )
        } else {
            match app.nav {
                NavItem::AllSongs => (
                    "Your music library is empty.".to_string(),
                    "Press [f] to add a music folder (MP3, FLAC, OGG, WAV, M4A) or run: spotlite D:\\Music",
                ),
                NavItem::LikedSongs => (
                    "No Liked Songs yet.".to_string(),
                    "Select any song in All Songs and press [l] to like it.",
                ),
                NavItem::Queue => (
                    "Play Queue is empty.".to_string(),
                    "Select any song and press [e] to add it to Up Next.",
                ),
                NavItem::Playlist(_) => (
                    "This playlist has no songs yet.".to_string(),
                    "Go to All Songs ([1]), pick a song, and press [a] to add it here.",
                ),
                NavItem::Folders => unreachable!(),
            }
        };

        let empty = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                headline,
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(hint, Style::default().fg(SPOTIFY_BRIGHT))),
        ])
        .block(block)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });
        frame.render_widget(empty, area);
        return;
    }

    // Reserve 1 line for table header
    let body_rect = Rect {
        x: inner.x,
        y: inner.y.saturating_add(1),
        width: inner.width,
        height: inner.height.saturating_sub(1),
    };
    app.regions.main_table_body = body_rect;

    let visible_rows = body_rect.height.max(1) as usize;
    adjust_scroll(app.main_index, &mut app.main_scroll, visible_rows);
    let scroll_offset = app.main_scroll;
    let selected_idx = app.main_index;
    let tracks = app.visible_tracks();

    let header = Row::new(vec!["#", "Title", "Artist", "Album", "Time", "Like"])
        .style(
            Style::default()
                .fg(TEXT_MUTED)
                .add_modifier(Modifier::BOLD),
        );

    let rows: Vec<Row> = tracks
        .iter()
        .enumerate()
        .skip(scroll_offset)
        .take(visible_rows)
        .map(|(idx, track)| {
            let is_playing = snap
                .current_path
                .as_deref()
                .map(|p| paths_equal(p, &track.path))
                .unwrap_or(false);
            let is_selected = idx == selected_idx;
            let is_liked = app.is_liked(&track.path);

            let num_cell = if is_playing {
                if snap.status == PlaybackStatus::Playing {
                    format!(" {} ", glyphs.play)
                } else {
                    format!(" {} ", glyphs.pause)
                }
            } else {
                format!("{:>3}", idx + 1)
            };

            let like_cell = if is_liked {
                glyphs.like_on
            } else {
                glyphs.like_off
            };

            let row_style = if is_selected && focused {
                Style::default()
                    .fg(Color::Black)
                    .bg(SPOTIFY_GREEN)
                    .add_modifier(Modifier::BOLD)
            } else if is_selected {
                Style::default()
                    .fg(if is_playing { SPOTIFY_BRIGHT } else { TEXT_PRIMARY })
                    .bg(HIGHLIGHT_BG)
            } else if is_playing {
                Style::default()
                    .fg(SPOTIFY_BRIGHT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT_PRIMARY)
            };

            Row::new(vec![
                num_cell,
                track.title.clone(),
                track.artist.clone(),
                track.album.clone(),
                format_duration(track.duration_secs),
                like_cell.to_string(),
            ])
            .style(row_style)
        })
        .collect();

    let widths = [
        Constraint::Length(4),
        Constraint::Percentage(36),
        Constraint::Percentage(24),
        Constraint::Percentage(24),
        Constraint::Length(7),
        Constraint::Length(4),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1);
    frame.render_widget(table, area);
}

fn draw_player_dock(
    frame: &mut Frame,
    app: &mut App,
    snap: &AudioSnapshot,
    glyphs: &Glyphs,
    area: Rect,
) {
    let dock_title = match snap.status {
        PlaybackStatus::Playing => "NOW PLAYING",
        PlaybackStatus::Paused => "PAUSED",
        PlaybackStatus::Stopped => "STOPPED",
    };
    let block = styled_block(dock_title, snap.status == PlaybackStatus::Playing, app.ascii_mode);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 30 {
        return;
    }

    // Split player dock into Left (Track Info) | Center (Controls + Progress) | Right (Mode + Volume)
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(30),
            Constraint::Percentage(44),
            Constraint::Percentage(26),
        ])
        .split(inner);

    // --- LEFT: Track Title & Artist ---
    let (title_str, sub_str, liked) = if let Some(track) = app.current_track(snap) {
        (
            track.title.clone(),
            track.display_subtitle(),
            app.is_liked(&track.path),
        )
    } else if let Some(ref p) = snap.current_path {
        (
            p.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Unknown")
                .to_string(),
            String::new(),
            app.is_liked(p),
        )
    } else {
        (
            "Nothing playing".to_string(),
            "Select a track and press Enter".to_string(),
            false,
        )
    };

    let max_left = cols[0].width.saturating_sub(5) as usize;
    let left_lines = vec![
        Line::from(vec![
            Span::styled(
                truncate(&title_str, max_left),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if liked {
                    format!(" {}", glyphs.like_on)
                } else {
                    String::new()
                },
                Style::default().fg(SPOTIFY_BRIGHT),
            ),
        ]),
        Line::from(Span::styled(
            truncate(&sub_str, cols[0].width.saturating_sub(1) as usize),
            Style::default().fg(TEXT_SECONDARY),
        )),
    ];
    frame.render_widget(Paragraph::new(left_lines), cols[0]);

    // --- CENTER: Transport Buttons + Progress Bar ---
    let center_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)])
        .split(cols[1]);

    let play_btn_label = if snap.status == PlaybackStatus::Playing {
        format!("[ {} ]", glyphs.pause)
    } else {
        format!("[ {} ]", glyphs.play)
    };
    let prev_btn = "[|<]";
    let next_btn = "[>|]";
    let controls_str = format!("{}  {}  {}", prev_btn, play_btn_label, next_btn);
    let controls_len = controls_str.len() as u16;
    let start_x = center_rows[0]
        .x
        .saturating_add(center_rows[0].width.saturating_sub(controls_len) / 2);

    // Record exact mouse button hitboxes
    app.regions.btn_prev = Rect::new(start_x, center_rows[0].y, prev_btn.len() as u16, 1);
    app.regions.btn_play = Rect::new(
        start_x + prev_btn.len() as u16 + 2,
        center_rows[0].y,
        play_btn_label.len() as u16,
        1,
    );
    app.regions.btn_next = Rect::new(
        start_x + prev_btn.len() as u16 + 2 + play_btn_label.len() as u16 + 2,
        center_rows[0].y,
        next_btn.len() as u16,
        1,
    );

    let controls_line = Line::from(vec![
        Span::styled(prev_btn, Style::default().fg(TEXT_SECONDARY)),
        Span::raw("  "),
        Span::styled(
            play_btn_label,
            Style::default()
                .fg(SPOTIFY_BRIGHT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(next_btn, Style::default().fg(TEXT_SECONDARY)),
    ]);
    frame.render_widget(
        Paragraph::new(controls_line).alignment(Alignment::Center),
        center_rows[0],
    );

    // Progress bar row
    let elapsed_s = format_duration(snap.position_secs);
    let total_s = format_duration(snap.duration_secs);
    let time_overhead = (elapsed_s.len() + total_s.len() + 4) as u16;
    let bar_width = center_rows[1].width.saturating_sub(time_overhead).max(6) as usize;
    let ratio = if snap.duration_secs > 0 {
        (snap.position_secs as f64 / snap.duration_secs as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = ((ratio * bar_width as f64).round() as usize).min(bar_width);
    let mut bar_left = String::with_capacity(bar_width);
    let mut bar_right = String::with_capacity(bar_width);
    for i in 0..bar_width {
        if i + 1 < filled {
            bar_left.push(glyphs.bar_fill);
        } else if i + 1 == filled && filled > 0 {
            bar_left.push(glyphs.bar_head);
        } else {
            bar_right.push(glyphs.bar_empty);
        }
    }

    let bar_start_x = center_rows[1].x + elapsed_s.len() as u16 + 2;
    app.regions.progress_bar = Rect::new(bar_start_x, center_rows[1].y, bar_width as u16, 1);

    let progress_line = Line::from(vec![
        Span::styled(elapsed_s, Style::default().fg(TEXT_SECONDARY)),
        Span::raw(" ["),
        Span::styled(bar_left, Style::default().fg(SPOTIFY_BRIGHT)),
        Span::styled(bar_right, Style::default().fg(TEXT_MUTED)),
        Span::raw("] "),
        Span::styled(total_s, Style::default().fg(TEXT_SECONDARY)),
    ]);
    frame.render_widget(Paragraph::new(progress_line), center_rows[1]);

    // --- RIGHT: Shuffle / Repeat & Volume ---
    let right_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Min(0)])
        .split(cols[2]);

    let shf_style = if app.data.shuffle {
        Style::default()
            .fg(SPOTIFY_BRIGHT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT_MUTED)
    };
    let rpt_style = if app.data.repeat != RepeatMode::Off {
        Style::default()
            .fg(SPOTIFY_BRIGHT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT_MUTED)
    };

    let modes_line = Line::from(vec![
        Span::styled(
            if app.data.shuffle { "SHF:ON " } else { "SHF:OFF" },
            shf_style,
        ),
        Span::raw("  "),
        Span::styled(format!("RPT:{}", app.data.repeat.label()), rpt_style),
    ]);
    frame.render_widget(
        Paragraph::new(modes_line).alignment(Alignment::Right),
        right_rows[0],
    );

    // Volume bar
    let vol_pct = (snap.volume * 100.0).round() as u32;
    let vol_bar_w: usize = if right_rows[1].width >= 22 { 10 } else { 6 };
    let vol_filled = if snap.muted {
        0
    } else {
        ((snap.volume.min(1.0) * vol_bar_w as f32).round() as usize).min(vol_bar_w)
    };
    let vol_on: String = std::iter::repeat_n(glyphs.vol_fill, vol_filled).collect();
    let vol_off: String =
        std::iter::repeat_n(glyphs.vol_empty, vol_bar_w.saturating_sub(vol_filled)).collect();
    let vol_label = if snap.muted {
        "MUTE".to_string()
    } else {
        format!("{:>3}%", vol_pct)
    };

    let total_vol_len = (4 + 1 + vol_bar_w + 2 + vol_label.len()) as u16;
    let vol_start_x = right_rows[1]
        .x
        .saturating_add(right_rows[1].width.saturating_sub(total_vol_len))
        .saturating_add(5);
    app.regions.volume_bar = Rect::new(vol_start_x, right_rows[1].y, vol_bar_w as u16, 1);

    let vol_line = Line::from(vec![
        Span::styled("VOL ", Style::default().fg(TEXT_SECONDARY)),
        Span::raw("["),
        Span::styled(
            vol_on,
            Style::default().fg(if snap.muted { ACCENT_ERR } else { SPOTIFY_GREEN }),
        ),
        Span::styled(vol_off, Style::default().fg(TEXT_MUTED)),
        Span::raw("] "),
        Span::styled(
            vol_label,
            Style::default().fg(if snap.muted { ACCENT_ERR } else { TEXT_PRIMARY }),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(vol_line).alignment(Alignment::Right),
        right_rows[1],
    );
}

fn draw_status_bar(frame: &mut Frame, app: &App, snap: &AudioSnapshot, area: Rect) {
    let line = if let Some(msg) = app.active_status() {
        let color = if msg.starts_with("Audio:") || msg.starts_with("Warning:") {
            ACCENT_WARN
        } else {
            SPOTIFY_BRIGHT
        };
        Line::from(Span::styled(
            format!(" {}", msg),
            Style::default().fg(color),
        ))
    } else if !snap.audio_available {
        Line::from(Span::styled(
            " No audio output detected (press [A] to retry after starting Windows Audio service) | [?] Help  [q] Quit",
            Style::default().fg(ACCENT_WARN),
        ))
    } else {
        Line::from(Span::styled(
            " [Space] Play/Pause  [Enter] Play  [</>] Prev/Next  [Left/Right] Seek  [-/+] Vol  [/] Search  [l] Like  [e] Queue  [a] Playlist  [f] Folder  [?] Help  [q] Quit",
            Style::default().fg(TEXT_MUTED),
        ))
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_input_modal(
    frame: &mut Frame,
    title: &str,
    prompt: &str,
    buffer: &str,
    ascii: bool,
) {
    let popup = centered_rect(64, 7, frame.area());
    frame.render_widget(Clear, popup);

    let block = styled_block(title, true, ascii);
    let content = vec![
        Line::from(Span::styled(prompt, Style::default().fg(TEXT_SECONDARY))),
        Line::from(""),
        Line::from(vec![
            Span::styled("> ", Style::default().fg(SPOTIFY_BRIGHT)),
            Span::styled(buffer, Style::default().fg(TEXT_PRIMARY)),
            Span::styled("_", Style::default().fg(SPOTIFY_BRIGHT)),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "[Enter] Confirm   [Esc] Cancel",
            Style::default().fg(TEXT_MUTED),
        )),
    ];
    let p = Paragraph::new(content).block(block).wrap(Wrap { trim: false });
    frame.render_widget(p, popup);
}

fn draw_playlist_picker_modal(frame: &mut Frame, app: &App, selected: usize) {
    let height = (app.data.playlists.len() as u16 + 5).clamp(7, 16);
    let popup = centered_rect(50, height, frame.area());
    frame.render_widget(Clear, popup);

    let block = styled_block("Add Song to Playlist (Enter / Esc)", true, app.ascii_mode);
    let items: Vec<ListItem> = app
        .data
        .playlists
        .iter()
        .enumerate()
        .map(|(i, pl)| {
            let style = if i == selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(SPOTIFY_GREEN)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT_PRIMARY)
            };
            ListItem::new(format!("  {} ({} tracks)", pl.name, pl.tracks.len())).style(style)
        })
        .collect();
    frame.render_widget(List::new(items).block(block), popup);
}

fn draw_help_modal(frame: &mut Frame, ascii: bool) {
    let popup = centered_rect(72, 22, frame.area());
    frame.render_widget(Clear, popup);

    let block = styled_block("SpotLite Keyboard & Mouse Controls (Esc / ? to close)", true, ascii);
    let lines = vec![
        help_row("Playback", "[Enter] Play selected   [Space] Play/Pause   [x] Stop"),
        help_row("Tracks", "[>] / [N] Next   [<] / [P] Prev   [Left/Right] Seek +/-5s   [[/]] +/-15s"),
        help_row("Audio", "[+/-] Volume   [m] Mute   [s] Shuffle   [r] Repeat   [A] Reconnect Audio"),
        help_row("Navigate", "[Tab] Switch Pane   [Up/Down/j/k] Move   [1-4] All/Liked/Queue/Folders"),
        help_row("Search", "[/] Live search songs/artists/albums   [Esc] Clear search"),
        help_row("Sort", "[o] Cycle sort (Title/Artist/Album/Duration)   [O] Reverse order"),
        help_row("Library", "[f] Add folder   [R]/[F5] Rescan   [l] Like/Unlike   [e] Add to Queue"),
        help_row("Playlists", "[n] New playlist   [a] Add track to playlist   [E] Rename   [d] Remove"),
        help_row("Queue", "[C] Clear queue   [d] Remove selected item"),
        help_row("Mouse", "Click sidebar/tracks, double-click to play, click progress/volume/buttons"),
        help_row("Quit", "[q] / [F10] / [Ctrl+C] Save & exit cleanly"),
        Line::from(""),
        Line::from(Span::styled(
            "Supported formats: MP3, FLAC, OGG, WAV, M4A, AAC (100% pure Rust)",
            Style::default().fg(ACCENT_INFO),
        )),
    ];
    let p = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });
    frame.render_widget(p, popup);
}

fn help_row<'a>(cat: &'a str, desc: &'a str) -> Line<'a> {
    Line::from(vec![
        Span::styled(
            format!("{:<10} ", cat),
            Style::default()
                .fg(SPOTIFY_BRIGHT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(desc, Style::default().fg(TEXT_PRIMARY)),
    ])
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let w = (area.width * percent_x / 100).max(36).min(area.width);
    let h = height.min(area.height);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn adjust_scroll(selected: usize, scroll: &mut usize, visible_rows: usize) {
    if visible_rows == 0 {
        *scroll = 0;
        return;
    }
    if selected < *scroll {
        *scroll = selected;
    } else if selected >= *scroll + visible_rows {
        *scroll = selected + 1 - visible_rows;
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}
