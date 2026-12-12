//! `/crime`: breaks Crime In Progress blocks and plays the crimefight.
//!
//! A Crime In Progress block (item 2302) is a tile you punch to start a
//! crimefight. With `/crime on` the proxy looks for the nearest one within
//! [`REACH`] tiles, walks next to it and punches it (`TileChangeRequest`,
//! value 18, as the client sends a fist). Every block is tried once per world
//! visit; a punch that brings no window is simply forgotten.
//!
//! The fight itself is a server dialog: the villain's card is on top, your hand
//! is one button per card (`add_button_with_icon|<id>|<name>|...|<item>|`), and
//! the answer is the game's own `dialog_return`. The elements counter each
//! other in a circle - Fire beats Muscle, Muscle beats Lightning, Lightning
//! beats Ice, Ice beats Fire - so the counter card is played when the villain's
//! card can be read, otherwise the first card that was not played on the
//! previous turn (the game does not allow the same card twice in a row).
//!
//! The exact markup is not known yet, so nothing is hardcoded beyond the cards
//! and the villain names: the dialog name comes from its own
//! `end_dialog|<name>|`, and every window seen while the feature is on is
//! written to `crime_log.txt` so the parse can be tightened against a real
//! fight (`/capture on` also records the raw packets).

use std::io::Write;
use std::time::{Duration, Instant};

use crate::protocol::{GamePacketType, GameUpdatePacket, Message};

use super::commands::{say, warn};
use super::dialog::{Dialog, DialogReturn};
use super::effect::Effect;
use super::interceptor::Interceptor;
use super::session::strip_colors;
use super::teleport::{find_path, tile_of, walk};

const LOG_FILE: &str = "crime_log.txt";
/// The log is not kept growing forever.
const LOG_MAX: u64 = 2 * 1024 * 1024;
/// Crime In Progress, the block a crimefight starts on.
const CRIME_BLOCK: u16 = 2302;
/// Crime Wave, the item on the dialog title.
const CRIME_WAVE: u32 = 2382;
/// The fist, which is what punching a block sends.
const FIST: u32 = 18;
/// How far (in tiles) a block may be from the player.
const REACH: i32 = 14;
/// No new block is tried this soon after a scan that found nothing.
const SCAN_GAP: Duration = Duration::from_millis(1200);
/// A punch that brings no window this long after it went out is forgotten.
const PUNCH_TIMEOUT: Duration = Duration::from_secs(6);
/// No new block is punched this long after a card was answered, so a fight is
/// never left half played.
const FIGHT_HOLD: Duration = Duration::from_secs(8);
/// A card window this long after the previous one belongs to a new fight.
const NEW_FIGHT_AFTER: Duration = Duration::from_secs(45);
/// Pause between the walk and the punch, so the server sees us arrive first.
const PUNCH_GAP: Duration = Duration::from_millis(220);
pub const DEFAULT_DELAY_MS: u64 = 900;
/// The player's own call: very short waits look even less human.
pub const MIN_DELAY_MS: u64 = 1;
pub const MAX_DELAY_MS: u64 = 10_000;

/// One of the four elements; the circle is Fire > Muscle > Lightning > Ice > Fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Element {
    Fire,
    Ice,
    Lightning,
    Muscle,
    /// A card with no element (Death Ray, Regeneration, the event cards).
    Neutral,
}

impl Element {
    /// The element this one beats.
    pub fn beats(self) -> Option<Self> {
        match self {
            Self::Fire => Some(Self::Muscle),
            Self::Ice => Some(Self::Fire),
            Self::Lightning => Some(Self::Ice),
            Self::Muscle => Some(Self::Lightning),
            Self::Neutral => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Fire => "fire",
            Self::Ice => "ice",
            Self::Lightning => "lightning",
            Self::Muscle => "muscle",
            Self::Neutral => "neutral",
        }
    }
}

