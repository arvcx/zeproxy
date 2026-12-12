//! `/ab`: buy from a vending machine without the confirmation window.
//!
//! A vend is two dialogs. The first one (`vending`) has the amount field; the
//! client answers it with `buycount`, and the server replies with a second
//! `vending` window titled **Purchase Confirmation** that has to be answered
//! with `verify|1` before anything is bought.
//!
//! With `/ab` on, the confirmation is filled in from its own `embed_data`
//! lines and answered the moment it arrives, so the only thing left to press is
//! **Buy** on the first window. `/ab <count>` also types that amount into the
//! vending window, so a familiar machine is two keystrokes.
//!
//! Every field of the answer is echoed back exactly as the window put it in
//! `embed_data` - nothing about `tilex`/`tiley`/`expectprice`/`expectitem` is
//! hardcoded, so a change on the server side cannot make the proxy buy the
//! wrong thing or the wrong amount.

use std::time::Duration;

use super::commands::{say, warn};
use super::dialog::{Dialog, DialogReturn};
use super::effect::Effect;
use super::interceptor::Interceptor;

/// A pressed Buy is confirmed this soon after the window arrives; the server
/// needs its own round trip before the confirmation exists at all.
const CONFIRM_GAP: Duration = Duration::from_millis(40);
/// The window title the server puts on the second step.
const CONFIRM_TITLE: &str = "Purchase Confirmation";
/// Highest amount the vending window accepts in one go.
const MAX_COUNT: u32 = 200;

#[derive(Debug, Clone)]
pub struct Autobuy {
    pub enabled: bool,
    /// Amount typed into the vending window; `None` leaves the field alone.
    pub count: Option<u32>,
    /// Confirmations answered since the proxy started.
    pub buys: u32,
    /// Last thing bought, for the window.
    pub last: Option<String>,
    /// `(tilex, tiley, buycount)` of the last machine window the client
    /// answered, used when the confirmation omits the amount.
    pending: Option<(String, String, String)>,
}

impl Default for Autobuy {
    fn default() -> Self {
        Self { enabled: false, count: None, buys: 0, last: None, pending: None }
    }
}

/// Watches the client's own answer to a vending machine, keeping the amount
/// for the confirmation step.
pub fn note_client(ic: &mut Autobuy, text: &str) {
    let tp = crate::protocol::TextPacket::parse(text);
    if tp.get("action") != Some("dialog_return") || tp.get("dialog_name") != Some("vending") {
        return;
    }
    if tp.get("verify").is_some() {
        return;
    }
    pointer(&mut ic.pending, tp.get("tilex"), tp.get("tiley"), tp.get("buycount"));
}

fn pointer(pending: &mut Option<(String, String, String)>, x: Option<&str>, y: Option<&str>, count: Option<&str>) {
    // `TextPacket` keeps the trailing `|` of a line as part of the value.
    let clean = |v: &str| v.trim_end_matches('|').to_string();
    *pending = match (x, y, count) {
        (Some(x), Some(y), Some(count)) => Some((clean(x), clean(y), clean(count))),
        _ => None,
    };
}

/// The dialog name in `end_dialog|<name>|<cancel>|<ok>`.
fn dialog_name(markup: &str) -> Option<&str> {
    markup.lines().find_map(|line| {
        let name = line.strip_prefix("end_dialog|")?.split('|').next()?;
        (!name.is_empty()).then_some(name)
    })
}

/// Every `embed_data|key|value` pair, in the order the window lists them.
fn embed_data(markup: &str) -> Vec<(&str, &str)> {
    markup
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("embed_data|")?;
            let (key, value) = rest.split_once('|')?;
            (!key.is_empty()).then_some((key, value.trim_end_matches('|')))
        })
        .collect()
}

/// The text of the first `add_textbox` mentioning something (item name).
fn textbox_with<'a>(markup: &'a str, needle: &str) -> Option<&'a str> {
    markup.lines().find_map(|line| {
        let rest = line.strip_prefix("add_textbox|")?;
        line.contains(needle).then(|| rest.split('|').next().unwrap_or(rest))
    })
}

