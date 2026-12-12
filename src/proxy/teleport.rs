//! Click teleport.
//!
//! The tile under the cursor comes straight from the game: every click packet
//! carries the clicked tile in `int_x`/`int_y`. No screen geometry, DPI maths,
//! zoom lock or synthetic click is involved, so the target is always the tile
//! the game itself put under the cursor.
//!
//! Clicks inside the real build range are never delayed: a right-click there
//! is forwarded unchanged, so placing blocks works exactly like the vanilla
//! game. Hold the key bound with `/tp key` (default `Ctrl`) and click to walk to
//! any tile. This works with either mouse button, so a fist punch (no block
//! in hand) can teleport too. Out-of-range clicks without the key are dropped,
//! since the server would reject them anyway.
//!
//! The client only sends a click for tiles inside the range from
//! `SetCharacterState` (5 tiles by default), so while teleport mode is on we
//! show the client an enlarged range. That packet is server -> client only; the
//! server still knows the real range and never receives the original click.
//!
//! A walk sends one `State` packet per tile, then moves the client with
//! `OnSetPos`. Clicks during the walk are swallowed, and a cooldown after each
//! walk stops spam that could get the account banned.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use crate::items::ItemNames;
use crate::protocol::game_packet::PacketFlags;
use crate::protocol::{GamePacketType, GameUpdatePacket, Message, Variant};

use super::commands::{say, warn};
use super::effect::Effect;
use super::interceptor::{Interceptor, Verdict};
use super::world::{FLIPPED_X, IS_ON, Special, WorldMap};

const RANGE_BASE: u8 = 126;
/// Range shown to the client while teleport mode is on. The client then sends
/// clicks for far tiles, which the bound key turns into a walk.
const EXTENDED_RANGE: u8 = 60;
/// One physical click can send a `State` and a `TileChangeRequest`; ignore the
/// companion packet so it does not start a second walk.
const CLICK_DEDUP: Duration = Duration::from_millis(300);
const PX_PER_TILE: f32 = 32.0;
/// One tile per step. 140 ms is about 7 tiles/s, below the game's own walk
/// speed, so the server sees a plausible walk instead of a teleport. The whole
/// 1-500 ms range is allowed: faster is snappier, slower looks more human.
const DEFAULT_STEP: Duration = Duration::from_millis(140);
const MIN_STEP_MS: u64 = 1;
const MAX_STEP_MS: u64 = 500;
/// After a walk, refuse another teleport for this long.
const COOLDOWN: Duration = Duration::from_secs(3);
/// Do not repeat the cooldown warning more often than this.
const WARN_EVERY: Duration = Duration::from_secs(1);
/// Paths longer than this are refused. A full 100x60 world has 6000 tiles, so
/// leave room for long detours across the whole world.
const MAX_PATH: usize = 8000;

/// Key (or key combination) that turns a click into a teleport.
/// `key: None` means a modifier alone, e.g. `Ctrl`, which is the default.
#[derive(Debug, Clone, PartialEq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: Option<String>,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self { ctrl: true, alt: false, shift: false, win: false, key: None }
    }
}

impl Hotkey {
    /// Parses `Ctrl`, `T`, `Ctrl+Shift+T`, `F1`, `Mouse4`, etc. Unknown keys are refused.
    pub fn parse(s: &str) -> Option<Self> {
        let mut h = Self { ctrl: false, alt: false, shift: false, win: false, key: None };
        for part in s.split('+') {
            let p = part.trim();
            if p.is_empty() {
                return None;
            }
            match p.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => h.ctrl = true,
                "alt" => h.alt = true,
                "shift" => h.shift = true,
                "win" | "super" | "meta" => h.win = true,
                _ => {
                    if h.key.is_some() {
                        return None;
                    }
                    h.key = Some(canonical_key(p)?);
                }
            }
        }
        Some(h)
    }

    fn vk(&self) -> Option<i32> {
        let k = self.key.as_deref()?;
        Some(match k {
            "Mouse4" => 0x05,
            "Mouse5" => 0x06,
            "Space" => 0x20,
            "Enter" => 0x0D,
            "Tab" => 0x09,
            "Escape" => 0x1B,
            "Backspace" => 0x08,
            "Delete" => 0x2E,
            "Insert" => 0x2D,
            "Home" => 0x24,
            "End" => 0x23,
            "PageUp" => 0x21,
            "PageDown" => 0x22,
            "Up" => 0x26,
            "Down" => 0x28,
            "Left" => 0x25,
            "Right" => 0x27,
            "Plus" => 0xBB,
            "Minus" => 0xBD,
            _ if k.len() == 1 => {
                let b = k.as_bytes()[0];
                if b.is_ascii_uppercase() {
                    0x41 + (b - b'A') as i32
                } else if b.is_ascii_digit() {
                    0x30 + (b - b'0') as i32
                } else {
                    return None;
                }
            }
            _ if k.starts_with('F') => {
                let n = k[1..].parse::<i32>().ok()?;
                (1..=12).contains(&n).then_some(0x70 + n - 1)?
            }
            _ => return None,
        })
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        if let Some(k) = &self.key {
            parts.push(k);
        }
        write!(f, "{}", parts.join("+"))
    }
}

