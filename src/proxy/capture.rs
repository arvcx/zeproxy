//! Opt-in, bounded, asynchronous packet capture. No login or redirect payloads.
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{Direction, commands::say, interceptor::Interceptor};
use crate::protocol::{GamePacketType, Message, MessageType, Variant, VariantList};
use serde_json::{Value, json};

const QUEUE: usize = 256;
const MAX_TEXT: usize = 256 * 1024;

#[derive(Default)]
pub struct Capture {
    sender: Option<SyncSender<String>>,
    worker: Option<JoinHandle<()>>,
    path: Option<PathBuf>,
    dropped: u64,
}

impl Capture {
    pub fn enabled(&self) -> bool {
        self.sender.is_some()
    }
    fn start(&mut self, dir: &Path) -> std::io::Result<PathBuf> {
        fs::create_dir_all(dir)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut attempt = 0u32;
        let (path, file) = loop {
            let path = dir.join(format!("capture-{stamp}-{attempt}.jsonl"));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (path, file),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                    attempt += 1
                }
                Err(e) => return Err(e),
            }
        };
        let (tx, rx) = mpsc::sync_channel::<String>(QUEUE);
        let saved_path = path.clone();
        let worker = thread::spawn(move || {
            let mut out = BufWriter::new(file);
            while let Ok(line) = rx.recv() {
                if let Err(e) = writeln!(out, "{line}").and_then(|_| out.flush()) {
                    tracing::error!("packet capture write failed: {e}");
                    return;
                }
            }
            tracing::info!("packet capture saved: {}", saved_path.display());
        });
        self.sender = Some(tx);
        self.worker = Some(worker);
        self.path = Some(path.clone());
        self.dropped = 0;
        Ok(path)
    }

    fn stop(&mut self) -> (Option<PathBuf>, u64) {
        self.sender = None;
        // The writer drains the bounded queue after the sender closes.
        self.worker.take();
        (self.path.take(), self.dropped)
    }

    pub fn observe(
        &mut self,
        direction: Direction,
        msg: &Message,
        data: &[u8],
        origin: &'static str,
    ) {
        if self.sender.is_none() {
            return;
        }
        let Some(mut event) = packet(direction, msg, data.len()) else {
            return;
        };
        // Exact wire bytes for small ordinary game packets; never include opaque
        // payloads or redirects, which can contain credentials.
        if let Message::Game(p) = msg {
            if p.extra.is_empty()
                && !matches!(
                    p.packet_type,
                    GamePacketType::AppCheckResponse
                        | GamePacketType::AppIntegrityFail
                        | GamePacketType::SendParental
                        | GamePacketType::Unknown(_)
                )
                && data.len() <= 1024
            {
                let mut hex = String::with_capacity(data.len() * 2);
                use std::fmt::Write as _;
                for byte in data {
                    let _ = write!(hex, "{byte:02x}");
                }
                event["wire_hex"] = json!(hex);
            }
        }
        event["origin"] = json!(origin);
        event["time_unix_ms"] = json!(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64
        );
        let Ok(line) = serde_json::to_string(&event) else {
            return;
        };
        match self.sender.as_ref().unwrap().try_send(line) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.dropped += 1,
            Err(TrySendError::Disconnected(_)) => {
                tracing::error!("packet capture stopped: writer unavailable");
                self.sender = None;
            }
        }
    }
}

