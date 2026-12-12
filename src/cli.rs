//! The terminal console: the proxy's only face now.
//!
//! One screen, four panels: a header with the live connection chips, the
//! session and feature panels, the log tail, and the command line. The proxy
//! starts with the console (and asks for administrator rights when the hosts
//! file needs them); closing the console stops it and restores the hosts file.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::{DefaultTerminal, Frame};

use crate::config::Config;
use crate::console_log::{self, Record, Source};
use crate::engine::{self, Engine, StartError};
use crate::state::{Shared, Snapshot};

const TICK: Duration = Duration::from_millis(120);

// Palette. A little cold, a little neon: readable on dark consoles.
const ACCENT: Color = Color::Rgb(110, 205, 245);
const PINK: Color = Color::Rgb(255, 120, 190);
const DIM: Color = Color::Rgb(120, 125, 145);
const FAINT: Color = Color::Rgb(70, 76, 96);
const GOOD: Color = Color::Rgb(120, 220, 140);
const BAD: Color = Color::Rgb(240, 105, 120);
const WARN: Color = Color::Rgb(245, 200, 110);
const TEXT: Color = Color::Rgb(228, 232, 240);
/// Deep slate used as the strip behind the status chips.
const STRIP: Color = Color::Rgb(30, 36, 50);

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

pub fn run(cfg: Config, elevated: bool) -> Result<()> {
    prepare_console();
    if cfg.system.manage_hosts && !is_admin() {
        if elevated {
            bail!("this process still has no administrator rights, so the hosts file cannot be edited");
        }
        // Only the UAC prompt should be visible while we hand over to the
        // elevated copy; hide the launcher's own console first.
        hide_console();
        relaunch_as_admin()?;
        println!("ZeP restarted with administrator rights.");
        return Ok(());
    }

    console_log::welcome(
        env!("CARGO_PKG_VERSION"),
        elevated || is_admin(),
        cfg.system.manage_hosts,
        cfg.proxy.http_port,
        cfg.proxy.enet_port,
    );

    let engine = match Engine::start(cfg.clone()) {
        Ok(e) => e,
        Err(StartError::NeedAdmin) => bail!(
            "the hosts file needs administrator rights: start zephyrproxy elevated, \
             or set system.manage_hosts = false in config.toml"
        ),
        Err(StartError::Other(e)) => return Err(e),
    };

    if cfg.system.launch_game {
        match engine::launch_game(&cfg) {
            Ok(()) => console_log::note("starting Growtopia…"),
            Err(e) => console_log::note(format!("could not start Growtopia: {e:#}")),
        }
    }

    let shared = engine.shared.clone();
    spawn_shutdown_watch(shared.clone());

    let mut app = App::new(shared, cfg);
    let outcome = ratatui::run(|terminal| app.run(terminal));
    let stopped = engine.stop();
    println!(
        "\nZeP — ZephyrProxy stopped{}",
        if stopped.is_ok() { " — hosts file restored." } else { "." }
    );
    outcome?;
    stopped?;
    if crate::proxy::RESTART.load(Ordering::Relaxed) {
        relaunch()?;
    }
    Ok(())
}

/// Starts a fresh copy of this executable once this process is gone, so the
/// ports and the hosts file it owned are free again.
fn relaunch() -> Result<()> {
    let exe = std::env::current_exe()?;
    let path = exe.display().to_string().replace('\'', "''");
    // PowerShell keeps running after we exit and starts the new copy a
    // moment later; running it elevated is free, since this one already is.
    std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &format!("Start-Sleep -Milliseconds 1200; Start-Process -FilePath '{path}' -ArgumentList '--elevated'"),
        ])
        .spawn()?;
    println!("ZeP restarting…");
    Ok(())
}

// ── console commands ─────────────────────────────────────────────────────────

struct App {
    shared: Arc<Shared>,
    cfg: Config,
    snapshot: Snapshot,
    input: String,
    /// Lines hidden from the bottom of the log (0 = following the tail).
    scroll: usize,
    started: Instant,
    quit: bool,
}

