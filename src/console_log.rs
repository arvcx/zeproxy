//! Log lines kept in memory for the terminal console.
//!
//! `tracing` events are copied here by [`layer`] (level + message + age), so
//! the TUI can show them without ever writing to stderr: a stray `println!`
//! would paint over the panels. The same buffer also carries the lines the
//! console itself produces (typed commands, local notes).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Plenty for scrollback; the buffer drops the oldest lines beyond this.
const MAX_LINES: usize = 4000;

/// Where a line came from; the console colours them differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A `tracing` event from the proxy.
    Log,
    /// A command the operator typed here.
    Command,
    /// A note from the console itself ("speed must be 1-500 ms").
    Note,
}

#[derive(Debug, Clone)]
pub struct Record {
    pub source: Source,
    pub level: Level,
    pub text: String,
    /// Time since the process started.
    pub at: Duration,
}

static LINES: Mutex<VecDeque<Arc<Record>>> = Mutex::new(VecDeque::new());
static START: OnceLock<Instant> = OnceLock::new();

fn elapsed() -> Duration {
    START.get_or_init(Instant::now).elapsed()
}

fn push(source: Source, level: Level, text: String) {
    let record = Arc::new(Record { source, level, text, at: elapsed() });
    if let Ok(mut lines) = LINES.lock() {
        lines.push_back(record);
        while lines.len() > MAX_LINES {
            lines.pop_front();
        }
    }
}

/// Every buffered line, oldest first. Cloning `Arc`s keeps a redraw cheap.
pub fn snapshot() -> Vec<Arc<Record>> {
    LINES.lock().map(|l| l.iter().cloned().collect()).unwrap_or_default()
}

pub fn clear() {
    if let Ok(mut l) = LINES.lock() {
        l.clear();
    }
}

/// A line the operator typed.
pub fn command(text: impl Into<String>) {
    push(Source::Command, Level::INFO, text.into());
}

/// A line from the console itself.
pub fn note(text: impl Into<String>) {
    push(Source::Note, Level::INFO, text.into());
}

pub fn welcome(version: &str, elevated: bool, hosts: bool, http: u16, enet: u16) {
    note(format!("ZeP — ZephyrProxy v{version} — growtopia mitm proxy"));
    note(format!(
        "rights: {}   hosts: {}   https: {http}   enet: {enet}",
        if elevated { "administrator" } else { "user" },
        if hosts { "managed" } else { "manual" },
    ));
    note("type `help` for the console commands; everything else runs as a proxy command");
}

/// `[hh:mm:ss]` from a duration since launch.
pub fn stamp(d: Duration) -> String {
    let s = d.as_secs();
    format!("[{:02}:{:02}:{:02}]", s / 3600, (s % 3600) / 60, s % 60)
}

// ── tracing layer ────────────────────────────────────────────────────────────

/// Copies events into the ring buffer. Add it right before the console line,
/// never alongside a stderr writer while the TUI owns the screen.
pub struct ConsoleLayer;

pub const fn layer() -> ConsoleLayer {
    ConsoleLayer
}

impl<S: Subscriber> Layer<S> for ConsoleLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut text = fields.message;
        if !fields.rest.is_empty() {
            text.push(' ');
            text.push_str(&fields.rest.join(" "));
        }
        push(Source::Log, event.metadata().level().clone(), text);
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: Vec<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.rest.push(format!("{}={value}", field.name()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            use std::fmt::Write;
            let _ = write!(self.message, "{value:?}");
        } else {
            self.rest.push(format!("{}={value:?}", field.name()));
        }
    }
}