fn packet(direction: Direction, msg: &Message, bytes: usize) -> Option<Value> {
    let dir = match direction {
        Direction::ToServer => "client_to_server",
        Direction::ToClient => "server_to_client",
    };
    match msg {
        Message::Text { kind, text } => {
            // Login and tracking text is not captured; only explicit client actions.
            if direction != Direction::ToServer
                || !matches!(kind, MessageType::GenericText | MessageType::GameMessage)
                || !text.starts_with("action|")
            {
                return None;
            }
            let lower = text.to_ascii_lowercase();
            if lower.starts_with("action|login")
                || ["tankidpass", "ltoken", "uuidtoken", "password", "token|"]
                    .iter()
                    .any(|s| lower.contains(s))
            {
                return None;
            }
            let content = if text.len() <= MAX_TEXT {
                Some(super::log::redact(text))
            } else {
                None
            };
            Some(
                json!({"direction":dir,"kind":"text","message_type":kind.as_u32(),"bytes":bytes,"text":content,"truncated":content.is_none()}),
            )
        }
        Message::Game(p) => {
            let mut event = json!({"direction":dir,"kind":"game","bytes":bytes,"packet_type":p.packet_type.as_u8(),"packet_name":format!("{:?}",p.packet_type),"net_id":p.net_id,"target_net_id":p.target_net_id,"flags":p.flags.bits(),"value":p.value,"object_type":p.object_type,"jump_count":p.jump_count,"animation_type":p.animation_type,"float_var":p.float_var,"x":p.vec_x,"y":p.vec_y,"velocity_x":p.vec_x2,"velocity_y":p.vec_y2,"rotation":p.particle_rotation,"tile_x":p.int_x,"tile_y":p.int_y,"extra_bytes":p.extra.len()});
            if p.packet_type == GamePacketType::CallFunction {
                let Some(vl) = VariantList::parse(&p.extra) else {
                    return Some(event);
                };
                let function = vl.function().unwrap_or("");
                if function == "OnSendToServer" {
                    return None;
                }
                event["function"] = json!(function);
                if matches!(
                    function,
                    "OnDialogRequest" | "OnConsoleMessage" | "OnTextOverlay" | "OnTalkBubble"
                ) {
                    let text_size: usize =
                        vl.0.iter().filter_map(Variant::as_str).map(str::len).sum();
                    if text_size > MAX_TEXT {
                        event["args_truncated"] = json!(true);
                        return Some(event);
                    }
                    let args: Vec<Value> =
                        vl.0.iter()
                            .map(|v| match v {
                                Variant::String(s) if s.len() <= MAX_TEXT => {
                                    json!(super::log::redact(s))
                                }
                                Variant::String(_) => json!(null),
                                Variant::Float(x) => json!(x),
                                Variant::Signed(x) => json!(x),
                                Variant::Unsigned(x) => json!(x),
                                Variant::Vec2(x, y) => json!([x, y]),
                                Variant::Vec3(x, y, z) => json!([x, y, z]),
                            })
                            .collect();
                    event["args"] = json!(args);
                }
            }
            Some(event)
        }
        Message::ServerHello => Some(json!({"direction":dir,"kind":"hello","bytes":bytes})),
        Message::Other { kind, .. } => {
            Some(json!({"direction":dir,"kind":"other","message_type":kind.as_u32(),"bytes":bytes}))
        }
    }
}

