//! Optional `ltoken` login.
//!
//! The normal Growtopia login is a text packet with `tankIDName` and
//! `tankIDPass`. When a token is configured, that packet is replaced with the
//! short token form the client itself uses for a saved login:
//!
//! ```text
//! protocol|225
//! ltoken|<base64 token>
//! platformID|0,1,1
//! adc|1
//! ```
//!
//! The token is a credential: it is never logged and `Debug` for the config
//! redacts it.

use crate::protocol::message::encode_text;
use crate::protocol::{MessageType, TextPacket};

use super::interceptor::{Interceptor, Verdict};

/// Returns a replacement for a password login, or `None` when this packet is
/// not a login / no token is configured.
pub fn rewrite(ic: &Interceptor, text: &str) -> Option<Verdict> {
    let token = ic.cfg.login.ltoken.trim();
    if token.is_empty() {
        return None;
    }
    let packet = TextPacket::parse(text);
    // Already a token login; leave it alone.
    if packet.get("ltoken").is_some() {
        return None;
    }
    if packet.get("tankIDName").is_none() && packet.get("tankIDPass").is_none() {
        return None;
    }

    let mut login = TextPacket::default();
    login.set("protocol", packet.get("protocol").unwrap_or("225"));
    login.set("ltoken", token);
    login.set("platformID", packet.get("platformID").unwrap_or("0,1,1"));
    login.set("adc", "1");
    tracing::info!("login: using the configured ltoken instead of GrowID/password");
    Some(Verdict::Replace(encode_text(MessageType::GenericText, &login.render())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Message;
    use std::sync::Arc;

    use super::super::Direction;

    fn interceptor(token: &str) -> Interceptor {
        let mut cfg = crate::config::Config::default();
        cfg.log.text = false;
        cfg.log.variant = false;
        cfg.login.ltoken = token.to_string();
        Interceptor::new(Arc::new(cfg))
    }

    fn login_text() -> &'static str {
        "tankIDName|Zephyr\n\
         tankIDPass|hunter2\n\
         requestedName|Zephyr\n\
         f|1\n\
         protocol|225\n\
         game_version|5.4\n\
         platformID|0,1,1\n\
         country|us\n\
         mac|02:00:00:00:00:01\n"
    }

    #[test]
    fn replaces_password_login_with_token() {
        let mut ic = interceptor("BASE64TOKEN");
        let input = encode_text(MessageType::GenericText, login_text());
        let data = match ic.handle(Direction::ToServer, &input) {
            Verdict::Replace(data) => data,
            other => panic!("expected Replace, got {other:?}"),
        };
        let Some(Message::Text { text, .. }) = Message::decode(&data) else {
            panic!("expected a text message");
        };
        let packet = TextPacket::parse(&text);
        assert_eq!(packet.get("protocol"), Some("225"));
        assert_eq!(packet.get("ltoken"), Some("BASE64TOKEN"));
        assert_eq!(packet.get("platformID"), Some("0,1,1"));
        assert_eq!(packet.get("adc"), Some("1"));
        assert!(packet.get("tankIDName").is_none());
        assert!(packet.get("tankIDPass").is_none());
    }

    #[test]
    fn leaves_a_token_login_alone() {
        let mut ic = interceptor("NEWTOKEN");
        let input = encode_text(MessageType::GenericText, "protocol|225\nltoken|OLDTOKEN\nplatformID|0,1,1\nadc|1\n");
        assert_eq!(ic.handle(Direction::ToServer, &input), Verdict::Forward);
    }

    #[test]
    fn ignores_normal_chat() {
        let mut ic = interceptor("TOKEN");
        let input = encode_text(MessageType::GenericText, "action|input\n|text|hello");
        assert_eq!(ic.handle(Direction::ToServer, &input), Verdict::Forward);
    }

    #[test]
    fn no_token_keeps_password_login() {
        let mut ic = interceptor("");
        let input = encode_text(MessageType::GenericText, login_text());
        assert_eq!(ic.handle(Direction::ToServer, &input), Verdict::Forward);
    }
}