impl App {
    fn new(shared: Arc<Shared>, cfg: Config) -> Self {
        Self {
            shared,
            cfg,
            snapshot: Snapshot::default(),
            input: String::new(),
            scroll: 0,
            started: Instant::now(),
            quit: false,
        }
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        // The wheel scrolls the log, so mouse events have to reach us.
        let _ = execute!(io::stdout(), EnableMouseCapture);
        let result = self.event_loop(terminal);
        let _ = execute!(io::stdout(), DisableMouseCapture);
        result
    }

    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            self.snapshot = self.shared.snapshot();
            terminal.draw(|frame| self.draw(frame))?;
            if event::poll(TICK)? {
                match event::read()? {
                    Event::Key(key)
                        if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                    {
                        self.on_key(key);
                    }
                    Event::Mouse(mouse) => self.on_mouse(mouse),
                    _ => {}
                }
            }
            if self.quit
                || SHUTDOWN.load(Ordering::Relaxed)
                || self.shared.finished()
                || crate::proxy::RESTART.load(Ordering::Relaxed)
            {
                break Ok(());
            }
        }
    }

    /// Wheel up scrolls back through the log, wheel down returns to the tail.
    fn on_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_by(3),
            MouseEventKind::ScrollDown => self.scroll_by(-3),
            _ => {}
        }
    }

    /// `lines > 0` scrolls back (older lines), `< 0` scrolls toward the tail.
    fn scroll_by(&mut self, lines: i32) {
        let len = console_log::snapshot().len();
        let next = self.scroll as i64 + lines as i64;
        self.scroll = next.clamp(0, len as i64) as usize;
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.quit = true;
                self.shared.request_stop();
            }
            KeyCode::Char('l') if ctrl => console_log::clear(),
            KeyCode::Char(c) if !ctrl => self.input.push(c),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Esc => self.input.clear(),
            KeyCode::Enter => {
                let line = std::mem::take(&mut self.input);
                self.submit(&line);
                self.scroll = 0;
            }
            KeyCode::Up => self.scroll = (self.scroll + 3).min(console_log::snapshot().len()),
            KeyCode::PageUp => self.scroll = (self.scroll + 15).min(console_log::snapshot().len()),
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(3),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(15),
            KeyCode::Home => self.scroll = console_log::snapshot().len(),
            KeyCode::End => self.scroll = 0,
            KeyCode::Tab => self.complete(),
            _ => {}
        }
    }

    /// Completes the word under the cursor against the console and proxy commands.
    fn complete(&mut self) {
        let (head, word) = match self.input.rfind(' ') {
            Some(i) => (&self.input[..=i], &self.input[i + 1..]),
            None => ("", self.input.as_str()),
        };
        if word.is_empty() {
            return;
        }
        let candidates = command_names();
        if let Some(hit) = candidates.iter().find(|c| c.starts_with(word)) {
            self.input = format!("{head}{hit} ");
        }
    }

    fn submit(&mut self, raw: &str) {
        let line = raw.trim();
        if line.is_empty() {
            return;
        }
        console_log::command(line);
        let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        match name.to_ascii_lowercase().as_str() {
            "help" | "?" => self.help(rest.eq_ignore_ascii_case("all")),
            "status" => self.status(),
            "clear" | "cls" => console_log::clear(),
            "quit" | "exit" => {
                self.quit = true;
                self.shared.request_stop();
            }
            "speed" => match rest.parse::<u64>() {
                Ok(ms) if (1..=500).contains(&ms) => self.forward(&format!("tp speed {ms}")),
                _ => console_log::note("speed must be a number of milliseconds from 1 to 500"),
            },
            "key" if !rest.is_empty() => self.forward(&format!("tp key {rest}")),
            "open" => self.open_game(),
            _ => self.forward(line),
        }
    }

    fn forward(&mut self, line: &str) {
        self.shared.command(line.to_string());
        console_log::note(format!("→ {line}"));
    }

    /// `open`: start Growtopia now, the same launch the proxy does at startup
    /// when `system.launch_game` is set.
    fn open_game(&self) {
        match engine::launch_game(&self.cfg) {
            Ok(()) => console_log::note("starting Growtopia…"),
            Err(e) => console_log::note(format!("could not start Growtopia: {e:#}")),
        }
    }

    fn help(&self, all: bool) {
        if all {
            for (name, usage, help) in crate::proxy::command_catalog() {
                let line = if usage.is_empty() {
                    format!("{name:<14} {help}")
                } else {
                    format!("{name:<14} {usage:<20} {help}")
                };
                console_log::note(line);
            }
            return;
        }
        for line in [
            "console commands:",
            "  help                this list",
            "  help all            every in-game proxy command",
            "  status              connection and session summary",
            "  speed <1-500>       teleport step in milliseconds per tile",
            "  key <combo>         teleport trigger: T, Ctrl+T, F1, Mouse4",
            "  open                start Growtopia",
            "  clear               empty the log panel (Ctrl+L)",
            "  quit                stop the proxy and restore the hosts file",
            "anything else is sent to the proxy, e.g. tp, warp, back, spin, dropall",
        ] {
            console_log::note(line);
        }
    }

    fn status(&self) {
        let s = &self.snapshot;
        let on = |b: bool| if b { "on" } else { "off" };
        console_log::note(format!(
            "proxy {} · game {} · server {} · {}",
            if self.shared.finished() { "stopped" } else { "running" },
            if s.game_connected { "connected" } else { "waiting" },
            if s.server_connected { "connected" } else { "waiting" },
            if self.shared.tls_failed() { "TLS certificate rejected (run `zephyrproxy cert install`)" } else { "TLS ok" },
        ));
        console_log::note(format!(
            "{} · world {} · level {} · {} gems · {} WL {} DL {} BGL",
            s.name.as_deref().unwrap_or("not logged in"),
            s.world.as_deref().unwrap_or("-"),
            s.level.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            s.gems.map(thousands).unwrap_or_else(|| "-".into()),
            s.locks.0,
            s.locks.1,
            s.locks.2,
        ));
        console_log::note(format!(
            "teleport {} {} ms {} · wheel zoom {} · hide clothes {} · me {} · formalize {} · auto change {}",
            on(s.teleport),
            s.teleport_step_ms,
            s.teleport_key,
            on(s.wheel_zoom),
            on(s.hide_clothes),
            on(s.me),
            on(s.formalize),
            on(s.auto_change),
        ));
        console_log::note(format!(
            "drops fast {} trash {} · collect {}{} · roulette {} {}{} · autosave {} · minimal {} · hide level {}",
            on(s.fast_drop),
            on(s.fast_trash),
            on(s.auto_collect),
            s.collect_only.as_ref().map(|i| format!(" · only {i}")).unwrap_or_default(),
            on(s.roulette_enabled),
            s.roulette_mode,
            if s.roulette_instant { " · instant" } else { "" },
            on(s.autosave),
            on(s.minimal),
            on(s.hide_level),
        ));
        console_log::note(format!(
            "wrench {} · ping alert {} · spam {} · auto pull {} · auto ban {} · ban words {}",
            s.wrench.as_deref().unwrap_or("off"),
            s.ping_alert_ms.map(|ms| format!("{ms} ms")).unwrap_or_else(|| "off".into()),
            if s.spam_running { "running" } else { "idle" },
            on(s.auto_pull),
            on(s.auto_ban),
            on(s.ban_words),
        ));
        console_log::note(format!(
            "surgery tips {} auto {} next {} briefs {} food {} · track drops {} · vends {} · saved worlds {}",
            on(s.surgery_tips),
            on(s.surgery_auto),
            on(s.surgery_next),
            on(s.surgery_briefs),
            on(s.surgery_food),
            on(s.track_drops),
            s.vends_known,
            if s.saved_worlds.is_empty() {
                "none".to_string()
            } else {
                s.saved_worlds.iter().map(|(w, _)| w.as_str()).take(5).collect::<Vec<_>>().join(", ")
            },
        ));
        let surgery = s
            .surg_stats
            .map(|(saved, failed, session_saved, session_failed)| {
                format!(" · surgeries {saved}/{failed} total, {session_saved}/{session_failed} session")
            })
            .unwrap_or_default();
        let last_spins = s
            .spin_history
            .iter()
            .take(3)
            .map(|(player, number, colour)| format!("{player} {number}{colour}"))
            .collect::<Vec<_>>()
            .join(", ");
        console_log::note(format!(
            "roulette total {} ({} red · {} black · {} green){}{}",
            s.spins.total,
            s.spins.red,
            s.spins.black,
            s.spins.green,
            if last_spins.is_empty() { String::new() } else { format!(" · last {last_spins}") },
            surgery,
        ));
        console_log::note(format!(
            "recent numbers {} · {} items · {} players nearby",
            s.spins
                .recent
                .iter()
                .take(5)
                .map(|(number, colour)| format!("{number}{colour}"))
                .collect::<Vec<_>>()
                .join(" "),
            s.inventory_items,
            s.players.len(),
        ));
    }

    // ── drawing ──────────────────────────────────────────────────────────────

    fn draw(&self, frame: &mut Frame) {
        let area = frame.area();
        let rows = Layout::vertical([
            Constraint::Length(4),
            Constraint::Length(8),
            Constraint::Min(6),
            Constraint::Length(4),
        ])
        .split(area);
        self.draw_header(frame, rows[0]);

        let cols = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(rows[1]);
        self.draw_session(frame, cols[0]);
        self.draw_features(frame, cols[1]);

        self.draw_log(frame, rows[2]);
        self.draw_input(frame, rows[3]);
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let block = panel("ZeP");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let cols = Layout::horizontal([Constraint::Percentage(64), Constraint::Percentage(36)]).split(inner);

        let s = &self.snapshot;
        let alive = !self.shared.finished();
        let brand = Line::from(vec![
            Span::styled(" ◆ ", Style::new().fg(PINK).add_modifier(Modifier::BOLD)),
            Span::styled("ZeP", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled("  Zephyr Proxy", Style::new().fg(PINK)),
            Span::styled("   growtopia mitm", Style::new().fg(DIM)),
        ]);
        let chips = Line::from(vec![
            Span::raw(" "),
            chip("proxy", alive),
            chip("game", s.game_connected),
            chip("server", s.server_connected),
        ]);
        frame.render_widget(Paragraph::new(vec![brand, chips]), cols[0]);

        let clock = console_log::stamp(self.started.elapsed());
        let place = self
            .snapshot
            .server
            .clone()
            .unwrap_or_else(|| format!("{}:{}", self.cfg.proxy.local_ip, self.cfg.proxy.enet_port));
        let right = vec![
            Line::from(Span::styled(
                format!("v{}  {clock}", env!("CARGO_PKG_VERSION")),
                Style::new().fg(DIM),
            )),
            Line::from(Span::styled(place, Style::new().fg(ACCENT))),
        ];
        frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
    }

    fn draw_session(&self, frame: &mut Frame, area: Rect) {
        let block = panel(" session ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let cols = Layout::horizontal([Constraint::Percentage(52), Constraint::Percentage(48)]).split(inner);
        let s = &self.snapshot;

        let left = vec![
            field("name", s.name.clone().unwrap_or_else(|| "—".into()), TEXT),
            field("world", s.world.clone().unwrap_or_else(|| "—".into()), ACCENT),
            field("level", s.level.map(|v| v.to_string()).unwrap_or_else(|| "—".into()), TEXT),
            field("gems", s.gems.map(thousands).unwrap_or_else(|| "—".into()), TEXT),
            field("players", s.players.len().to_string(), TEXT),
        ];
        let right = vec![
            field(
                "locks",
                format!("{} WL · {} DL · {} BGL", s.locks.0, s.locks.1, s.locks.2),
                WARN,
            ),
            field("items", s.inventory_items.to_string(), TEXT),
            field(
                "server",
                s.server.clone().unwrap_or_else(|| "not connected".into()),
                TEXT,
            ),
            field("ping", ping_text(s), GOOD),
            field("prefix", self.cfg.command.prefix.clone(), PINK),
        ];
        frame.render_widget(Paragraph::new(left), cols[0]);
        frame.render_widget(Paragraph::new(right), cols[1]);
    }

    fn draw_features(&self, frame: &mut Frame, area: Rect) {
        let block = panel(" features ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let s = &self.snapshot;

        let rows = vec![
            field(
                "teleport",
                format!(
                    "{} · {} ms · {}",
                    on_off(s.teleport),
                    s.teleport_step_ms,
                    s.teleport_key
                ),
                if s.teleport { GOOD } else { DIM },
            ),
            field(
                "drops",
                format!("fast {} · trash {}", on_off(s.fast_drop), on_off(s.fast_trash)),
                TEXT,
            ),
            field(
                "collect",
                format!(
                    "{} · {} tiles{}",
                    on_off(s.auto_collect),
                    s.collect_range,
                    s.collect_only
                        .as_ref()
                        .map(|i| format!(" · only {i}"))
                        .unwrap_or_default()
                ),
                TEXT,
            ),
            field(
                "roulette",
                format!(
                    "{} · {}{}",
                    on_off(s.roulette_enabled),
                    s.roulette_mode,
                    if s.roulette_instant { " · instant" } else { "" }
                ),
                TEXT,
            ),
            field(
                "autosave",
                format!("{} · minimal {}", on_off(s.autosave), on_off(s.minimal)),
                TEXT,
            ),
            field(
                "extras",
                format!(
                    "hide level {} · spam {}",
                    on_off(s.hide_level),
                    if s.spam_running { "running" } else { "idle" }
                ),
                TEXT,
            ),
        ];
        frame.render_widget(Paragraph::new(rows), inner);
    }

    fn draw_log(&self, frame: &mut Frame, area: Rect) {
        let title = if self.scroll > 0 {
            format!(" log  ({} lines up · End to follow) ", self.scroll)
        } else {
            " log ".to_string()
        };
        let block = panel(&title);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let records = console_log::snapshot();
        let height = inner.height as usize;
        let end = records.len().saturating_sub(self.scroll);
        let start = end.saturating_sub(height);
        let width = inner.width.saturating_sub(1) as usize; // leave a column for the bar
        let lines = records[start..end].iter().map(|r| record_line(r, width)).collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), inner);

        // Scrollbar hugs the right border; only shows its thumb when scrolled back.
        let mut bar = ScrollbarState::new(records.len().saturating_sub(height)).position(start);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .style(Style::new().fg(FAINT))
                .thumb_style(Style::new().fg(ACCENT)),
            area,
            &mut bar,
        );
    }

    fn draw_input(&self, frame: &mut Frame, area: Rect) {
        let block = panel(" command ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(inner);

        let room = rows[0].width as usize;
        let prompt = " zephyr › ";
        let text = tail(&self.input, room.saturating_sub(prompt.len() + 1));
        let cursor = if (self.started.elapsed().as_millis() / 500) % 2 == 0 { "▌" } else { " " };
        let line = Line::from(vec![
            Span::styled(prompt, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(text, Style::new().fg(TEXT)),
            Span::styled(cursor, Style::new().fg(ACCENT)),
        ]);
        frame.render_widget(Paragraph::new(line), rows[0]);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " help · status · speed <1-500> · key <combo> · clear · quit ",
                Style::new().fg(DIM),
            ))),
            rows[1],
        );
    }
}

