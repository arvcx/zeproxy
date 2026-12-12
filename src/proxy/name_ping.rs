//! Show our own ping next to our name in game, e.g. `` `wMe`` `6[200]`` ``.
//! Green below 120 ms, yellow up to 250 ms, red above that.
//!
//! The local nameplate is changed with `OnNameChanged`, the same call `/nick`
//! uses. The name without the suffix is kept here so `/nick` and the automatic
//! ping updates never overwrite each other.

use std::time::{Duration, Instant};

use crate::protocol::Variant;

use super::commands::{say, warn};
use super::effect::Effect;
use super::interceptor::Interceptor;

/// How often a changed ping may be sent again.
const REFRESH: Duration = Duration::from_millis(900);

#[derive(Debug, Default, Clone)]
pub struct NamePing {
    /// Name to show before the suffix: from the server or from `/nick`.
    base: Option<String>,
    /// `/visual title`: tag in front of the name, only on this client.
    title: Option<String>,
    /// Last full name sent to the client, so an unchanged ping sends nothing.
    shown: Option<String>,
    last_at: Option<Instant>,
}

/// Remember the name to show. The next tick adds the current ping.
pub fn base(ic: &mut Interceptor, name: String) {
    ic.name_ping.base = Some(name);
    ic.name_ping.shown = None;
    ic.name_ping.last_at = None;
}

/// Change the name now, with the current ping appended (used by `/nick`).
pub fn apply(ic: &mut Interceptor, name: String) {
    base(ic, name);
    refresh(ic);
}

/// The tag shown in front of our own name (`/visual title`), only on this
/// client. `None` removes it.
pub fn set_title(ic: &mut Interceptor, title: Option<String>) {
    ic.name_ping.title = title;
    refresh(ic);
}

/// Proxy <-> server is the ping shown in the window; game <-> proxy is the
/// fallback before that peer is ready.
fn ping_ms(ic: &Interceptor) -> Option<u32> {
    ic.link.server_rtt.or(ic.link.client_rtt).map(|d| d.as_millis() as u32)
}

/// Colour of the ping in the nameplate: green < 120 ms, yellow up to 250 ms,
/// red above that.
fn ping_colour(ms: u32) -> &'static str {
    if ms < 120 {
        "`2"
    } else if ms <= 250 {
        "`6"
    } else {
        "`4"
    }
}

fn composed(ic: &Interceptor) -> Option<String> {
    let base = ic.name_ping.base.clone()?;
    let base = match &ic.name_ping.title {
        Some(title) => format!("{title}{base}"),
        None => base,
    };
    Some(match (ic.features.name_ping, ping_ms(ic)) {
        (true, Some(ms)) => format!("{base} {}[{ms}]``", ping_colour(ms)),
        _ => base,
    })
}

fn refresh(ic: &mut Interceptor) {
    let Some(full) = composed(ic) else { return };
    let Some(net_id) = ic.session.net_id else { return };
    ic.name_ping.shown = Some(full.clone());
    ic.name_ping.last_at = Some(Instant::now());
    ic.emit(Effect::client_call(
        net_id,
        vec![Variant::String("OnNameChanged".into()), Variant::String(full)],
    ));
}

/// Called every bridge loop; only sends when the displayed ping changed.
pub fn tick(ic: &mut Interceptor, now: Instant) {
    let Some(full) = composed(ic) else { return };
    if ic.name_ping.shown.as_deref() == Some(full.as_str()) {
        return;
    }
    if ic.name_ping.last_at.is_some_and(|t| now < t + REFRESH) {
        return;
    }
    refresh(ic);
}