/// Superpower cards: `(item id, name, element)`.
pub const CARDS: &[(u32, &str, Element)] = &[
    (2292, "Heat Vision", Element::Fire),
    (2294, "Incinerate", Element::Fire),
    (2296, "Flame On!", Element::Fire),
    (2298, "Liquify", Element::Fire),
    (2300, "Overheat", Element::Fire),
    (2304, "Death Ray", Element::Neutral),
    (2308, "Ice Shards", Element::Ice),
    (2310, "Frost Breath", Element::Ice),
    (2312, "Ice Barrier", Element::Ice),
    (2314, "Puddle", Element::Ice),
    (2316, "Frozen Mirror", Element::Ice),
    (2318, "Ban Hammer", Element::Muscle),
    (2320, "Super Strength", Element::Muscle),
    (2322, "Super Speed", Element::Muscle),
    (2324, "Enrage", Element::Muscle),
    (2326, "Crush", Element::Muscle),
    (2328, "Regeneration", Element::Neutral),
    (2330, "g-Virus", Element::Neutral),
    (2332, "Shocking Fist", Element::Lightning),
    (2334, "Thunderstorm", Element::Lightning),
    (2336, "Overcharge", Element::Lightning),
    (2338, "Megawatt Pulse", Element::Lightning),
    (2340, "Resuscitate", Element::Neutral),
    (2342, "Duct Tape", Element::Neutral),
    (2446, "Lucky Shot", Element::Neutral),
    (2518, "Egg Shield", Element::Neutral),
    (2628, "Atomic Backbreaker", Element::Neutral),
    (2726, "Pineapple Spear", Element::Neutral),
    (4696, "Alien Egg", Element::Neutral),
];

/// Villains and the element they play (from the wiki's crimefight page).
pub const VILLAINS: &[(&str, Element)] = &[
    ("firebug", Element::Fire),
    ("jimmy snow", Element::Ice),
    ("big bertha", Element::Muscle),
    ("shockinator", Element::Lightning),
];

/// The card a button (or a label) shows, by item id first and name second.
pub fn card_element(icon: u32, name: &str) -> Option<Element> {
    if let Some((_, _, element)) = CARDS.iter().find(|(id, _, _)| *id == icon) {
        return Some(*element);
    }
    let name = strip_colors(name).trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    CARDS.iter().find(|(_, card, _)| card.to_lowercase() == name).map(|(_, _, element)| *element)
}

/// The villain an element belongs to, from its name in the window.
fn villain_element(text: &str) -> Option<Element> {
    let text = strip_colors(text).to_lowercase();
    VILLAINS.iter().find(|(name, _)| text.contains(name)).map(|(_, element)| *element)
}

/// One card in our hand.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// Value for `buttonClicked`.
    pub id: String,
    pub name: String,
    pub icon: u32,
    pub element: Element,
}

/// A card window, read as far as the markup allows.
#[derive(Debug, Clone, PartialEq)]
pub struct Fight {
    /// Dialog name for `dialog_name|`.
    pub dialog: String,
    pub cards: Vec<Card>,
    /// The villain's last card or the villain itself, when it could be read.
    pub villain: Option<Element>,
    pub villain_name: Option<String>,
}

/// The name in `end_dialog|<name>|<cancel>|<ok>`.
fn dialog_name(markup: &str) -> Option<String> {
    markup.lines().find_map(|line| {
        let name = line.strip_prefix("end_dialog|")?.split('|').next()?;
        (!name.is_empty()).then(|| name.to_string())
    })
}

/// A text line's content (label or textbox), for the villain.
fn line_text(line: &str) -> Option<String> {
    let mut parts = line.split('|');
    let kind = parts.next()?;
    if !matches!(kind, "add_label_with_icon" | "add_textbox" | "add_smalltext" | "add_custom_textbox") {
        return None;
    }
    parts.next().map(str::to_string)
}