// ── pieces ───────────────────────────────────────────────────────────────────

fn panel(title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(FAINT))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        )))
}

/// A status pill: a coloured dot and a label on the strip background.
fn chip(label: &str, on: bool) -> Span<'static> {
    let color = if on { GOOD } else { DIM };
    Span::styled(
        format!(" ● {label} "),
        Style::new().fg(color).bg(STRIP).add_modifier(Modifier::BOLD),
    )
}

fn field(label: &str, value: impl Into<String>, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {label:<10}"), Style::new().fg(DIM)),
        Span::styled(value.into(), Style::new().fg(color)),
    ])
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn ping_text(s: &Snapshot) -> String {
    match (s.client_ping_ms, s.server_ping_ms) {
        (Some(a), Some(b)) => format!("{a} ms game · {b} ms server"),
        (Some(a), None) => format!("{a} ms game"),
        (None, Some(b)) => format!("{b} ms server"),
        (None, None) => "—".into(),
    }
}

fn record_line(record: &Record, width: usize) -> Line<'static> {
    let (tag, tag_color, text_color) = match record.source {
        Source::Command => ("»", PINK, TEXT),
        Source::Note => ("·", ACCENT, DIM),
        Source::Log => match record.level {
            tracing::Level::ERROR => ("ERR", BAD, BAD),
            tracing::Level::WARN => ("WRN", WARN, WARN),
            tracing::Level::INFO => ("INF", ACCENT, TEXT),
            tracing::Level::DEBUG => ("DBG", DIM, DIM),
            tracing::Level::TRACE => ("TRC", DIM, DIM),
        },
    };
    let stamp = console_log::stamp(record.at);
    // 2 borders + " [hh:mm:ss] TAG " is 18 columns; keep the message inside.
    let room = width.saturating_sub(19).max(8);
    let text = record.text.chars().take(room).collect::<String>();
    Line::from(vec![
        Span::styled(format!(" {stamp} "), Style::new().fg(DIM)),
        Span::styled(format!("{tag:<3} "), Style::new().fg(tag_color).add_modifier(Modifier::BOLD)),
        Span::styled(text, Style::new().fg(text_color)),
    ])
}