fn canonical_key(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        return (b.is_ascii_lowercase() || b.is_ascii_digit()).then(|| (b as char).to_ascii_uppercase().to_string());
    }
    let named = [
        ("f1", "F1"), ("f2", "F2"), ("f3", "F3"), ("f4", "F4"), ("f5", "F5"), ("f6", "F6"), ("f7", "F7"), ("f8", "F8"),
        ("f9", "F9"), ("f10", "F10"), ("f11", "F11"), ("f12", "F12"), ("space", "Space"), ("enter", "Enter"),
        ("tab", "Tab"), ("esc", "Escape"), ("escape", "Escape"), ("backspace", "Backspace"), ("delete", "Delete"),
        ("insert", "Insert"), ("home", "Home"), ("end", "End"), ("pageup", "PageUp"), ("pagedown", "PageDown"),
        ("up", "Up"), ("down", "Down"), ("left", "Left"), ("right", "Right"), ("plus", "Plus"), ("minus", "Minus"),
        ("mouse4", "Mouse4"), ("mb4", "Mouse4"), ("back", "Mouse4"), ("side1", "Mouse4"),
        ("mouse5", "Mouse5"), ("mb5", "Mouse5"), ("forward", "Mouse5"), ("side2", "Mouse5"),
    ];
    named.iter().find(|(alias, _)| *alias == lower).map(|(_, key)| (*key).to_string())
}

#[cfg(windows)]
fn key_state(vk: i32) -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
    }
    // SAFETY: plain Win32 call without pointers.
    unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 }
}

#[cfg(not(windows))]
fn key_state(_: i32) -> bool {
    false
}

/// Replaceable in tests so the flow can be checked without real keys.
fn hotkey_down(h: &Hotkey) -> bool {
    if h.ctrl && !key_state(0x11) {
        return false;
    }
    if h.alt && !key_state(0x12) {
        return false;
    }
    if h.shift && !key_state(0x10) {
        return false;
    }
    if h.win && !(key_state(0x5B) || key_state(0x5C)) {
        return false;
    }
    match h.key.as_deref() {
        None => true,
        Some(_) => h.vk().is_some_and(key_state),
    }
}

pub struct Teleport {
    pub enabled: bool,
    pub step: Duration,
    /// Ranges the server really allows, from the last `SetCharacterState`.
    pub build_range: Option<u8>,
    pub punch_range: Option<u8>,
    /// Last real `SetCharacterState` for us, kept to restore the range later.
    last_state: Option<GameUpdatePacket>,
    /// Whether the client currently sees the enlarged range.
    shown_extended: bool,
    /// While walking a path the client's own movement must not reach the server.
    pub busy_until: Option<Instant>,
    /// No new teleport until this instant.
    pub cooldown_until: Option<Instant>,
    /// Last cooldown warning, so a spam click does not flood the screen.
    warned_at: Option<Instant>,
    /// Last teleport trigger, so the companion packet of one click is ignored.
    last_click: Option<(i32, i32, Instant)>,
    /// Clock; replaceable so the flow can be tested without sleeping.
    pub now: fn() -> Instant,
    /// Key combination that turns a click into a teleport.
    pub hotkey: Hotkey,
    /// Replaceable in tests, so no real keyboard is needed.
    pub hotkey_read: fn(&Hotkey) -> bool,
}

impl Default for Teleport {
    fn default() -> Self {
        Self {
            enabled: false,
            step: DEFAULT_STEP,
            build_range: None,
            punch_range: None,
            last_state: None,
            shown_extended: false,
            busy_until: None,
            cooldown_until: None,
            warned_at: None,
            last_click: None,
            now: Instant::now,
            hotkey: Hotkey::default(),
            hotkey_read: hotkey_down,
        }
    }
}

/// The interceptor's clock (replaceable in tests).
fn now(ic: &Interceptor) -> Instant {
    (ic.teleport.now)()
}

// ── Passability and paths ────────────────────────────────────────────────────

/// Can the player move into (x, y) going in direction `dir`?
pub fn passable(map: &WorldMap, items: &ItemNames, user_id: u32, x: i32, y: i32, dir: (i32, i32)) -> bool {
    let Some(tile) = map.tile(x, y) else { return false };
    if tile.fg == 0 {
        return true;
    }
    match &tile.special {
        Special::VipEntrance(a) | Special::FriendsEntrance(a) => return a.allows(user_id),
        Special::StormyCloud { solid } => return !solid,
        _ => {}
    }
    match items.collision(tile.fg as u32) {
        Some(0) => true,
        Some(2) => dir != (0, 1), // platform: can't drop through
        Some(3 | 10 | 11) => map.has_access(x, y, user_id),
        Some(4) => tile.flags & IS_ON != 0,
        Some(5) => {
            if tile.flags & FLIPPED_X != 0 {
                dir != (1, 0)
            } else {
                dir != (-1, 0)
            }
        }
        Some(7) => dir != (0, -1),
        Some(9) => tile.flags & IS_ON == 0,
        // Solid, unknown items, gates we cannot judge.
        _ => false,
    }
}