/// Reads a crimefight window; `None` for any other dialog.
pub fn parse(markup: &str) -> Option<Fight> {
    let dialog = dialog_name(markup)?;
    let mut cards = Vec::new();
    for line in markup.lines() {
        let p: Vec<&str> = line.split('|').collect();
        let (Some(kind), Some(id)) = (p.first(), p.get(1)) else { continue };
        let (label, icon) = match *kind {
            "add_button_with_icon" => {
                let Some(label) = p.get(2) else { continue };
                let icon = p.get(4).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                (*label, icon)
            }
            "add_label_with_icon_button" => {
                let Some(label) = p.get(2) else { continue };
                let icon = p.get(4).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                (*label, icon)
            }
            "add_button" => {
                let Some(label) = p.get(2) else { continue };
                (*label, 0)
            }
            _ => continue,
        };
        let Some(element) = card_element(icon, label) else { continue };
        cards.push(Card { id: id.to_string(), name: strip_colors(label).trim().to_string(), icon, element });
    }
    if cards.len() < 2 {
        return None;
    }
    let lower = dialog.to_lowercase();
    // Two card buttons are already a hand; anything less certain needs the name.
    if cards.len() < 3 && !lower.contains("crime") {
        return None;
    }
    let mut villain = None;
    let mut villain_name = None;
    for line in markup.lines() {
        let Some(text) = line_text(line) else { continue };
        if let Some(element) = villain_element(&text) {
            villain = Some(element);
            villain_name = Some(strip_colors(&text).trim().to_string());
            break;
        }
        // The villain's card may be a label instead of the villain's name.
        if villain.is_none() {
            if let Some(name) = CARDS.iter().map(|(_, n, _)| *n).find(|n| text.to_lowercase().contains(&n.to_lowercase())) {
                villain = card_element(0, name);
                villain_name = Some(name.to_string());
            }
        }
    }
    Some(Fight { dialog, cards, villain, villain_name })
}

/// The card to play: a counter when the villain can be read, never the card
/// played on the previous turn while another one is left.
pub fn choose<'a>(fight: &'a Fight, last: Option<&str>) -> Option<&'a Card> {
    let usable = |c: &&Card| last != Some(c.id.as_str());
    if let Some(villain) = fight.villain {
        if let Some(card) = fight.cards.iter().find(|c| c.element.beats() == Some(villain)).filter(usable) {
            return Some(card);
        }
    }
    fight
        .cards
        .iter()
        .find(|c| c.element != Element::Neutral)
        .filter(usable)
        .or_else(|| fight.cards.iter().find(usable))
        .or_else(|| fight.cards.first())
}

#[derive(Debug, Clone)]
pub struct Crime {
    pub enabled: bool,
    /// Automatic answer delay.
    pub delay_ms: u64,
    /// The block being walked to and punched.
    target: Option<(i32, i32)>,
    /// When the punch goes out; a window (or the timeout) clears it.
    acted_at: Option<Instant>,
    /// Blocks already punched in this world, so a failed punch is not repeated.
    tried: Vec<(i32, i32)>,
    /// Next look for a block.
    next_scan: Option<Instant>,
    /// Last card answered, so it is not played twice in a row.
    last_card: Option<String>,
    /// When the last card window was answered (new fight after a gap).
    last_fight: Option<Instant>,
    /// Cards answered in this fight.
    pub rounds: u32,
    /// Fights started by this feature.
    pub fights: u32,
}

impl Default for Crime {
    fn default() -> Self {
        Self {
            enabled: false,
            delay_ms: DEFAULT_DELAY_MS,
            target: None,
            acted_at: None,
            tried: Vec::new(),
            next_scan: None,
            last_card: None,
            last_fight: None,
            rounds: 0,
            fights: 0,
        }
    }
}

/// Nearest Crime In Progress tile within [`REACH`] that was not punched yet.
fn nearest_block(ic: &Interceptor, me: (i32, i32), tried: &[(i32, i32)]) -> Option<(i32, i32)> {
    let map = ic.world.as_ref()?;
    map.tiles
        .iter()
        .enumerate()
        .filter(|(_, t)| t.fg == CRIME_BLOCK || t.bg == CRIME_BLOCK)
        .map(|(i, _)| map.xy(i))
        .filter(|p| !tried.contains(p))
        .map(|p| ((p.0 - me.0).abs().max((p.1 - me.1).abs()), p))
        .filter(|(d, _)| *d <= REACH)
        .min()
        .map(|(_, p)| p)
}