fn tail(text: &str, take: usize) -> String {
    let chars = text.chars().count();
    if chars <= take {
        return text.to_string();
    }
    text.chars().skip(chars - take).collect()
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn command_names() -> Vec<&'static str> {
    let mut names = vec!["help", "status", "speed", "key", "open", "clear", "quit", "exit"];
    names.extend(crate::proxy::command_catalog().into_iter().map(|(name, _, _)| name));
    names.sort_unstable();
    names.dedup();
    names
}

// ── administrator restart ────────────────────────────────────────────────────

/// UTF-8 code page and a proper window title. Without the code page the
/// console's glyphs (`●`, `›`, `▌`) turn into mojibake on legacy conhost.
#[cfg(windows)]
fn prepare_console() {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleOutputCP(cp: u32) -> i32;
        fn SetConsoleCP(cp: u32) -> i32;
        fn SetConsoleTitleW(title: *const u16) -> i32;
    }
    const CP_UTF8: u32 = 65001;
    let title: Vec<u16> = std::ffi::OsStr::new("ZeP — ZephyrProxy")
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: the title buffer is NUL-terminated and alive for the call.
    unsafe {
        SetConsoleOutputCP(CP_UTF8);
        SetConsoleCP(CP_UTF8);
        SetConsoleTitleW(title.as_ptr());
    }
}