/// `/nameping [on|off]`.
pub fn command(ic: &mut Interceptor, args: &[&str]) {
    match args.first().map(|a| a.to_ascii_lowercase()) {
        None => {
            let state = if ic.features.name_ping { "`2on``" } else { "`4off``" };
            let ping = ping_ms(ic).map_or("-".into(), |ms| format!("{}[{ms}]``", ping_colour(ms)));
            say(ic, format!("name ping {state}, ping {ping} ({}nameping on|off)", ic.cfg.command.prefix));
        }
        Some(v) if v == "on" || v == "off" => {
            ic.features.name_ping = v == "on";
            refresh(ic);
            say(ic, format!("name ping `w{v}``"));
        }
        _ => warn(ic, format!("usage: {}nameping <on|off>", ic.cfg.command.prefix)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::sync::Arc;

    fn ic() -> Interceptor {
        let mut ic = Interceptor::new(Arc::new(Config::default()));
        ic.session.net_id = Some(1);
        ic
    }

    fn names(ic: &mut Interceptor) -> Vec<String> {
        ic.take_effects()
            .into_iter()
            .filter_map(|e| match e {
                Effect::ToClient(b) => {
                    let msg = crate::protocol::Message::decode(&b)?;
                    let crate::protocol::Message::Game(pkt) = msg else { return None };
                    let vl = crate::protocol::VariantList::parse(&pkt.extra)?;
                    if vl.function()? != "OnNameChanged" {
                        return None;
                    }
                    vl.get(1)?.as_str().map(str::to_string)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn ping_is_appended_to_the_name() {
        let mut ic = ic();
        base(&mut ic, "`wMe``".into());
        ic.link.server_rtt = Some(Duration::from_millis(200));
        tick(&mut ic, Instant::now());
        assert_eq!(names(&mut ic), vec!["`wMe`` `6[200]``"]);
    }

    #[test]
    fn nick_keeps_the_ping_suffix() {
        let mut ic = ic();
        base(&mut ic, "`wMe``".into());
        ic.link.server_rtt = Some(Duration::from_millis(200));
        apply(&mut ic, "Fake".into());
        assert_eq!(names(&mut ic), vec!["Fake `6[200]``"]);
        // The stored base is still the nickname, so later pings use it too.
        ic.take_effects();
        tick(&mut ic, Instant::now() + REFRESH);
        assert!(names(&mut ic).is_empty());
        ic.link.server_rtt = Some(Duration::from_millis(210));
        tick(&mut ic, Instant::now() + REFRESH * 2);
        assert_eq!(names(&mut ic), vec!["Fake `6[210]``"]);
    }

    #[test]
    fn off_removes_the_suffix_and_on_restores_it() {
        let mut ic = ic();
        base(&mut ic, "`wMe``".into());
        ic.link.server_rtt = Some(Duration::from_millis(200));
        command(&mut ic, &["off"]);
        let sent = names(&mut ic);
        assert!(sent.iter().any(|n| n == "`wMe``"), "{sent:?}");
        ic.take_effects();
        command(&mut ic, &["on"]);
        assert!(names(&mut ic).iter().any(|n| n == "`wMe`` `6[200]``"));
    }

    #[test]
    fn the_visual_title_sits_in_front_of_the_name() {
        let mut ic = ic();
        base(&mut ic, "`wMe``".into());
        ic.link.server_rtt = Some(Duration::from_millis(90));
        set_title(&mut ic, Some("`6[`yLEGENDARY`6]`` ".into()));
        assert_eq!(names(&mut ic), vec!["`6[`yLEGENDARY`6]`` `wMe`` `2[90]``"]);
        // `/nick` keeps the title, and a new ping keeps both.
        apply(&mut ic, "Fake".into());
        ic.link.server_rtt = Some(Duration::from_millis(300));
        tick(&mut ic, Instant::now() + REFRESH);
        assert_eq!(names(&mut ic).last().map(String::as_str), Some("`6[`yLEGENDARY`6]`` Fake `4[300]``"));
        set_title(&mut ic, None);
        assert_eq!(names(&mut ic).last().map(String::as_str), Some("Fake `4[300]``"));
    }

    #[test]
    fn ping_colour_follows_the_thresholds() {
        assert_eq!(ping_colour(0), "`2");
        assert_eq!(ping_colour(119), "`2");
        assert_eq!(ping_colour(120), "`6");
        assert_eq!(ping_colour(250), "`6");
        assert_eq!(ping_colour(251), "`4");
    }

    #[test]
    fn an_unchanged_ping_is_not_resent() {
        let mut ic = ic();
        base(&mut ic, "Me".into());
        ic.link.server_rtt = Some(Duration::from_millis(200));
        tick(&mut ic, Instant::now());
        tick(&mut ic, Instant::now() + REFRESH);
        assert_eq!(names(&mut ic).len(), 1);
    }
}