/// Shortest 4-way path from `from` to `to`, excluding `from`. Gravity is ignored.
pub fn find_path(
    map: &WorldMap,
    items: &ItemNames,
    user_id: u32,
    from: (i32, i32),
    to: (i32, i32),
) -> Option<Vec<(i32, i32)>> {
    if from == to {
        return Some(Vec::new());
    }
    if !passable(map, items, user_id, to.0, to.1, (0, 0)) {
        return None;
    }
    let mut came: HashMap<(i32, i32), (i32, i32)> = HashMap::new();
    let mut queue = VecDeque::from([from]);
    came.insert(from, from);
    while let Some(cur) = queue.pop_front() {
        if cur == to {
            let mut path = vec![cur];
            let mut at = cur;
            while came[&at] != from {
                at = came[&at];
                path.push(at);
            }
            path.reverse();
            return (path.len() <= MAX_PATH).then_some(path);
        }
        for dir in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let next = (cur.0 + dir.0, cur.1 + dir.1);
            if !came.contains_key(&next) && passable(map, items, user_id, next.0, next.1, dir) {
                came.insert(next, cur);
                queue.push_back(next);
            }
        }
    }
    None
}

/// Tile under a pixel position from `State` / `OnSetPos`.
pub fn tile_of(pos: (f32, f32)) -> (i32, i32) {
    (((pos.0 + 10.0) / PX_PER_TILE).floor() as i32, ((pos.1 + 15.0) / PX_PER_TILE).floor() as i32)
}

// ── Packet hooks ─────────────────────────────────────────────────────────────

/// Our own `SetCharacterState`: remember the real range the server allows, then
/// show the client an enlarged range while teleport mode is on.
pub fn on_character_state(ic: &mut Interceptor, pkt: GameUpdatePacket) -> Verdict {
    // On world entry this can come before our OnSpawn, when our netID is not known yet.
    if ic.session.net_id.is_some_and(|me| me != pkt.net_id) {
        return Verdict::Forward;
    }
    ic.teleport.build_range = Some(pkt.jump_count.saturating_sub(RANGE_BASE));
    ic.teleport.punch_range = Some(pkt.animation_type.saturating_sub(RANGE_BASE));
    tracing::debug!(
        "range: build {:?}, punch {:?}",
        ic.teleport.build_range,
        ic.teleport.punch_range
    );
    ic.teleport.last_state = Some(pkt.clone());
    let extend = ic.teleport.enabled;
    // Before OnSpawn the netID is unknown, so keep the real packet for now and
    // let `tick` send the enlarged one once we know the packet is ours.
    if !extend || ic.session.net_id.is_none() {
        ic.teleport.shown_extended = false;
        return Verdict::Forward;
    }
    ic.teleport.shown_extended = true;
    Verdict::Replace(Message::Game(extended(pkt)).encode())
}

/// Called every bridge loop: keep the range shown to the client in sync with
/// teleport mode, including world entry where `OnSpawn` arrives late.
pub fn tick(ic: &mut Interceptor) {
    let Some(me) = ic.session.net_id else { return };
    let Some(state) = ic.teleport.last_state.clone() else { return };
    if state.net_id != me {
        // The stored packet belonged to the previous world or another avatar.
        ic.teleport.last_state = None;
        ic.teleport.build_range = None;
        ic.teleport.punch_range = None;
        ic.teleport.shown_extended = false;
        return;
    }
    let want = ic.teleport.enabled;
    if want != ic.teleport.shown_extended {
        show_range(ic, want);
    }
}

/// Sends the client our last `SetCharacterState`, enlarged or as received.
fn show_range(ic: &mut Interceptor, extend: bool) {
    if ic.teleport.shown_extended == extend {
        return;
    }
    let Some(me) = ic.session.net_id else { return };
    let Some(state) = ic.teleport.last_state.clone() else { return };
    if state.net_id != me {
        return;
    }
    let pkt = if extend { extended(state) } else { state };
    ic.teleport.shown_extended = extend;
    ic.emit(Effect::ToClient(Message::Game(pkt).encode()));
}

fn extended(mut pkt: GameUpdatePacket) -> GameUpdatePacket {
    pkt.jump_count = RANGE_BASE.saturating_add(EXTENDED_RANGE);
    pkt.animation_type = RANGE_BASE.saturating_add(EXTENDED_RANGE);
    pkt
}

fn cooldown_left(ic: &Interceptor, now: Instant) -> Option<Duration> {
    let until = ic.teleport.cooldown_until?;
    (now < until).then(|| until - now)
}

fn warn_cooldown(ic: &mut Interceptor, left: Duration) {
    let now = now(ic);
    if ic.teleport.warned_at.is_some_and(|t| now.checked_duration_since(t).is_some_and(|d| d < WARN_EVERY)) {
        return;
    }
    ic.teleport.warned_at = Some(now);
    warn(ic, format!("teleport cooldown: {:.1}s left", left.as_secs_f32()));
}