#[cfg(not(windows))]
fn prepare_console() {}

/// Hides this process's own console window, for the short-lived elevation
/// launcher: a double-click then shows the UAC prompt and nothing else. A
/// console we merely inherited — the terminal ZeP was started from — is left
/// alone, so an interactive shell never disappears.
#[cfg(windows)]
fn hide_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleWindow() -> isize;
        fn GetCurrentProcessId() -> u32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }
    const SW_HIDE: i32 = 0;
    // SAFETY: the window handle is only read; `owner` is a valid local
    // out-parameter for the owning process id.
    unsafe {
        let hwnd = GetConsoleWindow();
        if hwnd == 0 {
            return;
        }
        let mut owner: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == GetCurrentProcessId() {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

#[cfg(not(windows))]
fn hide_console() {}

#[cfg(windows)]
fn is_admin() -> bool {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    // SAFETY: plain Win32 call without pointers.
    unsafe { IsUserAnAdmin() != 0 }
}

#[cfg(not(windows))]
fn is_admin() -> bool {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    unsafe { libc_geteuid() == 0 }
}

#[cfg(not(windows))]
unsafe fn libc_geteuid() -> u32 {
    0
}

#[cfg(windows)]
fn relaunch_as_admin() -> Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(hwnd: isize, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
    }
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let exe = std::env::current_exe()?;
    let dir = std::env::current_dir()?;
    let (op, file, params, dir) = (
        wide("runas".as_ref()),
        wide(exe.as_os_str()),
        wide("--elevated".as_ref()),
        wide(dir.as_os_str()),
    );
    const SW_SHOWNORMAL: i32 = 1;
    // SAFETY: all strings are NUL-terminated UTF-16 buffers alive for the call.
    let r = unsafe { ShellExecuteW(0, op.as_ptr(), file.as_ptr(), params.as_ptr(), dir.as_ptr(), SW_SHOWNORMAL) };
    if r > 32 {
        Ok(())
    } else {
        bail!("Windows refused the administrator prompt (code {r})")
    }
}

#[cfg(not(windows))]
fn relaunch_as_admin() -> Result<()> {
    bail!("run this program as root")
}

// ── shutdown ─────────────────────────────────────────────────────────────────

/// Ctrl+C (outside raw mode), console close, logoff and shutdown all stop the
/// proxy cleanly. Windows gives a few seconds on console close, enough to put
/// the hosts file back.
fn spawn_shutdown_watch(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("shutdown".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                return;
            };
            rt.block_on(async {
                if let Ok(name) = shutdown_signal().await {
                    console_log::note(format!("{name}: stopping…"));
                    SHUTDOWN.store(true, Ordering::Relaxed);
                    shared.request_stop();
                }
            });
        })
        .ok();
}

