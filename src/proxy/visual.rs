//! `/visual`: things only your own client shows.
//!
//! Two kinds, both client-side only - other players never see them:
//!
//! - **Title** (`/visual title [text|off]`): a tag in front of your own
//!   nameplate, the way the Legendary title sits above a name. The nameplate is
//!   ours to change with `OnNameChanged`; the tag is kept apart from the name
//!   so `/nick` and the ping suffix never overwrite each other.
//! - **Items** (`/visual item <name> [count]`): item sprites floating around
//!   you, injected as `ItemChangeObject` with a number the server never handed
//!   out. [`super::fake_drop`] translates those numbers both ways, so real
//!   objects keep working and picking a fake up is swallowed before it reaches
//!   the server.
//!
//! `/visual clear` removes every local object (the fake Dirt of `/dlocal` too -
//! they share one numbering), `/visual off` also drops the title.

use std::time::Duration;

use crate::protocol::{GamePacketType, GameUpdatePacket, Message};

use super::commands::{say, warn};
use super::effect::Effect;
use super::interceptor::Interceptor;

/// `net_id` of an `ItemChangeObject` that drops a new object.
const NEW_OBJECT: i32 = -1;
/// A player that does not exist, used to remove an object without anyone
/// getting it into their inventory.
const NOBODY: i32 = 0x7fff_fff0;
/// Local objects one world may hold (each one costs a uid translation entry).
const MAX_FAKES: usize = 96;
/// Most item sprites in one `/visual item`.
const MAX_BATCH: u32 = 20;
/// The default Legendary-style tag.
const LEGENDARY: &str = "`6[`yLEGENDARY`6]`` ";
/// Sprites around the player, in pixels from the feet (8 slots, clockwise).
const RING: &[(f32, f32)] = &[
    (0.0, -44.0),
    (34.0, -30.0),
    (48.0, 0.0),
    (34.0, 30.0),
    (0.0, 44.0),
    (-34.0, 30.0),
    (-48.0, 0.0),
    (-34.0, -30.0),
];

/// `/visual title [text|off]`: the tag in front of our own name.
fn title(ic: &mut Interceptor, rest: &[&str]) {
    let text = rest.join(" ").trim().to_string();
    match text.as_str() {
        "off" | "clear" | "none" => {
            super::name_ping::set_title(ic, None);
            say(ic, "Title `4off``");
        }
        "" => {
            super::name_ping::set_title(ic, Some(LEGENDARY.to_string()));
            say(ic, "Title `wLegendary`` on (only you see it)");
        }
        _ => {
            let mut tag = text;
            if !tag.ends_with(' ') {
                tag.push(' ');
            }
            super::name_ping::set_title(ic, Some(tag.clone()));
            say(ic, format!("Title `w{tag}`` on (only you see it)"));
        }
    }
}

/// `/visual item <name> [count]`: floating sprites around the player.
fn items(ic: &mut Interceptor, rest: &[&str]) {
    let mut parts: Vec<&str> = rest.to_vec();
    let count = parts.last().and_then(|v| v.parse::<u32>().ok()).filter(|n| (1..=MAX_BATCH).contains(n));
    if count.is_some() {
        parts.pop();
    }
    let name = parts.join(" ").trim().to_string();
    if name.is_empty() {
        return warn(ic, format!("Usage: {}visual item <item name> [1-{MAX_BATCH}]", ic.cfg.command.prefix));
    }
    let Some(item) = ic.items.find(&name) else {
        return warn(ic, format!("Unknown item \"{name}\""));
    };
    spawn(ic, item, count.unwrap_or(1));
}

/// Puts `count` sprites of `item` in a ring around the player.
fn spawn(ic: &mut Interceptor, item: u32, count: u32) {
    let Some(pos) = ic.session.pos else {
        return warn(ic, "Move a little first so the proxy knows where you are");
    };
    let room = MAX_FAKES.saturating_sub(ic.fake_drops.fakes().len());
    if room == 0 {
        return warn(ic, "Too many local objects in this world; re-enter it");
    }
    let count = (count as usize).min(room);
    let mut placed = 0;
    for i in 0..count {
        let Some(uid) = ic.fake_drops.add_fake() else {
            warn(ic, "Object numbers of this world are unknown; re-enter the world");
            return;
        };
        let (dx, dy) = RING[i % RING.len()];
        let lap = (i / RING.len()) as f32 * 14.0;
        let drop = GameUpdatePacket {
            packet_type: GamePacketType::ItemChangeObject,
            net_id: NEW_OBJECT,
            value: item,
            vec_x: pos.0 + dx + lap.copysign(dx),
            vec_y: pos.1 + dy + lap.copysign(dy),
            float_var: 1.0,
            ..Default::default()
        };
        ic.emit(Effect::ToClient(Message::Game(drop).encode()).later(Duration::from_millis(60 * i as u64)));
        tracing::info!("local visual: {} as uid {uid}", ic.items.name(item));
        placed += 1;
    }
    if placed > 0 {
        say(ic, format!("`w{placed}x {}`` around you (only you see it)", ic.items.name(item)));
    }
}

/// Removes every local object.
fn clear(ic: &mut Interceptor) {
    let removed = super::fake_drop::clear_locals(ic);
    say(ic, format!("Local visuals removed ({removed})"));
}

/// `/visual title <text|off>`, `/visual item <name> [count]`, `/visual clear|off`.
pub fn visual(ic: &mut Interceptor, args: &[&str]) {
    match args.split_first() {
        Some((&"title", rest)) => title(ic, rest),
        Some((&"item", rest)) => items(ic, rest),
        Some((&"clear", _)) => clear(ic),
        Some((&"off", _)) => {
            super::name_ping::set_title(ic, None);
            let removed = super::fake_drop::clear_locals(ic);
            say(ic, format!("Local visuals off (title and {removed} object(s))"));
        }
        _ => say(
            ic,
            format!(
                "Usage: {0}visual title [text|off], {0}visual item <item name> [1-{MAX_BATCH}], {0}visual clear|off",
                ic.cfg.command.prefix
            ),
        ),
    }
}

/// Removal packet for one local object (shared with `/dlocal clear`).
pub fn gone(uid: u32) -> Effect {
    let pkt = GameUpdatePacket {
        packet_type: GamePacketType::ItemChangeObject,
        net_id: NOBODY,
        value: uid,
        ..Default::default()
    };
    Effect::ToClient(Message::Game(pkt).encode())
}