/// The tile itself if we can stand there, else a reachable neighbour.
fn stand_path(ic: &Interceptor, start: (i32, i32), target: (i32, i32)) -> Option<Vec<(i32, i32)>> {
    let map = ic.world.as_ref()?;
    let user = ic.session.user_id.unwrap_or(0) as u32;
    [(0, 0), (0, -1), (-1, 0), (1, 0), (0, 1)]
        .into_iter()
        .filter_map(|(dx, dy)| find_path(map, &ic.items, user, start, (target.0 + dx, target.1 + dy)))
        .min_by_key(Vec::len)
}

/// A punch at `at` (`TileChangeRequest`, value 18).
fn punch_packet(ic: &Interceptor, at: (i32, i32)) -> GameUpdatePacket {
    let (px, py) = ic.session.pos.unwrap_or_default();
    GameUpdatePacket {
        packet_type: GamePacketType::TileChangeRequest,
        value: FIST,
        vec_x: px,
        vec_y: py,
        int_x: at.0,
        int_y: at.1,
        ..Default::default()
    }
}

fn jittered(base: Duration) -> Duration {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    base.mul_f64(0.85 + (nanos % 3001) as f64 / 10_000.0)
}

/// Called every bridge loop: find a block, walk to it, punch it.
pub fn tick(ic: &mut Interceptor, now: Instant) {
    if !ic.crime.enabled {
        return;
    }
    // A card was just answered: the fight comes first.
    if ic.crime.last_fight.is_some_and(|t| now < t + FIGHT_HOLD) {
        return;
    }
    // A punch is out: wait for the window.
    if let Some(at) = ic.crime.acted_at {
        if now < at + PUNCH_TIMEOUT {
            return;
        }
        if let Some(t) = ic.crime.target.take() {
            if !ic.crime.tried.contains(&t) {
                ic.crime.tried.push(t);
            }
        }
        ic.crime.acted_at = None;
    }
    if ic.crime.next_scan.is_some_and(|t| now < t) {
        return;
    }
    let (Some(_), Some(pos), Some(net_id)) = (ic.world.as_ref(), ic.session.pos, ic.session.net_id) else {
        return;
    };
    let start = tile_of(pos);
    let Some(block) = nearest_block(ic, start, &ic.crime.tried) else {
        ic.crime.next_scan = Some(now + SCAN_GAP);
        return;
    };
    let Some(path) = stand_path(ic, start, block) else {
        // Unreachable from here: do not retry the same world for a moment.
        ic.crime.next_scan = Some(now + SCAN_GAP);
        return;
    };
    ic.crime.target = Some(block);
    if path.is_empty() {
        let pkt = punch_packet(ic, block);
        ic.emit(Effect::ToServer(Message::Game(pkt).encode()));
        ic.crime.acted_at = Some(now);
        say(ic, format!("Crime In Progress at `w({}, {})``", block.0, block.1));
        return;
    }
    let total = walk(ic, start, &path, net_id);
    let pkt = punch_packet(ic, block);
    let at = now + total + PUNCH_GAP;
    ic.emit(Effect::ToServer(Message::Game(pkt).encode()).later(total + PUNCH_GAP));
    ic.crime.acted_at = Some(at);
}

/// Server card window: answered and hidden while `/crime` is on.
pub fn on_server_dialog(ic: &mut Interceptor, markup: &str) -> bool {
    if !ic.crime.enabled {
        return false;
    }
    let Some(fight) = parse(markup) else { return false };
    let now = Instant::now();
    let new_fight = ic.crime.last_fight.is_none_or(|t| now.duration_since(t) > NEW_FIGHT_AFTER);
    if new_fight {
        ic.crime.last_card = None;
        ic.crime.rounds = 0;
        ic.crime.fights = ic.crime.fights.saturating_add(1);
        log(&format!("--- new fight: {}\n{markup}\n", fight.dialog));
    } else {
        log(&format!("--- window {}\n{markup}\n", fight.dialog));
    }
    let last = ic.crime.last_card.clone();
    let Some(card) = choose(&fight, last.as_deref()).cloned() else { return false };
    let delay = jittered(Duration::from_millis(ic.crime.delay_ms));
    ic.emit(Effect::text(format!(
        "action|dialog_return\ndialog_name|{}\nbuttonClicked|{}\n",
        fight.dialog, card.id
    ))
    .later(delay));
    log(&format!(
        "--- play {} ({}) villain: {}|{}\n",
        card.name,
        card.element.label(),
        fight.villain.map_or("unknown", Element::label),
        fight.villain_name.as_deref().unwrap_or("-")
    ));
    ic.crime.last_card = Some(card.id.clone());
    ic.crime.last_fight = Some(now);
    ic.crime.rounds = ic.crime.rounds.saturating_add(1);
    ic.crime.acted_at = None;
    ic.crime.target = None;
    say(ic, format!("Crime: playing `w{}``", card.name));
    true
}