/// A click from the client (`TileChangeRequest`, or `State` with PUNCH/PLACE).
/// A physical click can send both packets; the companion packet is ignored.
///
/// - Bound key held: walk to the clicked tile, near or far.
/// - Otherwise in range: forward untouched and immediately, so place/punch
///   behaves exactly like the vanilla game.
/// - Otherwise out of range: drop, since the server would reject it.
pub fn on_click(ic: &mut Interceptor, x: i32, y: i32, place: bool) -> Verdict {
    if !ic.teleport.enabled || x < 0 || y < 0 {
        return Verdict::Forward;
    }
    let now = now(ic);
    if ic.teleport.busy_until.is_some_and(|t| now < t) {
        return Verdict::Drop;
    }
    // The companion packet of a click that already started a teleport must be
    // dropped even after `teleport_to` moved `session.pos` to the destination.
    if is_repeat_click(ic, x, y, now) {
        return Verdict::Drop;
    }
    if (ic.teleport.hotkey_read)(&ic.teleport.hotkey) {
        mark_click(ic, x, y, now);
        tracing::info!("teleport to the {}-clicked tile ({x},{y})", ic.teleport.hotkey);
        teleport_to(ic, (x, y));
        return Verdict::Drop;
    }
    // A normal place/punch inside the real range is never delayed.
    if in_reach(ic, x, y, place) != Some(false) {
        return Verdict::Forward;
    }
    // The server would reject this reach; the bound key is the way to go there.
    Verdict::Drop
}

/// Whether this is the second packet of a click that already teleported.
fn is_repeat_click(ic: &Interceptor, x: i32, y: i32, now: Instant) -> bool {
    ic.teleport
        .last_click
        .is_some_and(|(cx, cy, t)| (cx, cy) == (x, y) && now < t + CLICK_DEDUP)
}

fn mark_click(ic: &mut Interceptor, x: i32, y: i32, now: Instant) {
    ic.teleport.last_click = Some((x, y, now));
}

/// Whether a click is inside the range the server accepts. `None` when the
/// range or our position is still unknown; those clicks are forwarded so
/// normal building never breaks.
fn in_reach(ic: &Interceptor, x: i32, y: i32, place: bool) -> Option<bool> {
    let range = if place { ic.teleport.build_range } else { ic.teleport.punch_range }?;
    let pos = ic.session.pos?;
    let (px, py) = tile_of(pos);
    let reach = (x - px).abs().max((y - py).abs());
    Some(reach <= range as i32 + 1)
}

/// The client's own movement while we are walking a path would undo it.
pub fn hold_client_movement(ic: &mut Interceptor) -> bool {
    match ic.teleport.busy_until {
        Some(t) if now(ic) < t => true,
        Some(_) => {
            ic.teleport.busy_until = None;
            false
        }
        None => false,
    }
}

pub fn teleport_to(ic: &mut Interceptor, target: (i32, i32)) {
    let now = now(ic);
    if ic.teleport.busy_until.is_some_and(|t| now < t) {
        warn(ic, "already teleporting");
        return;
    }
    if let Some(left) = cooldown_left(ic, now) {
        warn_cooldown(ic, left);
        return;
    }
    let Some((start, net_id)) = walk_start(ic) else { return };
    let user_id = ic.session.user_id.unwrap_or(0) as u32;
    let Some(map) = ic.world.as_ref() else { return };
    let Some(path) = find_path(map, &ic.items, user_id, start, target) else {
        warn(ic, format!("can't reach ({}, {})", target.0, target.1));
        return;
    };
    if path.is_empty() {
        return;
    }
    let total = walk(ic, start, &path, net_id);
    ic.emit(Effect::overlay(format!("Teleported ({} tiles) {}s", path.len(), seconds(total))).later(total));
}

/// Seconds with a decimal comma, e.g. `0,2s`, without trailing zeroes.
fn seconds(d: Duration) -> String {
    let raw = format!("{:.2}", d.as_secs_f64());
    let raw = raw.trim_end_matches('0').trim_end_matches('.');
    let raw = if raw.contains('.') { raw.to_string() } else { format!("{raw},0") };
    raw.replace('.', ",")
}

/// Where a walk starts and our netID; warns and returns `None` when unknown.
pub fn walk_start(ic: &mut Interceptor) -> Option<((i32, i32), i32)> {
    if ic.world.is_none() {
        warn(ic, "world map not available here, cannot teleport");
        return None;
    }
    let (Some(pos), Some(net_id)) = (ic.session.pos, ic.session.net_id) else {
        warn(ic, "move a little first so the proxy knows where you are");
        return None;
    };
    Some((tile_of(pos), net_id))
}

/// Sends one `State` per tile of `path` (starting next to `start`), then
/// moves the client to the end. Returns when the last step is sent.
pub fn walk(ic: &mut Interceptor, start: (i32, i32), path: &[(i32, i32)], net_id: i32) -> Duration {
    walk_facing(ic, start, path, net_id, None)
}

