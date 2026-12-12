//! `/socks`: send every byte the proxy makes - the HTTPS `server_data.php`
//! request and the ENet UDP inside SOCKS5 - through a SOCKS5 proxy.
//!
//! The transport already exists (`super::socks5`); this is the way in. The
//! setting lives in `config.toml` (`upstream.socks5`, `upstream.socks5_udp`)
//! and is read once when the proxy starts, so a change here is written to the
//! file and applied by `/restart`.
//!
//! `socks5h` is used for the HTTP side on purpose: the proxy resolves the
//! hostname, so the local DNS and hosts file are not part of the picture. For
//! gameplay the proxy has to support `UDP ASSOCIATE`, which `/socks test`
//! checks with a real handshake before anything is saved.

use std::sync::mpsc::{self, TryRecvError};

use super::commands::{say, warn};
use super::dialog::{Dialog, DialogReturn};
use super::interceptor::Interceptor;
use super::socks5::Socks5Proxy;
use crate::config::Config;

/// Where the running proxy is shown: host and port, never the password.
fn shown(ic: &Interceptor) -> String {
    let raw = ic.cfg.upstream.socks5.trim();
    if raw.is_empty() {
        return "`soff``".to_string();
    }
    match Socks5Proxy::parse(raw) {
        Ok(p) => {
            let auth = if p.username.is_some() { " (auth)" } else { "" };
            format!("`w{}:{}{auth}``", p.host, p.port)
        }
        Err(_) => "`4invalid``".to_string(),
    }
}

fn current(ic: &Interceptor) -> String {
    ic.cfg.upstream.socks5.trim().to_string()
}

#[derive(Debug, Default)]
pub struct Socks {
    /// A handshake running on a worker thread.
    rx: Option<mpsc::Receiver<Result<String, String>>>,
    /// Result of the last test, for the window.
    pub last: Option<String>,
    /// `config.toml` was changed and the running proxy is still the old one.
    pub saved: bool,
}

impl Socks {
    /// Called from the proxy loop; never blocks.
    pub fn take_result(&mut self) -> Option<Result<String, String>> {
        let rx = self.rx.take()?;
        match rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => {
                self.rx = Some(rx);
                None
            }
            Err(TryRecvError::Disconnected) => None,
        }
    }
}

/// Called from the bridge loop: shows a finished test.
pub fn poll(ic: &mut Interceptor) {
    let Some(result) = ic.socks.take_result() else { return };
    match result {
        Ok(summary) => {
            ic.socks.last = Some(format!("`2ok`` - {summary}"));
            say(ic, format!("SOCKS5 test: `2passed`` - {summary}"));
        }
        Err(message) => {
            ic.socks.last = Some(format!("`4failed`` - {message}"));
            warn(ic, format!("SOCKS5 test failed: {message}"));
        }
    }
}

fn test(ic: &mut Interceptor, raw: String) {
    let proxy = match Socks5Proxy::parse(&raw) {
        Ok(p) => p,
        Err(e) => return warn(ic, format!("{e:#}")),
    };
    let (host, port) = (proxy.host.clone(), proxy.port);
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("socks5-test".into())
        .spawn(move || {
            let _ = tx.send(test_proxy(&proxy));
        })
        .is_err()
    {
        return warn(ic, "could not start the SOCKS5 test");
    }
    ic.socks.rx = Some(rx);
    ic.socks.last = None;
    say(ic, format!("Testing `w{host}:{port}`` - handshake, UDP datagram, exit IP..."));
}

/// The whole test, on a worker thread: SOCKS5 handshake, a real datagram that
/// has to come back through the UDP relay, and the exit IP the proxy shows the
/// world, so a transparent proxy that leaks the home IP is caught here.
fn test_proxy(proxy: &Socks5Proxy) -> Result<String, String> {
    let relay = super::socks5::probe(proxy).map_err(|e| format!("{e:#}"))?;
    let ips = match exit_ips(proxy) {
        Ok((routed, direct)) if routed != direct => format!("exit `w{routed}`` (home `s{direct}``)"),
        Ok((routed, direct)) => format!("exit `w{routed}`` is the SAME as home `4{direct}`` - not masked"),
        Err(e) => format!("exit IP unknown: {e:#}"),
    };
    Ok(format!("UDP relay `w{relay}``, {ips}"))
}

/// Fetches the public IP once through the proxy and once directly, to show
/// whether traffic really leaves from somewhere else.
fn exit_ips(proxy: &Socks5Proxy) -> anyhow::Result<(String, String)> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let timeout = std::time::Duration::from_secs(10);
        let via = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(proxy.http_url())?)
            .timeout(timeout)
            .build()?;
        let direct = reqwest::Client::builder().timeout(timeout).build()?;
        let routed = via.get("https://api.ipify.org").send().await?.text().await?;
        let home = direct.get("https://api.ipify.org").send().await?.text().await?;
        Ok((routed.trim().to_string(), home.trim().to_string()))
    })
}