pub fn command(ic: &mut Interceptor, args: &[&str]) {
    match args.first().copied().unwrap_or("status") {
        "on" if ic.capture.sender.is_none() => match ic.capture.start(Path::new("captures")) {
            Ok(path) => say(ic, format!("Packet capture started: `{}``", path.display())),
            Err(e) => say(ic, format!("Could not start packet capture: {e}")),
        },
        "off" if ic.capture.path.is_some() => {
            let (path, dropped) = ic.capture.stop();
            say(
                ic,
                format!(
                    "Capture closing: {} (dropped: {dropped})",
                    path.unwrap_or_default().display()
                ),
            );
        }
        "status" | "on" | "off" => {
            let state = ic.capture.path.as_ref().map_or_else(
                || "off".into(),
                |p| {
                    format!(
                        "{}: {} (dropped: {})",
                        if ic.capture.enabled() {
                            "on"
                        } else {
                            "writer stopped"
                        },
                        p.display(),
                        ic.capture.dropped
                    )
                },
            );
            say(ic, format!("Packet capture: {state}"));
        }
        _ => say(ic, "Usage: /capture on|off|status"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{GameUpdatePacket, MessageType};

    #[test]
    fn captures_full_dialog_and_reply_but_excludes_login_and_redirect() {
        let dialog = "add_textbox|".to_owned() + &"x".repeat(2000) + "|\nend_dialog|surgery|||";
        let variants = VariantList::new(vec![
            Variant::String("OnDialogRequest".into()),
            Variant::String(dialog.clone()),
        ]);
        let game = Message::Game(GameUpdatePacket::call_function(-1, variants.serialize()));
        let event = packet(Direction::ToClient, &game, 42).unwrap();
        assert_eq!(event["args"][1], dialog);
        let reply = Message::Text {
            kind: MessageType::GenericText,
            text: "action|dialog_return\ndialog_name|surgery\nbuttonClicked|tool1260".into(),
        };
        assert_eq!(
            packet(Direction::ToServer, &reply, 10).unwrap()["text"],
            "action|dialog_return\ndialog_name|surgery\nbuttonClicked|tool1260"
        );
        let login = Message::Text {
            kind: MessageType::GenericText,
            text: "action|login\nltoken|secret".into(),
        };
        assert!(packet(Direction::ToServer, &login, 10).is_none());
        let redirect = VariantList::new(vec![
            Variant::String("OnSendToServer".into()),
            Variant::String("secret".into()),
        ]);
        assert!(
            packet(
                Direction::ToClient,
                &Message::Game(GameUpdatePacket::call_function(-1, redirect.serialize())),
                10
            )
            .is_none()
        );
    }

    #[test]
    fn writes_jsonl_without_replacing_an_earlier_capture() {
        let dir = std::env::temp_dir().join(format!(
            "zephyrproxy-capture-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut c = Capture::default();
        let first = c.start(&dir).unwrap();
        c.observe(
            Direction::ToClient,
            &Message::ServerHello,
            &[1, 0, 0, 0],
            "intercepted",
        );
        c.sender = None;
        c.worker.take().unwrap().join().unwrap();
        let value: Value =
            serde_json::from_str(fs::read_to_string(&first).unwrap().trim()).unwrap();
        assert_eq!(value["kind"], "hello");
        let second = c.start(&dir).unwrap();
        assert_ne!(first, second);
        c.sender = None;
        c.worker.take().unwrap().join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interceptor_records_surgery_dialog_and_client_reply() {
        let dir = std::env::temp_dir().join(format!(
            "zephyrproxy-flow-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut ic = Interceptor::new(std::sync::Arc::new(crate::config::Config::default()));
        let path = ic.capture.start(&dir).unwrap();
        let dialog = "add_textbox|Pulse: Strong|\nend_dialog|surgery|||";
        let call = VariantList::new(vec![
            Variant::String("OnDialogRequest".into()),
            Variant::String(dialog.into()),
        ]);
        let bytes = Message::Game(GameUpdatePacket::call_function(-1, call.serialize())).encode();
        ic.handle(Direction::ToClient, &bytes);
        let reply = Message::Text {
            kind: MessageType::GenericText,
            text: "action|dialog_return\ndialog_name|surgery\nbuttonClicked|tool1260".into(),
        }
        .encode();
        ic.handle(Direction::ToServer, &reply);
        ic.capture.sender = None;
        ic.capture.worker.take().unwrap().join().unwrap();
        let text = fs::read_to_string(path).unwrap();
        let events: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["args"][1], dialog);
        assert!(
            events[1]["text"]
                .as_str()
                .unwrap()
                .contains("buttonClicked|tool1260")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ordinary_binary_packet_keeps_exact_wire_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "zephyrproxy-wire-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut capture = Capture::default();
        let path = capture.start(&dir).unwrap();
        let message = Message::Game(GameUpdatePacket::default());
        let data = message.encode();
        capture.observe(Direction::ToServer, &message, &data, "intercepted");
        capture.sender = None;
        capture.worker.take().unwrap().join().unwrap();
        let event: Value = serde_json::from_str(fs::read_to_string(path).unwrap().trim()).unwrap();
        assert_eq!(event["wire_hex"].as_str().unwrap().len(), data.len() * 2);
        assert!(event["wire_hex"].as_str().unwrap().starts_with("04000000"));
        fs::remove_dir_all(dir).unwrap();
    }
}