/// [`walk`]; `facing_left`: keep facing that way instead of where each step goes.
pub fn walk_facing(ic: &mut Interceptor, start: (i32, i32), path: &[(i32, i32)], net_id: i32, facing_left: Option<bool>) -> Duration {
    let Some(&end_tile) = path.last() else { return Duration::ZERO };
    let step = ic.teleport.step;
    let mut prev = start;
    for (i, &(x, y)) in path.iter().enumerate() {
        let mut flags = PacketFlags::WALK | PacketFlags::STANDING;
        flags.set(PacketFlags::FACING_LEFT, facing_left.unwrap_or(x < prev.0));
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::State,
            vec_x: (x * 32) as f32,
            vec_y: (y * 32) as f32,
            int_x: -1,
            int_y: -1,
            flags,
            ..Default::default()
        };
        ic.emit(Effect::ToServer(Message::Game(pkt).encode()).later(step * i as u32));
        prev = (x, y);
    }
    let end = ((end_tile.0 * 32) as f32, (end_tile.1 * 32) as f32);
    let total = step * path.len() as u32;
    ic.emit(
        Effect::client_call(net_id, vec![Variant::String("OnSetPos".into()), Variant::Vec2(end.0, end.1)]).later(total),
    );
    ic.session.pos = Some(end);
    let now = now(ic);
    ic.teleport.busy_until = Some(now + total + Duration::from_millis(250));
    // Spam clicking would send a burst of walks the server can flag; one
    // teleport every few seconds is far below anything a human can do.
    ic.teleport.cooldown_until = Some(now + total + COOLDOWN);
    tracing::info!("walk {start:?} -> {end_tile:?}: {} steps", path.len());
    total
}

// ── Command ──────────────────────────────────────────────────────────────────