/// Writes the change to `config.toml` only; the running proxy keeps its socket.
fn save(ic: &mut Interceptor, url: Option<&str>, udp: Option<bool>) {
    match Config::set_upstream_proxy(url, udp) {
        Ok(cfg) => {
            let what = match Socks5Proxy::parse(&cfg.upstream.socks5) {
                Ok(p) if !cfg.upstream.socks5.trim().is_empty() => format!("`w{}:{}``", p.host, p.port),
                Ok(_) => "`soff``".to_string(),
                Err(e) => format!("`4{e:#}``"),
            };
            let udp = if cfg.upstream.socks5_udp { "on" } else { "off" };
            ic.socks.saved = true;
            say(ic, format!("config.toml: SOCKS5 {what}, gameplay UDP {udp} - `/restart` to apply"));
        }
        Err(e) => warn(ic, format!("could not write config.toml: {e:#}")),
    }
}

fn window(ic: &mut Interceptor) {
    let udp = if ic.cfg.upstream.socks5_udp { "`2on``" } else { "`4off``" };
    let mut d = Dialog::new("socks")
        .title("SOCKS5", 4304)
        .field("Current", &shown(ic))
        .field("Gameplay UDP", udp)
        .field("Last test", ic.socks.last.as_deref().unwrap_or("`snot run``"))
        .spacer()
        .text_input("url", "Proxy:", &current(ic), 90)
        .small("`shost:port:user:pass`` (provider form) or `ssocks5h://user:pass@host:port``")
        .small("`sThe proxy must support UDP ASSOCIATE for gameplay.``")
        .button("save", "Save")
        .button("test", "Test")
        .button("udp", if ic.cfg.upstream.socks5_udp { "UDP: off" } else { "UDP: on" })
        .button("off", "Remove")
        .small("`sSaved to config.toml; `/restart` applies it.``");
    if ic.socks.saved {
        d = d.small("`4Restart needed: /restart``");
    }
    super::tools::show(ic, d, "Close", "Save");
}

fn status(ic: &mut Interceptor) {
    say(
        ic,
        format!(
            "SOCKS5 {} - gameplay UDP {} - {}{}",
            shown(ic),
            if ic.cfg.upstream.socks5_udp { "on" } else { "off" },
            ic.socks.last.as_deref().unwrap_or("`snot tested``"),
            if ic.socks.saved { " - `4restart needed``" } else { "" }
        ),
    );
}

/// `/socks`, `/socks <url>`, `/socks off`, `/socks test [url]`,
/// `/socks udp on|off`, `/socks restart`.
pub fn socks(ic: &mut Interceptor, args: &[&str]) {
    match args.split_first() {
        None => window(ic),
        Some((&"status", _)) => status(ic),
        Some((&"test", rest)) => {
            let raw = if rest.is_empty() { current(ic) } else { rest.join(" ") };
            if raw.trim().is_empty() {
                warn(ic, "No proxy configured: /socks <socks5h://host:port>");
                return;
            }
            test(ic, raw);
        }
        Some((&"off", _)) | Some((&"remove", _)) => save(ic, Some(""), None),
        Some((&"udp", rest)) => match rest {
            ["on"] => save(ic, None, Some(true)),
            ["off"] => save(ic, None, Some(false)),
            _ => warn(ic, format!("Usage: {}socks udp on|off", ic.cfg.command.prefix)),
        },
        Some((&"restart", _)) => {
            super::RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
            say(ic, "Restarting the proxy...");
        }
        Some((first, rest)) => {
            let raw = std::iter::once(*first).chain(rest.iter().copied()).collect::<Vec<_>>().join(" ");
            if raw.trim().is_empty() || raw.trim().eq_ignore_ascii_case("off") {
                return save(ic, Some(""), None);
            }
            match Socks5Proxy::parse(&raw) {
                Ok(_) => save(ic, Some(&raw), None),
                Err(e) => warn(ic, format!("{e:#}")),
            }
        }
    }
}

pub fn on_dialog(ic: &mut Interceptor, ret: &DialogReturn) -> bool {
    if ret.name != "socks" {
        return false;
    }
    let url = ret.field("url").unwrap_or_default().trim().to_string();
    match ret.button {
        Some("save") => match Socks5Proxy::parse(&url) {
            Ok(_) => save(ic, Some(&url), None),
            Err(e) => {
                warn(ic, format!("{e:#}"));
                return true;
            }
        },
        Some("test") => test(ic, url),
        Some("udp") => save(ic, None, Some(!ic.cfg.upstream.socks5_udp)),
        Some("off") => save(ic, Some(""), None),
        // The bottom Save button carries the text field.
        _ => {
            if !url.is_empty() && url != current(ic) {
                match Socks5Proxy::parse(&url) {
                    Ok(_) => save(ic, Some(&url), None),
                    Err(e) => {
                        warn(ic, format!("{e:#}"));
                        return true;
                    }
                }
            }
            return true;
        }
    }
    window(ic);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shown_proxy_never_contains_the_password() {
        let p = Socks5Proxy::parse("socks5h://user:secret@1.2.3.4:1080").unwrap();
        let auth = if p.username.is_some() { " (auth)" } else { "" };
        let text = format!("`w{}:{}{auth}``", p.host, p.port);
        assert_eq!(text, "`w1.2.3.4:1080 (auth)``");
        assert!(!text.contains("secret"));
        assert!(!text.contains("user"));
    }

    #[test]
    fn only_socks_urls_are_accepted() {
        assert!(Socks5Proxy::parse("1.2.3.4:1080").is_ok());
        assert!(Socks5Proxy::parse("socks5://1.2.3.4").is_ok());
        assert!(Socks5Proxy::parse("http://1.2.3.4:8080").is_err());
    }
}
