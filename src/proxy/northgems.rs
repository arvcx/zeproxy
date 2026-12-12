//! `/mods`, `/online` and the Zephyr Gazette data, from northgems.net.
//!
//! The request runs on a separate OS thread with its own current-thread Tokio
//! runtime, so it never blocks the proxy loop and never tries to start a
//! runtime inside the proxy's existing one. The result is polled from
//! [`Interceptor::tick`]: `/mods` and `/online` print it with `OnConsoleMessage`
//! (visible even with `/minimal`), while the Gazette opens a dialog.
//!
//! Only the fields we display are read: `ok`, `online`, `stale` and
//! `detail.mods[].ad` / `detail.mods[].durum`. Raw JSON, snippets and proxy
//! credentials are never logged or shown.

use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use serde::Deserialize;

use super::effect::Effect;
use super::interceptor::Interceptor;

const ENDPOINT: &str = "https://northgems.net/api/online";
const TIMEOUT: Duration = Duration::from_secs(15);

/// Status for the chat commands and the Gazette, or a generic error message.
pub(super) type FetchResult = Result<Status, &'static str>;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Mods,
    Online,
    Gazette,
}

/// The only API fields the proxy shows to the user.
#[derive(Debug, Default, Clone)]
pub(super) struct Status {
    pub online: u64,
    pub stale: bool,
    /// One `name - Online` line per moderator.
    pub mods: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Reply {
    ok: bool,
    online: u64,
    stale: bool,
    detail: Detail,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Detail {
    mods: Vec<Mod>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Mod {
    ad: String,
    durum: String,
}

/// `/mods`: one line per moderator, `name - Online`.
pub(super) fn mods(ic: &mut Interceptor, _: &[&str]) {
    start(ic, Kind::Mods);
}

/// `/online`: current player count from the same API.
pub(super) fn online(ic: &mut Interceptor, _: &[&str]) {
    start(ic, Kind::Online);
}

/// Refreshes the data shown in the Zephyr Gazette.
pub(super) fn gazette(ic: &mut Interceptor) {
    start(ic, Kind::Gazette);
}

fn start(ic: &mut Interceptor, kind: Kind) {
    let proxy = if ic.cfg.upstream.socks5.trim().is_empty() {
        None
    } else {
        Some(ic.cfg.upstream.socks5.clone())
    };
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("northgems-api".into())
        .spawn(move || {
            let _ = tx.send((kind, query(proxy, kind)));
        })
        .is_err()
    {
        super::commands::warn(ic, "could not start the request");
        return;
    }
    ic.northgems_rx = Some(rx);
}

/// Called from the proxy loop; never blocks.
pub(super) fn poll(ic: &mut Interceptor) {
    let Some(rx) = ic.northgems_rx.take() else { return };
    match rx.try_recv() {
        Ok((kind, Ok(status))) => {
            ic.northgems_status = Some(status);
            match kind {
                Kind::Mods => {
                    for line in render_mods(ic.northgems_status.as_ref().unwrap()) {
                        ic.emit(Effect::console(line));
                    }
                }
                Kind::Online => {
                    let line = render_online(ic.northgems_status.as_ref().unwrap());
                    ic.emit(Effect::console(line));
                }
                Kind::Gazette => {
                    let markup = super::tools::gazette_markup(ic);
                    ic.emit(Effect::dialog(markup));
                }
            }
        }
        Ok((_, Err(message))) => super::commands::warn(ic, message),
        Err(TryRecvError::Empty) => ic.northgems_rx = Some(rx),
        Err(TryRecvError::Disconnected) => {}
    }
}

fn query(proxy: Option<String>, kind: Kind) -> FetchResult {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "HTTP runtime error")?;
    rt.block_on(fetch(proxy, kind))
}

async fn fetch(proxy: Option<String>, kind: Kind) -> FetchResult {
    let mut builder = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .user_agent(concat!("zephyr/", env!("CARGO_PKG_VERSION")));
    if let Some(raw) = proxy {
        let parsed = crate::proxy::socks5::Socks5Proxy::parse(&raw).map_err(|_| "invalid SOCKS5 proxy")?;
        builder = builder
            .proxy(reqwest::Proxy::all(parsed.http_url()).map_err(|_| "invalid SOCKS5 proxy")?);
    }
    let client = builder.build().map_err(|_| "HTTP client error")?;
    let response = client
        .get(ENDPOINT)
        .send()
        .await
        .map_err(|_| "could not reach northgems.net")?;
    let response = response
        .error_for_status()
        .map_err(|_| "northgems.net returned an error")?;
    let body = response
        .text()
        .await
        .map_err(|_| "could not read the northgems.net response")?;
    let reply = parse_reply(&body)?;
    if !reply.ok {
        return Err("northgems.net reported an error");
    }
    let _ = kind; // all three callers want the same fields
    Ok(Status::from(&reply))
}

fn parse_reply(body: &str) -> Result<Reply, &'static str> {
    serde_json::from_str(body).map_err(|_| "unexpected response format")
}

impl From<&Reply> for Status {
    fn from(reply: &Reply) -> Self {
        let mods = reply
            .detail
            .mods
            .iter()
            .filter(|m| !m.ad.trim().is_empty())
            .map(|m| format!("{} - {}", m.ad.trim(), capitalize(&m.durum)))
            .collect();
        Self {
            online: reply.online,
            stale: reply.stale,
            mods,
        }
    }
}

fn render_mods(status: &Status) -> Vec<String> {
    if status.mods.is_empty() {
        vec!["No moderators reported".to_string()]
    } else {
        status.mods.clone()
    }
}

fn render_online(status: &Status) -> String {
    let mut line = format!("Players online: {}", status.online);
    if status.stale {
        line.push_str(" (stale)");
    }
    line
}

/// `durum` is Turkish for "status"; show it as `Online`, `Offline`, ...
fn capitalize(status: &str) -> String {
    let lower = status.trim().to_ascii_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "ok": true,
        "online": 98336,
        "at": "2026-11-22T07:26:53.685Z",
        "age_s": 4,
        "stale": false,
        "detail": {
            "src": "Moderator Checker 2",
            "pattern": 3,
            "snippet": " Update **<t:1795332401:R> **Player Count : 98336 **",
            "mods": [
                { "ad": "windyplay", "durum": "online" }
            ],
            "mods_at": "2026-11-22T05:29:18.426Z"
        }
    }"#;