/// `/tp` toggles click teleport, `/tp <x> <y>` goes there, `/tp speed <ms>`,
/// `/tp key <combo>` binds the trigger key.
pub fn tp(ic: &mut Interceptor, args: &[&str]) {
    match args {
        [] => {
            ic.teleport.enabled = !ic.teleport.enabled;
            let on = ic.teleport.enabled;
            show_range(ic, on);
            if on {
                say(ic, format!("teleport `2on``: hold `w{}`` and click a tile to go there", ic.teleport.hotkey));
            } else {
                say(ic, "teleport `4off``");
            }
        }
        ["key", rest @ ..] if !rest.is_empty() => {
            // `Ctrl + T` arrives as three arguments; rebuild one combo.
            let combo = rest.iter().copied().filter(|p| *p != "+").collect::<Vec<_>>().join("+");
            match Hotkey::parse(&combo) {
                Some(h) => {
                    ic.teleport.hotkey = h;
                    say(ic, format!("teleport key `w{}``: hold it and click a tile", ic.teleport.hotkey));
                }
                None => warn(ic, "key must be a key or a combo, e.g. T, Ctrl+T, F1, Mouse4"),
            }
        }
        ["speed", ms] => match ms.parse::<u64>() {
            Ok(ms) if (MIN_STEP_MS..=MAX_STEP_MS).contains(&ms) => {
                ic.teleport.step = Duration::from_millis(ms);
                say(ic, format!("teleport step `w{ms}ms`` per tile"));
            }
            _ => warn(ic, format!("speed must be {MIN_STEP_MS}-{MAX_STEP_MS} ms per tile")),
        },
        [x, y] => match (x.parse(), y.parse()) {
            (Ok(x), Ok(y)) => teleport_to(ic, (x, y)),
            _ => warn(ic, format!("usage: {}tp <x> <y>", ic.cfg.command.prefix)),
        },
        _ => warn(ic, format!("usage: {}tp, {}tp <x> <y>, {}tp speed <ms>, {}tp key <combo>", ic.cfg.command.prefix, ic.cfg.command.prefix, ic.cfg.command.prefix, ic.cfg.command.prefix)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_from_pixels() {
        // From the click capture: standing at (1093,738) next to tile 34,23.
        assert_eq!(tile_of((1093.0, 738.0)), (34, 23));
        assert_eq!(tile_of((64.0, 64.0)), (2, 2));
    }

    #[test]
    fn hotkey_parses_keys_combos_and_side_buttons() {
        let h = Hotkey::parse("Ctrl+Shift+T").unwrap();
        assert!(h.ctrl && h.shift && !h.alt && h.key.as_deref() == Some("T"));
        assert_eq!(h.to_string(), "Ctrl+Shift+T");
        assert_eq!(Hotkey::parse("F1").unwrap().key.as_deref(), Some("F1"));
        assert_eq!(Hotkey::parse("mouse4").unwrap().key.as_deref(), Some("Mouse4"));
        assert_eq!(Hotkey::parse("back").unwrap().key.as_deref(), Some("Mouse4"));
        assert_eq!(Hotkey::parse("Mouse5").unwrap().vk(), Some(0x06));
        assert!(Hotkey::parse("Ctrl").unwrap().key.is_none());
        assert!(Hotkey::parse("Ctrl+").is_none());
        assert!(Hotkey::parse("T+T").is_none());
    }

    #[test]
    fn overlay_seconds_use_a_decimal_comma() {
        assert_eq!(seconds(Duration::from_millis(480)), "0,48");
        assert_eq!(seconds(Duration::from_millis(400)), "0,4");
        assert_eq!(seconds(Duration::from_millis(1250)), "1,25");
        assert_eq!(seconds(Duration::ZERO), "0,0");
    }
}

#[cfg(test)]
mod flow_tests {
    use super::*;
    use crate::config::Config;
    use crate::proxy::Direction;
    use crate::proxy::world::Tile;
    use std::cell::Cell;
    use std::sync::Arc;

    thread_local! {
        static TEST_NOW: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    fn test_now() -> Instant {
        TEST_NOW.with(|c| c.get().unwrap_or_else(Instant::now))
    }
    fn bump_test_now(d: Duration) {
        TEST_NOW.with(|c| c.set(Some(test_now() + d)));
    }

    const DIRT: u16 = 2;
    const PLATFORM: u16 = 102;

    /// 6x4 map, `#` dirt, `=` platform, `.` air.
    fn map(rows: &[&str]) -> WorldMap {
        let tiles = rows
            .iter()
            .flat_map(|r| r.chars())
            .map(|c| Tile {
                fg: match c {
                    '#' => DIRT,
                    '=' => PLATFORM,
                    _ => 0,
                },
                ..Default::default()
            })
            .collect();
        WorldMap { name: "T".into(), width: rows[0].len() as u32, height: rows.len() as u32, tiles, last_object_uid: None, objects: Vec::new() }
    }

    fn items() -> ItemNames {
        ItemNames::with_collision(&[(DIRT as u32, 1), (PLATFORM as u32, 2)])
    }

    #[test]
    fn paths_go_around_blocks() {
        let m = map(&["......", ".####.", "......", "######"]);
        let path = find_path(&m, &items(), 0, (0, 2), (5, 0)).unwrap();
        assert_eq!(path.last(), Some(&(5, 0)));
        assert!(path.iter().all(|&(x, y)| m.tile(x, y).unwrap().fg == 0));
        assert!(find_path(&m, &items(), 0, (0, 2), (2, 3)).is_none()); // inside dirt
    }

    #[test]
    fn platforms_block_going_down() {
        let m = map(&["......", "======", "......"]);
        assert!(find_path(&m, &items(), 0, (0, 0), (0, 2)).is_none());
        assert!(find_path(&m, &items(), 0, (0, 2), (0, 0)).is_some());
    }

    fn ic_in(m: WorldMap) -> Interceptor {
        let mut cfg = Config::default();
        cfg.log.text = false;
        cfg.log.variant = false;
        let mut ic = Interceptor::with_items(Arc::new(cfg), Arc::new(items()));
        ic.world = Some(m);
        ic.session.net_id = Some(2);
        ic.session.pos = Some((0.0, 64.0)); // tile (0,2)
        ic.teleport.enabled = true;
        ic.teleport.build_range = Some(2);
        ic.teleport.punch_range = Some(2);
        ic.teleport.hotkey_read = |_| false;
        ic
    }

    /// A real click from the game; `place` is the right mouse button.
    fn click(ic: &mut Interceptor, x: i32, y: i32, place: bool) -> Verdict {
        let button = if place { PacketFlags::PLACE } else { PacketFlags::PUNCH };
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::State,
            flags: PacketFlags::STANDING | PacketFlags::TILE_CHANGE | button,
            vec_x: 0.0,
            vec_y: 64.0,
            int_x: x,
            int_y: y,
            ..Default::default()
        };
        ic.handle(Direction::ToServer, &Message::Game(pkt).encode())
    }

    fn tile_change(ic: &mut Interceptor, x: i32, y: i32, value: u32) -> Verdict {
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::TileChangeRequest,
            int_x: x,
            int_y: y,
            value,
            ..Default::default()
        };
        ic.handle(Direction::ToServer, &Message::Game(pkt).encode())
    }

    fn walk_states(ic: &mut Interceptor) -> usize {
        ic.take_effects()
            .iter()
            .filter(|e| matches!(e, Effect::Later(_, inner) if matches!(**inner, Effect::ToServer(_))))
            .count()
    }

    #[test]
    fn in_range_right_click_is_forwarded_immediately() {
        let mut ic = ic_in(map(&["......", "......", "......"]));
        assert_eq!(click(&mut ic, 2, 2, true), Verdict::Forward);
        assert_eq!(tile_change(&mut ic, 2, 2, 10), Verdict::Forward);
        assert!(ic.take_effects().is_empty(), "nothing is held back or delayed");
    }

    #[test]
    fn unknown_range_forwards_clicks() {
        let mut ic = ic_in(map(&["......", "......", "......"]));
        ic.teleport.build_range = None;
        assert_eq!(click(&mut ic, 5, 0, true), Verdict::Forward, "never break building before the range is known");
    }

    #[test]
    fn hotkey_click_teleports_without_holding_a_block() {
        let mut ic = ic_in(map(&["......", ".####.", "......", "######"]));
        ic.teleport.hotkey_read = |_| true;
        // `place = false` is a fist click: no block in hand.
        assert_eq!(click(&mut ic, 5, 0, false), Verdict::Drop);
        assert_eq!(walk_states(&mut ic), 7);
        assert!(ic.teleport.busy_until.is_some());
    }

    #[test]
    fn hotkey_click_teleports_to_a_close_tile() {
        let mut ic = ic_in(map(&["......", ".####.", "......", "######"]));
        ic.teleport.hotkey_read = |_| true;
        assert_eq!(click(&mut ic, 2, 2, true), Verdict::Drop);
        assert_eq!(walk_states(&mut ic), 2, "close tile, but the bound key means teleport");
    }

    #[test]
    fn companion_packet_does_not_start_a_second_walk() {
        let mut ic = ic_in(map(&["......", ".####.", "......", "######"]));
        ic.teleport.hotkey_read = |_| true;
        TEST_NOW.with(|c| c.set(Some(Instant::now())));
        ic.teleport.now = test_now;
        assert_eq!(click(&mut ic, 5, 0, true), Verdict::Drop);
        assert_eq!(walk_states(&mut ic), 7);
        // Pretend the walk ended; the second packet of the same click must not
        // start another walk even though the cooldown is still running.
        ic.teleport.busy_until = None;
        bump_test_now(Duration::from_millis(50));
        assert_eq!(tile_change(&mut ic, 5, 0, 10), Verdict::Drop);
        assert_eq!(walk_states(&mut ic), 0);
    }

    #[test]
    fn teleport_to_sends_the_walk_and_overlay() {
        let mut ic = ic_in(map(&["......", ".####.", "......", "######"]));
        teleport_to(&mut ic, (5, 0));
        let effects = ic.take_effects();
        assert_eq!(
            effects.iter().filter(|e| matches!(e, Effect::Later(_, inner) if matches!(**inner, Effect::ToServer(_)))).count(),
            7
        );
        let calls: Vec<(i32, crate::protocol::VariantList)> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Later(_, inner) => match inner.as_ref() {
                    Effect::ToClient(b) => match Message::decode(b)? {
                        Message::Game(p) => Some((p.net_id, crate::protocol::VariantList::parse(&p.extra)?)),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(calls[0].0, 2);
        assert_eq!(calls[0].1.function(), Some("OnSetPos"));
        assert_eq!(calls[0].1.get(1), Some(&Variant::Vec2(160.0, 0.0)));
        let text = calls[1].1.get(1).and_then(Variant::as_str).unwrap();
        assert_eq!(text, "Teleported (7 tiles) 0,98s");
    }

    /// Game packets we sent the client in order, ignoring warnings.
    fn to_client_games(ic: &mut Interceptor) -> Vec<GameUpdatePacket> {
        let mut out = Vec::new();
        for e in ic.take_effects() {
            if let Effect::ToClient(b) = e {
                if let Some(Message::Game(p)) = Message::decode(&b) {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Text of the screen overlay warnings we emitted.
    fn overlay_texts(ic: &mut Interceptor) -> Vec<String> {
        let mut out = Vec::new();
        for e in ic.take_effects() {
            if let Effect::ToClient(b) = e {
                if let Some(Message::Game(p)) = Message::decode(&b) {
                    if let Some(vl) = crate::protocol::VariantList::parse(&p.extra) {
                        if let Some(t) = vl.get(1).and_then(Variant::as_str) {
                            out.push(t.to_string());
                        }
                    }
                }
            }
        }
        out
    }

    #[test]
    fn character_state_is_enlarged_for_the_client_only() {
        let mut ic = ic_in(map(&["......", "......"]));
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::SetCharacterState,
            jump_count: RANGE_BASE + 5,
            animation_type: RANGE_BASE + 5,
            net_id: 2,
            ..Default::default()
        };
        let b = match on_character_state(&mut ic, pkt) {
            Verdict::Replace(b) => b,
            _ => panic!("expected a replaced packet"),
        };
        // The real ranges stay untouched in our session data...
        assert_eq!(ic.teleport.build_range, Some(5));
        assert_eq!(ic.teleport.punch_range, Some(5));
        assert_eq!(ic.teleport.shown_extended, true);
        // ...and the client sees the enlarged range.
        let sent = match Message::decode(&b) {
            Some(Message::Game(p)) => p,
            _ => panic!("not a game packet"),
        };
        assert_eq!(sent.jump_count, RANGE_BASE + EXTENDED_RANGE);
        assert_eq!(sent.animation_type, RANGE_BASE + EXTENDED_RANGE);
    }

    #[test]
    fn character_state_of_other_players_is_ignored() {
        let mut ic = ic_in(map(&["......"]));
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::SetCharacterState,
            jump_count: RANGE_BASE + 9,
            animation_type: RANGE_BASE + 9,
            net_id: 99,
            ..Default::default()
        };
        assert_eq!(on_character_state(&mut ic, pkt), Verdict::Forward);
        assert_eq!(ic.teleport.build_range, Some(2), "our own range is untouched");
        assert_eq!(ic.teleport.punch_range, Some(2));
    }

    #[test]
    fn tick_sends_extended_once_the_net_id_is_known() {
        let mut ic = ic_in(map(&["......", "......"]));
        ic.session.net_id = None;
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::SetCharacterState,
            jump_count: RANGE_BASE + 3,
            animation_type: RANGE_BASE + 3,
            net_id: 2,
            ..Default::default()
        };
        assert_eq!(on_character_state(&mut ic, pkt), Verdict::Forward);
        ic.session.net_id = Some(2);
        tick(&mut ic);
        assert_eq!(to_client_games(&mut ic).last().map(|p| p.jump_count), Some(RANGE_BASE + EXTENDED_RANGE));
        tick(&mut ic);
        assert!(to_client_games(&mut ic).is_empty(), "the extended packet is already up to date");
    }

    #[test]
    fn toggling_teleport_off_restores_the_real_range() {
        let mut ic = ic_in(map(&["......", "......"]));
        let pkt = GameUpdatePacket {
            packet_type: GamePacketType::SetCharacterState,
            jump_count: RANGE_BASE + 4,
            animation_type: RANGE_BASE + 4,
            net_id: 2,
            ..Default::default()
        };
        on_character_state(&mut ic, pkt);
        ic.take_effects();
        ic.teleport.enabled = false;
        tick(&mut ic);
        assert_eq!(to_client_games(&mut ic).last().map(|p| p.jump_count), Some(RANGE_BASE + 4));
        // Turning it on again re-enlarges the range.
        ic.teleport.enabled = true;
        tick(&mut ic);
        assert_eq!(to_client_games(&mut ic).last().map(|p| p.jump_count), Some(RANGE_BASE + EXTENDED_RANGE));
    }

    #[test]
    fn cooldown_blocks_new_teleports_and_expires() {
        let mut ic = ic_in(map(&["......", "......", "......"]));
        teleport_to(&mut ic, (5, 0)); // walks 7 tiles
        ic.take_effects();
        assert!(ic.teleport.cooldown_until.is_some());
        // The walk is done; teleport is refused while cooling down, place is not.
        ic.teleport.busy_until = None;
        assert_eq!(click(&mut ic, 2, 2, true), Verdict::Forward, "place works during cooldown");
        teleport_to(&mut ic, (0, 0));
        let warnings = overlay_texts(&mut ic);
        assert!(warnings.iter().any(|t| t.contains("cooldown")), "a warning is shown");
        assert_eq!(walk_states(&mut ic), 0, "no new walk during cooldown");
        // After the cooldown passes, teleport works again.
        ic.teleport.cooldown_until = Some(Instant::now() - Duration::from_secs(1));
        ic.session.pos = Some((0.0, 64.0)); // back to the start tile
        teleport_to(&mut ic, (5, 0));
        assert_eq!(walk_states(&mut ic), 7);
    }

    #[test]
    fn tp_speed_is_validated() {
        let mut ic = ic_in(map(&["......"]));
        tp(&mut ic, &["speed", "0"]);
        assert_eq!(ic.teleport.step, DEFAULT_STEP, "below the minimum is rejected");
        tp(&mut ic, &["speed", "1"]);
        assert_eq!(ic.teleport.step, Duration::from_millis(1));
        tp(&mut ic, &["speed", "500"]);
        assert_eq!(ic.teleport.step, Duration::from_millis(500));
        tp(&mut ic, &["speed", "501"]);
        assert_eq!(ic.teleport.step, Duration::from_millis(500), "above the maximum is rejected");
    }

    #[test]
    fn tp_key_accepts_spaced_combos() {
        let mut ic = ic_in(map(&["......"]));
        tp(&mut ic, &["key", "Ctrl", "+", "Shift", "+", "T"]);
        assert_eq!(ic.teleport.hotkey, Hotkey::parse("Ctrl+Shift+T").unwrap());
        tp(&mut ic, &["key", "Mouse4"]);
        assert_eq!(ic.teleport.hotkey.key.as_deref(), Some("Mouse4"));
    }

    #[test]
    fn plain_clicks_respect_the_real_range() {
        let mut ic = ic_in(map(&["......", "......", "......"]));
        assert_eq!(click(&mut ic, 2, 2, false), Verdict::Forward);
        // Without the bound key, a click the server would reject is simply dropped.
        assert_eq!(click(&mut ic, 5, 0, false), Verdict::Drop);
        assert_eq!(walk_states(&mut ic), 0);
        ic.teleport.enabled = false;
        assert_eq!(click(&mut ic, 5, 0, false), Verdict::Forward);
    }

    #[test]
    fn clicks_during_a_walk_are_swallowed() {
        let mut ic = ic_in(map(&["......", "......", "......"]));
        ic.teleport.busy_until = Some(Instant::now() + Duration::from_secs(1));
        assert_eq!(click(&mut ic, 2, 2, false), Verdict::Drop);
    }
}