/// A world change: the blocks of the previous world are gone.
pub fn on_enter_world(ic: &mut Interceptor) {
    ic.crime.target = None;
    ic.crime.acted_at = None;
    ic.crime.tried.clear();
    ic.crime.next_scan = None;
    ic.crime.last_card = None;
    ic.crime.last_fight = None;
    ic.crime.rounds = 0;
}

fn log(text: &str) {
    if cfg!(test) {
        return;
    }
    if std::fs::metadata(LOG_FILE).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::remove_file(LOG_FILE);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(LOG_FILE) {
        let _ = f.write_all(text.as_bytes());
    }
}

fn state_text(ic: &Interceptor) -> String {
    if ic.crime.enabled {
        format!("`2on`` ({} ms)", ic.crime.delay_ms)
    } else {
        "`4off``".to_string()
    }
}

fn window(ic: &mut Interceptor) {
    let icon = ic.items.find("Crime Wave").unwrap_or(CRIME_WAVE);
    let d = Dialog::new("crime")
        .title("Auto Crime", icon)
        .field("State", &state_text(ic))
        .field("Fights", &ic.crime.fights.to_string())
        .field("Cards played", &ic.crime.rounds.to_string())
        .spacer()
        .button("start", "Start")
        .button("stop", "Stop")
        .text_input("delay", "Delay (ms):", &ic.crime.delay_ms.to_string(), 5)
        .small(&format!("{MIN_DELAY_MS}-{MAX_DELAY_MS} ms between card answers."))
        .small("Punches Crime In Progress blocks and plays the fight.")
        .small("`4Botting: ban risk.``");
    super::tools::show(ic, d, "Close", "Save");
}

fn set(ic: &mut Interceptor, on: bool) {
    ic.crime.enabled = on;
    if !on {
        ic.crime.target = None;
        ic.crime.acted_at = None;
        ic.crime.next_scan = None;
    } else {
        ic.crime.next_scan = None;
        ic.crime.tried.clear();
    }
    say(ic, format!("Auto crime {}", if on { "`2on``" } else { "`4off``" }));
}

fn set_delay(ic: &mut Interceptor, text: &str) {
    match text.trim().parse::<u64>() {
        Ok(ms) if (MIN_DELAY_MS..=MAX_DELAY_MS).contains(&ms) => {
            ic.crime.delay_ms = ms;
            say(ic, format!("Crime delay `w{ms} ms``"));
        }
        _ => warn(ic, format!("Delay must be {MIN_DELAY_MS}-{MAX_DELAY_MS} ms")),
    }
}

fn status(ic: &mut Interceptor) {
    say(
        ic,
        format!(
            "Auto crime: {} - {} fight(s), {} card(s) played, {} block(s) in reach",
            state_text(ic),
            ic.crime.fights,
            ic.crime.rounds,
            in_reach(ic)
        ),
    );
}

fn in_reach(ic: &Interceptor) -> usize {
    let (Some(map), Some(pos)) = (ic.world.as_ref(), ic.session.pos) else { return 0 };
    let me = tile_of(pos);
    map.tiles
        .iter()
        .enumerate()
        .filter(|(_, t)| t.fg == CRIME_BLOCK || t.bg == CRIME_BLOCK)
        .map(|(i, _)| map.xy(i))
        .filter(|p| (p.0 - me.0).abs().max((p.1 - me.1).abs()) <= REACH)
        .count()
}