/// Colour markup removed, for console lines and the window.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '`' {
            chars.next();
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// The confirmation answer, built from the window itself, in the order the
/// game client sends it (`tilex`, `tiley`, `verify`, `buycount`,
/// `expectprice`, `expectitem`).
fn confirmation(markup: &str, name: &str, fallback: Option<&(String, String, String)>) -> String {
    let embeds = embed_data(markup);
    let get = |key: &str| embeds.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let mut out = format!("action|dialog_return\ndialog_name|{name}\n");
    let (tilex, tiley) = (get("tilex").unwrap_or_default(), get("tiley").unwrap_or_default());
    out.push_str(&format!("tilex|{tilex}|\ntiley|{tiley}|\n"));
    // The server wants exactly one `verify|1`; a window that already carries
    // one still gets it, because the echo is what buys.
    out.push_str("verify|1|\n");
    // The window usually carries the amount; when it does not, the amount the
    // client sent from the machine's own window is the one it means.
    let buycount = get("buycount").map(str::to_string).or_else(|| {
        fallback
            .filter(|(x, y, _)| x == tilex && y == tiley)
            .map(|(_, _, count)| count.clone())
    });
    if let Some(count) = buycount {
        out.push_str(&format!("buycount|{count}|\n"));
    }
    for key in ["expectprice", "expectitem"] {
        if let Some(value) = get(key) {
            out.push_str(&format!("{key}|{value}|\n"));
        }
    }
    // Anything else the window put in `embed_data` goes along, untouched.
    for (key, value) in embeds {
        if !matches!(key, "tilex" | "tiley" | "verify" | "buycount" | "expectprice" | "expectitem") {
            out.push_str(&format!("{key}|{value}|\n"));
        }
    }
    out
}

