use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CONFIG_PATH: &str = "config.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub proxy: ProxyConfig,
    pub upstream: UpstreamConfig,
    pub login: LoginConfig,
    pub system: SystemConfig,
    pub log: LogConfig,
    pub command: CommandConfig,
    pub report: ReportConfig,
}

/// Growtopia token login. When `ltoken` is set, the client's normal
/// GrowID/password login is replaced with the short `protocol / ltoken /
/// platformID / adc` packet, so the account is authenticated by the token
/// instead of the password.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LoginConfig {
    /// Base64 token from the Growtopia login server (`ltoken|...`). Empty = off.
    pub ltoken: String,
}

impl Default for LoginConfig {
    fn default() -> Self {
        Self { ltoken: String::new() }
    }
}

impl std::fmt::Debug for LoginConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = if self.ltoken.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("LoginConfig").field("ltoken", &token).finish()
    }
}

/// Sharing with the web panel (`report.rs`). On by default; Settings turns it off.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReportConfig {
    pub enabled: bool,
    /// Panel address, e.g. `https://example.com/zephyr`; empty = the project's panel.
    pub url: String,
    pub vends: bool,
    pub spins: bool,
    pub errors: bool,
}

impl Default for ReportConfig {
    fn default() -> Self {
        Self { enabled: true, url: String::new(), vends: true, spins: true, errors: true }
    }
}

/// Existing panel endpoint (kept from the old project name).
pub const DEFAULT_REPORT_URL: &str = "https://gtproxy.xyz";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// Address the game client is pointed at (written into server_data / OnSendToServer).
    pub local_ip: String,
    /// HTTPS port for server_data.php. The game always uses 443.
    pub http_port: u16,
    /// UDP port of the ENet proxy server.
    pub enet_port: u16,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpstreamConfig {
    /// Hosts tried in order for server_data.php.
    pub server_data_hosts: Vec<String>,
    /// DNS server used to resolve the real Growtopia IPs (bypasses the hosts file).
    pub dns_server: String,
    /// Verify the real server's TLS certificate.
    pub verify_tls: bool,
    /// Optional SOCKS5 proxy for all upstream traffic.
    /// Examples: `socks5h://127.0.0.1:1080`, `socks5h://user:pass@host:1080`.
    /// `socks5h` lets the proxy resolve DNS, which also bypasses the hosts file.
    pub socks5: String,
    /// Also route Growtopia's ENet (UDP) traffic through the SOCKS5 proxy.
    /// Turn this off only for TCP-only proxies; gameplay would then go direct.
    pub socks5_udp: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemConfig {
    /// Add our entries to the Windows hosts file on start, remove them on exit.
    pub manage_hosts: bool,
    /// Directory holding the generated CA and server certificate.
    pub cert_dir: String,
    /// In-game settings saved by /autosave and /options.
    pub settings_path: String,
    /// Growtopia.exe; empty = %LOCALAPPDATA%\Growtopia\Growtopia.exe.
    pub game_path: String,
    /// Start the game when the window's Start button is pressed.
    pub launch_game: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    /// tracing filter, e.g. "info" or "zephyrproxy=debug".
    pub level: String,
    pub text: bool,
    pub game_packet: bool,
    pub variant: bool,
    /// Skip high-frequency noise (movement states, pings).
    pub skip_spam: bool,
    /// Mask tokens and device identifiers in logged login packets.
    pub redact_login: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandConfig {
    pub prefix: char,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            proxy: ProxyConfig::default(),
            upstream: UpstreamConfig::default(),
            login: LoginConfig::default(),
            system: SystemConfig::default(),
            log: LogConfig::default(),
            command: CommandConfig::default(),
            report: ReportConfig::default(),
        }
    }
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            local_ip: "127.0.0.1".into(),
            http_port: 443,
            enet_port: 17091,
        }
    }
}

impl std::fmt::Debug for UpstreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The SOCKS URL may contain a username and password.
        let proxy = if self.socks5.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("UpstreamConfig")
            .field("server_data_hosts", &self.server_data_hosts)
            .field("dns_server", &self.dns_server)
            .field("verify_tls", &self.verify_tls)
            .field("socks5", &proxy)
            .field("socks5_udp", &self.socks5_udp)
            .finish()
    }
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            server_data_hosts: vec!["www.growtopia1.com".into(), "www.growtopia2.com".into()],
            dns_server: "1.1.1.1:53".into(),
            verify_tls: true,
            socks5: String::new(),
            socks5_udp: true,
        }
    }
}

impl Default for SystemConfig {
    fn default() -> Self {
        Self {
            manage_hosts: true,
            cert_dir: "certs".into(),
            settings_path: "settings.json".into(),
            game_path: String::new(),
            launch_game: true,
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".into(),
            text: true,
            game_packet: false,
            variant: true,
            skip_spam: true,
            redact_login: true,
        }
    }
}

impl Default for CommandConfig {
    fn default() -> Self {
        Self { prefix: '/' }
    }
}

impl Config {
    /// Loads `config.toml`, writing the defaults first if it does not exist.
    pub fn load_or_create() -> Result<Self> {
        let path = Path::new(CONFIG_PATH);
        if !path.exists() {
            let cfg = Config::default();
            std::fs::write(path, toml::to_string_pretty(&cfg)?)
                .with_context(|| format!("failed to write {CONFIG_PATH}"))?;
            return Ok(cfg);
        }
        let raw = std::fs::read_to_string(path).with_context(|| format!("failed to read {CONFIG_PATH}"))?;
        toml::from_str(&raw).with_context(|| format!("invalid {CONFIG_PATH}"))
    }

    /// Reads the file as it is on disk right now, changes only the upstream
    /// proxy keys and writes it back. The text is patched line by line so
    /// comments and every other setting stay exactly as they were.
    pub fn set_upstream_proxy(socks5: Option<&str>, udp: Option<bool>) -> Result<Self> {
        let raw = if Path::new(CONFIG_PATH).exists() {
            std::fs::read_to_string(CONFIG_PATH).with_context(|| format!("failed to read {CONFIG_PATH}"))?
        } else {
            toml::to_string_pretty(&Config::default())?
        };
        let mut out = String::with_capacity(raw.len() + 64);
        let mut section = String::new();
        let (mut set_socks, mut set_udp) = (socks5.is_none(), udp.is_none());
        for line in raw.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed.trim_matches(['[', ']']).trim().to_string();
            }
            if section == "upstream" {
                if let Some((key, _)) = trimmed.split_once('=') {
                    match key.trim() {
                        "socks5" if !set_socks => {
                            out.push_str(&format!("socks5 = \"{}\"\n", escape(socks5.unwrap_or_default())));
                            set_socks = true;
                            continue;
                        }
                        "socks5_udp" if !set_udp => {
                            out.push_str(&format!("socks5_udp = {}\n", udp.unwrap_or(true)));
                            set_udp = true;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            out.push_str(line);
            out.push('\n');
        }
        std::fs::write(CONFIG_PATH, out).with_context(|| format!("failed to write {CONFIG_PATH}"))?;
        Self::load_or_create()
    }
}

/// TOML basic-string escape for the proxy URL.
fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod patch_tests {
    use super::escape;

    #[test]
    fn a_proxy_url_survives_a_toml_round_trip() {
        assert_eq!(escape("socks5h://user:p\"ss@host:1080"), "socks5h://user:p\\\"ss@host:1080");
        assert_eq!(escape("socks5h://host:1080"), "socks5h://host:1080");
    }
}