/// `/crime`, `/crime on|off|status|delay <ms>`.
pub fn crime(ic: &mut Interceptor, args: &[&str]) {
    match args {
        [] => window(ic),
        ["on"] => set(ic, true),
        ["off"] => set(ic, false),
        ["status"] => status(ic),
        ["delay", ms] => set_delay(ic, ms),
        _ => warn(
            ic,
            format!(
                "Usage: {0}crime, {0}crime on|off|status, {0}crime delay <ms>",
                ic.cfg.command.prefix
            ),
        ),
    }
}

pub fn on_dialog(ic: &mut Interceptor, ret: &DialogReturn) -> bool {
    if ret.name != "crime" {
        return false;
    }
    match ret.button {
        Some("start") => set(ic, true),
        Some("stop") => set(ic, false),
        _ => {
            if let Some(ms) = ret.field("delay") {
                if ms.trim() != ic.crime.delay_ms.to_string() {
                    set_delay(ic, ms);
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

    fn window_with(villain: &str, cards: &[(u32, &str)]) -> String {
        let mut m = String::from("set_default_color|`o\nadd_label_with_icon|big|`wCrimefighting``|left|2382|\n");
        m.push_str(&format!("add_textbox|{villain}|left|\n"));
        for (i, (id, name)) in cards.iter().enumerate() {
            m.push_str(&format!("add_button_with_icon|card{i}|`w{name}``|noflags|{id}|\n"));
        }
        m.push_str("end_dialog|crimefight|||\n");
        m
    }

    #[test]
    fn reads_the_cards_and_the_villain() {
        let m = window_with(
            "`4Big Bertha`` plays `wCrush``!",
            &[(2300, "Overheat"), (2308, "Ice Shards"), (2328, "Regeneration")],
        );
        let fight = parse(&m).expect("a card window must parse");
        assert_eq!(fight.dialog, "crimefight");
        assert_eq!(fight.cards.len(), 3);
        assert_eq!(fight.villain, Some(Element::Muscle));
        assert_eq!(fight.cards[0].element, Element::Fire);
        assert_eq!(fight.cards[1].element, Element::Ice);
        assert_eq!(fight.cards[2].element, Element::Neutral);
        assert_eq!(choose(&fight, None).map(|c| c.id.as_str()), Some("card0"));
        // The counter was just played: another card, never the same one twice.
        assert_eq!(choose(&fight, Some("card0")).map(|c| c.id.as_str()), Some("card1"));
    }

    #[test]
    fn elements_counter_in_a_circle() {
        assert_eq!(Element::Fire.beats(), Some(Element::Muscle));
        assert_eq!(Element::Muscle.beats(), Some(Element::Lightning));
        assert_eq!(Element::Lightning.beats(), Some(Element::Ice));
        assert_eq!(Element::Ice.beats(), Some(Element::Fire));
        assert_eq!(Element::Neutral.beats(), None);
        assert_eq!(card_element(2334, ""), Some(Element::Lightning));
        assert_eq!(card_element(0, "`wFrozen Mirror``"), Some(Element::Ice));
        assert_eq!(card_element(0, "Not a card"), None);
    }

    #[test]
    fn picks_the_counter_by_villain_name() {
        let ice = parse(&window_with("`6Jimmy Snow`` is here", &[(2332, "Shocking Fist"), (2294, "Incinerate")])).unwrap();
        assert_eq!(ice.villain, Some(Element::Ice));
        assert_eq!(choose(&ice, None).map(|c| c.name.as_str()), Some("Shocking Fist"));
        let fire = parse(&window_with("`4Firebug`` attacks", &[(2308, "Ice Shards"), (2320, "Super Strength")])).unwrap();
        assert_eq!(choose(&fire, None).map(|c| c.name.as_str()), Some("Ice Shards"));
    }

    #[test]
    fn other_dialogs_are_left_alone() {
        assert!(parse("add_textbox|hi|left|\nend_dialog|surgery|||\n").is_none());
        assert!(parse("add_button|ok|Okay|noflags|0|0|\nend_dialog|popup|||\n").is_none());
        // One card button is not a hand.
        assert!(parse(&window_with("x", &[(2300, "Overheat")])).is_none());
    }
}