#[cfg(windows)]
async fn shutdown_signal() -> io::Result<&'static str> {
    use tokio::signal::windows;
    let mut close = windows::ctrl_close()?;
    let mut brk = windows::ctrl_break()?;
    let mut logoff = windows::ctrl_logoff()?;
    let mut shutdown = windows::ctrl_shutdown()?;
    tokio::select! {
        r = tokio::signal::ctrl_c() => r.map(|_| "Ctrl+C"),
        _ = close.recv() => Ok("console window close"),
        _ = brk.recv() => Ok("Ctrl+Break"),
        _ = logoff.recv() => Ok("logoff"),
        _ = shutdown.recv() => Ok("system shutdown"),
    }
}

#[cfg(not(windows))]
async fn shutdown_signal() -> io::Result<&'static str> {
    tokio::signal::ctrl_c().await.map(|_| "Ctrl+C")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// The panels must fit a normal console without panicking or losing the
    /// frame; this is the only way to exercise the drawing code headlessly.
    #[test]
    fn console_renders_at_common_sizes() {
        let app = App::new(Arc::new(Shared::default()), Config::default());
        for (width, height) in [(100, 30), (80, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            let mut text = String::new();
            for y in 0..buffer.area.height {
                for x in 0..buffer.area.width {
                    text.push_str(buffer[(x, y)].symbol());
                }
            }
            assert!(text.contains("Zephyr"), "{width}x{height}");
            assert!(text.contains("session"), "{width}x{height}");
            assert!(text.contains("features"), "{width}x{height}");
            assert!(text.contains("command"), "{width}x{height}");
        }
    }
}