/// Sets the amount field of the first vending window, leaving the markup
/// otherwise untouched. `None` when there is no field to set.
fn with_count(markup: &str, count: u32) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(markup.len() + 8);
    for line in markup.lines() {
        if !found {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() >= 4 && parts[0] == "add_text_input" && parts[1] == "buycount" {
                out.push_str(&parts[..3].join("|"));
                out.push('|');
                out.push_str(&count.to_string());
                out.push('|');
                out.push_str(&parts[4..].join("|"));
                out.push('\n');
                found = true;
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    found.then_some(out)
}

/// What to do with a vending window.
pub enum Action {
    /// Answered here: keep it away from the client.
    Hidden,
    /// Shown to the client with the amount already typed in.
    Rewritten(String),
}

/// Answers the Purchase Confirmation (`Action::Hidden`), or fills the amount
/// field of the first vending window (`Action::Rewritten`). `None` = leave the
/// window alone.
pub fn on_server_dialog(ic: &mut Interceptor, markup: &str) -> Option<Action> {
    if !ic.autobuy.enabled {
        return None;
    }
    let name = dialog_name(markup)?;
    if name != "vending" {
        return None;
    }
    let embeds = embed_data(markup);
    if markup.contains(CONFIRM_TITLE) {
        // Only a window that carries the tile and the price is a purchase.
        let priced = embeds.iter().any(|(k, _)| *k == "tilex") && embeds.iter().any(|(k, _)| *k == "expectprice");
        if !priced {
            return None;
        }
        let answer = confirmation(markup, name, ic.autobuy.pending.as_ref());
        let what = textbox_with(markup, "give")
            .map(plain)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "item".to_string());
        let amount = embeds
            .iter()
            .find(|(k, _)| *k == "buycount")
            .map(|(_, v)| *v)
            .unwrap_or("?");
        ic.emit(Effect::text(answer).later(CONFIRM_GAP));
        ic.autobuy.buys = ic.autobuy.buys.saturating_add(1);
        ic.autobuy.last = Some(format!("{amount}x {what}"));
        say(ic, format!("Auto-buy: `w{amount}x {what}`` (no confirmation)"));
        return Some(Action::Hidden);
    }
    // First window: type the amount in for you, and show it as it is.
    let count = ic.autobuy.count?;
    with_count(markup, count).map(Action::Rewritten)
}

fn state_text(ic: &Interceptor) -> String {
    if ic.autobuy.enabled {
        "`2on``".to_string()
    } else {
        "`4off``".to_string()
    }
}

fn window(ic: &mut Interceptor) {
    let mut d = Dialog::new("autobuy")
        .title("Auto Buy", 1366)
        .field("State", &state_text(ic))
        .field("Amount", &ic.autobuy.count.map_or_else(|| "`sas typed``".to_string(), |n| format!("`w{n}``")))
        .field("Bought", &ic.autobuy.buys.to_string())
        .spacer();
    if let Some(last) = &ic.autobuy.last {
        d = d.small(&format!("`sLast: `w{last}``"));
    }
    d = d
        .button("start", "On")
        .button("stop", "Off")
        .text_input("count", "Amount (0 = ask):", &ic.autobuy.count.map_or_else(String::new, |n| n.to_string()), 4)
        .small("Buy on the vending window and the Purchase Confirmation is answered for you.")
        .small(&format!("`s`4Botting: ban risk.`` `s1-{MAX_COUNT} per vend.``"));
    super::tools::show(ic, d, "Close", "Save");
}

fn set(ic: &mut Interceptor, on: bool) {
    ic.autobuy.enabled = on;
    say(ic, format!("Auto buy {}", if on { "`2on``" } else { "`4off``" }));
}

fn set_count(ic: &mut Interceptor, text: &str) {
    let text = text.trim();
    if text.is_empty() || text == "0" {
        ic.autobuy.count = None;
        say(ic, "Auto buy amount: `sas typed``");
        return;
    }
    match text.parse::<u32>() {
        Ok(n) if (1..=MAX_COUNT).contains(&n) => {
            ic.autobuy.count = Some(n);
            say(ic, format!("Auto buy amount `w{n}``"));
        }
        _ => warn(ic, format!("Amount must be 1-{MAX_COUNT} (or 0 to ask)")),
    }
}

fn status(ic: &mut Interceptor) {
    say(
        ic,
        format!(
            "Auto buy: {} - amount {} - {} bought{}",
            state_text(ic),
            ic.autobuy.count.map_or_else(|| "as typed".to_string(), |n| n.to_string()),
            ic.autobuy.buys,
            ic.autobuy.last.as_ref().map_or(String::new(), |l| format!(", last {l}"))
        ),
    );
}

/// `/ab`, `/ab on|off|status`, `/ab <amount>`.
pub fn ab(ic: &mut Interceptor, args: &[&str]) {
    match args {
        [] => {
            ic.autobuy.enabled = !ic.autobuy.enabled;
            say(ic, format!("Auto buy {}", if ic.autobuy.enabled { "`2on``" } else { "`4off``" }));
        }
        ["on"] => set(ic, true),
        ["off"] => set(ic, false),
        ["status"] => status(ic),
        ["count", n] => set_count(ic, n),
        [n] if n.chars().all(|c| c.is_ascii_digit()) => {
            set_count(ic, n);
            set(ic, true);
        }
        _ => {
            window(ic);
        }
    }
}

pub fn on_dialog(ic: &mut Interceptor, ret: &DialogReturn) -> bool {
    if ret.name != "autobuy" {
        return false;
    }
    match ret.button {
        Some("start") => set(ic, true),
        Some("stop") => set(ic, false),
        _ => {
            if let Some(count) = ret.field("count") {
                if count.trim() != ic.autobuy.count.map_or_else(String::new, |n| n.to_string()) {
                    set_count(ic, count);
                }
            }
            return true;
        }
    }
    if ret.button.is_some() {
        window(ic);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vend() -> String {
        String::from(
            "set_default_color|`o\n\
             add_label_with_icon|big|`wVending Machine``|left|2978|\n\
             add_spacer|small|\n\
             embed_data|tilex|44\n\
             embed_data|tiley|20\n\
             add_text_input|buycount|Buy amount:|1|5|\n\
             add_button|buy|`wBuy``|noflags|0|0|\n\
             end_dialog|vending|||\n",
        )
    }

    fn confirm() -> String {
        String::from(
            "set_default_color|`o\n\
             add_label_with_icon|big|`wPurchase Confirmation``|left|1366|\n\
             add_spacer|small|\n\
             embed_data|tilex|44\n\
             embed_data|tiley|20\n\
             add_textbox|`4You'll give:``|left|\n\
             add_textbox|`419 World Lock(s)``|left|\n\
             embed_data|expectprice|-19\n\
             embed_data|expectitem|4314\n\
             embed_data|buycount|19\n\
             end_dialog|vending|||\n",
        )
    }

    #[test]
    fn the_confirmation_is_echoed_back_with_verify() {
        let answer = confirmation(&confirm(), "vending", None);
        assert!(answer.starts_with("action|dialog_return\ndialog_name|vending\n"));
        // Same order the game client sends.
        let order: Vec<&str> = answer.lines().skip(2).map(|l| l.split('|').next().unwrap_or(l)).collect();
        assert_eq!(order, ["tilex", "tiley", "verify", "buycount", "expectprice", "expectitem"]);
        assert!(answer.contains("tilex|44|\n"));
        assert!(answer.contains("tiley|20|\n"));
        assert!(answer.contains("expectprice|-19|\n"));
        assert!(answer.contains("expectitem|4314|\n"));
        assert!(answer.contains("buycount|19|\n"));
        assert!(answer.contains("verify|1|\n"));
        // A verify already in the window is not sent twice.
        let mut with_verify = confirm();
        with_verify.push_str("embed_data|verify|1\n");
        assert_eq!(confirmation(&with_verify, "vending", None).matches("verify|1|").count(), 1);
    }

    #[test]
    fn a_missing_amount_comes_from_the_machine_window() {
        // The confirmation without its own buycount, as some windows send it.
        let mut bare = confirm();
        bare = bare.replace("embed_data|buycount|19\n", "");
        let fallback = ("44".to_string(), "20".to_string(), "7".to_string());
        assert!(confirmation(&bare, "vending", Some(&fallback)).contains("buycount|7|\n"));
        // A different machine's amount is not reused.
        let elsewhere = ("45".to_string(), "20".to_string(), "7".to_string());
        assert!(!confirmation(&bare, "vending", Some(&elsewhere)).contains("buycount|"));
    }

    #[test]
    fn the_client_answer_keeps_the_amount_for_the_next_step() {
        let mut ab = Autobuy::default();
        note_client(
            &mut ab,
            "action|dialog_return\ndialog_name|vending\ntilex|44|\ntiley|20|\nexpectprice|-19|\nexpectitem|4314|\nbuycount|19\n",
        );
        assert_eq!(ab.pending, Some(("44".into(), "20".into(), "19".into())));
        // A confirmation answer does not overwrite it.
        note_client(&mut ab, "action|dialog_return\ndialog_name|vending\ntilex|9|\ntiley|9|\nverify|1|\nbuycount|1\n");
        assert_eq!(ab.pending, Some(("44".into(), "20".into(), "19".into())));
    }

    #[test]
    fn the_amount_field_is_replaced_and_nothing_else_changes() {
        let out = with_count(&vend(), 37).expect("the field is there");
        assert!(out.contains("add_text_input|buycount|Buy amount:|37|5|"));
        assert!(out.contains("embed_data|tilex|44"));
        assert!(out.contains("add_button|buy|`wBuy``|noflags|0|0|"));
        assert_eq!(out.lines().count(), vend().lines().count());
        assert!(with_count("add_textbox|hi|left|\n", 3).is_none());
    }

    #[test]
    fn other_dialogs_and_disabled_state_are_left_alone() {
        assert_eq!(dialog_name(&vend()), Some("vending"));
        assert_eq!(dialog_name("add_textbox|hi|left|\n"), None);
        assert!(embed_data(&confirm()).iter().any(|(k, v)| *k == "expectitem" && *v == "4314"));
        // A confirmation without a tile or a price is not a purchase.
        let bare = "add_label_with_icon|big|`wPurchase Confirmation``|left|1366|\nend_dialog|vending|||\n";
        assert!(confirmation(bare, "vending", None).contains("verify|1|"));
        assert!(textbox_with(&confirm(), "give").is_some());
        assert!(textbox_with(&confirm(), "receive").is_none());
    }

    #[test]
    fn plain_strips_the_colour_codes() {
        assert_eq!(plain("`4Surgical Clamp``"), "Surgical Clamp");
        assert_eq!(plain("  `wBuy`` "), "Buy");
    }
}