    #[test]
    fn parses_the_sample_reply() {
        let reply = parse_reply(SAMPLE).expect("sample must parse");
        assert!(reply.ok);
        assert!(!reply.stale);
        assert_eq!(reply.online, 98336);
        assert_eq!(reply.detail.mods.len(), 1);
        assert_eq!(reply.detail.mods[0].ad, "windyplay");
        assert_eq!(reply.detail.mods[0].durum, "online");
        let status = Status::from(&reply);
        assert_eq!(status.online, 98336);
        assert_eq!(status.mods, vec!["windyplay - Online"]);
    }

    #[test]
    fn capitalizes_the_status() {
        assert_eq!(capitalize("online"), "Online");
        assert_eq!(capitalize(" OFFLINE "), "Offline");
        assert_eq!(capitalize(""), "");
    }

    #[test]
    fn renders_one_console_line_per_moderator() {
        let status = Status::from(&parse_reply(SAMPLE).unwrap());
        assert_eq!(render_mods(&status), vec!["windyplay - Online"]);
    }

    #[test]
    fn renders_the_player_count() {
        let status = Status::from(&parse_reply(SAMPLE).unwrap());
        assert_eq!(render_online(&status), "Players online: 98336");
    }

    #[test]
    fn tolerates_missing_fields() {
        let status = Status::from(&parse_reply(r#"{"online": 5}"#).expect("sparse JSON must parse"));
        assert_eq!(render_online(&status), "Players online: 5");
        assert_eq!(render_mods(&status), vec!["No moderators reported"]);
    }

    #[test]
    fn marks_stale_counts() {
        let status = Status::from(&parse_reply(r#"{"ok":true,"online":7,"stale":true}"#).unwrap());
        assert_eq!(render_online(&status), "Players online: 7 (stale)");
    }

    #[test]
    fn rejects_malformed_json() {
        assert!(parse_reply("not json").is_err());
    }
}
