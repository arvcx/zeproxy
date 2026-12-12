//! Optional SOCKS5 upstream for ENet UDP.
//!
//! Growtopia's gameplay transport is UDP, so a SOCKS5 proxy only helps if it
//! supports `UDP ASSOCIATE` (RFC 1928). This module implements
//! [`rusty_enet::Socket`] directly: ENet still sends and receives normal
//! datagrams, and we wrap/unwrap the small SOCKS5 UDP header around each one.
//! The HTTPS `server_data.php` request uses reqwest's own SOCKS5 support.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use anyhow::{Context, bail};
use rusty_enet as enet;

use crate::config::Config;

/// Parsed `socks5://` or `socks5h://` URL.
#[derive(Clone, PartialEq, Eq)]
pub struct Socks5Proxy {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl std::fmt::Debug for Socks5Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Socks5Proxy")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username.as_ref().map(|_| "<redacted>"))
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Socks5Proxy {
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            bail!("empty SOCKS5 proxy URL");
        }
        // Provider format `host:port:user:pass` (proxy.growtechcentral.com and
        // friends) uses colons instead of a URL, so it is parsed before the URL
        // path. A password may itself contain colons; splitn keeps them.
        if !raw.contains("://") {
            let parts: Vec<&str> = raw.splitn(4, ':').collect();
            if parts.len() >= 3 {
                if let Ok(port) = parts[1].parse::<u16>() {
                    let host = parts[0].trim();
                    if host.is_empty() {
                        bail!("SOCKS5 proxy has no host: {raw}");
                    }
                    let username = (!parts[2].is_empty()).then(|| parts[2].to_string());
                    let password = parts.get(3).filter(|p| !p.is_empty()).map(|p| p.to_string());
                    return Ok(Self { host: host.to_string(), port, username, password });
                }
            }
        }
        let with_scheme = if raw.contains("://") { raw.to_string() } else { format!("socks5h://{raw}") };
        let url = url::Url::parse(&with_scheme).with_context(|| format!("invalid SOCKS5 proxy URL: {raw}"))?;
        if url.scheme() != "socks5" && url.scheme() != "socks5h" {
            bail!("SOCKS5 proxy must use socks5:// or socks5h://, got {}", url.scheme());
        }
        let host = url.host_str().context("SOCKS5 proxy URL has no host")?.to_string();
        let port = url.port().unwrap_or(1080);
        let username = (!url.username().is_empty()).then(|| percent_decode(url.username()));
        let password = url.password().map(percent_decode);
        Ok(Self { host, port, username, password })
    }

    /// URL for reqwest. `socks5h` is forced so the proxy resolves the host
    /// name; plain `socks5` would resolve locally and hit our own hosts file.
    pub fn http_url(&self) -> String {
        let auth = match (&self.username, &self.password) {
            (Some(u), Some(p)) => format!("{}:{}@", percent_encode(u), percent_encode(p)),
            (Some(u), None) => format!("{}@", percent_encode(u)),
            _ => String::new(),
        };
        format!("socks5h://{auth}{}:{}", self.host, self.port)
    }

    fn resolve(&self) -> anyhow::Result<SocketAddr> {
        (self.host.as_str(), self.port)
            .to_socket_addrs()
            .with_context(|| format!("cannot resolve SOCKS5 proxy {}:{}", self.host, self.port))?
            .next()
            .with_context(|| format!("SOCKS5 proxy {}:{} has no address", self.host, self.port))
    }
}

/// Full check of the two things gameplay needs: a SOCKS5 handshake and a UDP
/// association that actually forwards datagrams. It sends a DNS query for
/// `1.1.1.1` through the relay and waits for the answer, so a proxy that
/// accepts `UDP ASSOCIATE` but drops packets is reported as broken. Returns
/// the relay address. Blocking, so call it from a worker thread.
pub fn probe(proxy: &Socks5Proxy) -> anyhow::Result<SocketAddr> {
    let mut socket = Socks5UdpSocket::connect(proxy)?;
    let relay = socket.relay;
    let dns: SocketAddr = "1.1.1.1:53".parse().expect("valid DNS address");
    let query = dns_query(0x5A_5A);
    socket.send(dns, &query).context("cannot send through the SOCKS5 relay")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut buffer = [0u8; enet::MTU_MAX];
    while std::time::Instant::now() < deadline {
        match socket.receive(&mut buffer)? {
            Some((_, enet::PacketReceived::Complete(n))) if n >= 2 && buffer[..2] == query[..2] => return Ok(relay),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    bail!(
        "the SOCKS5 proxy accepted UDP ASSOCIATE ({relay}) but returned no datagram: it does not tunnel UDP, so gameplay would still leak the home IP"
    )
}

/// A minimal standard DNS query for `example.com A IN`, for the UDP probe.
fn dns_query(id: u16) -> Vec<u8> {
    let mut q = Vec::with_capacity(29);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // standard query, recursion desired
    q.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // one question, no records
    for label in ["example", "com"] {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0); // root label
    q.extend_from_slice(&[0, 1, 0, 1]); // type A, class IN
    q
}

/// The upstream UDP transport: direct, or encapsulated in SOCKS5.
pub enum UpstreamSocket {
    Direct(UdpSocket),
    Socks5(Socks5UdpSocket),
}

impl UpstreamSocket {
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        let raw = cfg.upstream.socks5.trim();
        if raw.is_empty() {
            tracing::info!("upstream is DIRECT: no SOCKS5 configured, gameplay UDP leaves from this machine's IP");
            return Ok(Self::Direct(UdpSocket::bind("0.0.0.0:0").context("cannot bind upstream UDP socket")?));
        }
        if !cfg.upstream.socks5_udp {
            tracing::warn!("SOCKS5 is configured but upstream.socks5_udp = false: gameplay UDP goes direct");
            return Ok(Self::Direct(UdpSocket::bind("0.0.0.0:0").context("cannot bind upstream UDP socket")?));
        }
        let proxy = Socks5Proxy::parse(raw)?;
        tracing::info!("routing Growtopia UDP through SOCKS5 {}:{}", proxy.host, proxy.port);
        Ok(Self::Socks5(Socks5UdpSocket::connect(&proxy)?))
    }
}

impl enet::Socket for UpstreamSocket {
    type Address = SocketAddr;
    type Error = io::Error;

    fn init(&mut self, options: enet::SocketOptions) -> std::result::Result<(), Self::Error> {
        match self {
            Self::Direct(socket) => <UdpSocket as enet::Socket>::init(socket, options),
            Self::Socks5(socket) => socket.udp.set_nonblocking(true),
        }
    }

    fn send(&mut self, address: SocketAddr, buffer: &[u8]) -> std::result::Result<usize, Self::Error> {
        match self {
            Self::Direct(socket) => <UdpSocket as enet::Socket>::send(socket, address, buffer),
            Self::Socks5(socket) => socket.send(address, buffer),
        }
    }

    fn receive(
        &mut self,
        buffer: &mut [u8; enet::MTU_MAX],
    ) -> std::result::Result<Option<(SocketAddr, enet::PacketReceived)>, Self::Error> {
        match self {
            Self::Direct(socket) => <UdpSocket as enet::Socket>::receive(socket, buffer),
            Self::Socks5(socket) => socket.receive(buffer),
        }
    }

    fn address(&self) -> SocketAddr {
        match self {
            Self::Direct(socket) => <UdpSocket as enet::Socket>::address(socket),
            Self::Socks5(socket) => socket.udp.local_addr().unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0))),
        }
    }
}

/// A UDP socket whose datagrams travel through a SOCKS5 relay.
pub struct Socks5UdpSocket {
    udp: UdpSocket,
    relay: SocketAddr,
    /// Kept open for as long as the UDP association must live.
    _control: TcpStream,
    /// The relay normally echoes the IP we sent. If it answers with a domain
    /// name, this is the address ENet is waiting for.
    last_target: Option<SocketAddr>,
}

impl Socks5UdpSocket {
    fn connect(proxy: &Socks5Proxy) -> anyhow::Result<Self> {
        let proxy_addr = proxy.resolve()?;
        let mut control = TcpStream::connect_timeout(&proxy_addr, Duration::from_secs(10))
            .with_context(|| format!("cannot connect to SOCKS5 proxy {proxy_addr}"))?;
        control.set_nodelay(true)?;
        control.set_read_timeout(Some(Duration::from_secs(10)))?;
        control.set_write_timeout(Some(Duration::from_secs(10)))?;
        negotiate(&mut control, proxy)?;
        let relay = udp_associate(&mut control)?;
        // The association is tied to this TCP connection; no read timeout now.
        control.set_read_timeout(None)?;
        control.set_write_timeout(None)?;

        let bind = if relay.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
        let udp = UdpSocket::bind(bind).with_context(|| format!("cannot bind UDP socket for SOCKS5 relay {relay}"))?;
        tracing::info!("SOCKS5 UDP relay {relay} (gameplay UDP goes through it)");
        Ok(Self { udp, relay, _control: control, last_target: None })
    }

    fn send(&mut self, address: SocketAddr, buffer: &[u8]) -> io::Result<usize> {
        self.last_target = Some(address);
        let mut packet = Vec::with_capacity(4 + 16 + 2 + buffer.len());
        // RSV (2 bytes) and FRAG (1 byte, always 0: we do not fragment).
        packet.extend_from_slice(&[0, 0, 0]);
        match address {
            SocketAddr::V4(a) => {
                packet.push(1);
                packet.extend_from_slice(&a.ip().octets());
            }
            SocketAddr::V6(a) => {
                packet.push(4);
                packet.extend_from_slice(&a.ip().octets());
            }
        }
        packet.extend_from_slice(&address.port().to_be_bytes());
        packet.extend_from_slice(buffer);

        match self.udp.send_to(&packet, self.relay) {
            Ok(_) => Ok(buffer.len()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e),
        }
    }

    fn receive(
        &mut self,
        buffer: &mut [u8; enet::MTU_MAX],
    ) -> io::Result<Option<(SocketAddr, enet::PacketReceived)>> {
        // The SOCKS5 header can be up to 22 bytes (IPv6), so receive into a
        // slightly larger buffer than ENet's maximum packet size.
        let mut packet = [0u8; enet::MTU_MAX + 32];
        loop {
            match self.udp.recv_from(&mut packet) {
                Ok((n, _)) => {
                    let Some((address, payload)) = self.decode(&packet[..n]) else { continue };
                    if payload.len() > buffer.len() {
                        return Ok(Some((address, enet::PacketReceived::Partial)));
                    }
                    buffer[..payload.len()].copy_from_slice(payload);
                    return Ok(Some((address, enet::PacketReceived::Complete(payload.len()))));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                // Windows reports ICMP errors from an earlier send here. It
                // carries no data and the socket keeps working.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }

    fn decode<'a>(&self, packet: &'a [u8]) -> Option<(SocketAddr, &'a [u8])> {
        // RSV, RSV, FRAG. Fragmented datagrams are not used by ENet.
        if packet.len() < 4 || packet[..3] != [0, 0, 0] {
            return None;
        }
        let mut pos = 3;
        let atyp = *packet.get(pos)?;
        pos += 1;
        let ip = match atyp {
            1 => {
                let bytes = packet.get(pos..pos + 4)?;
                pos += 4;
                IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?))
            }
            4 => {
                let bytes = packet.get(pos..pos + 16)?;
                pos += 16;
                IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).ok()?))
            }
            3 => {
                let len = *packet.get(pos)? as usize;
                pos += 1 + len;
                // A relay that answers with a domain name is unusual. Use the
                // target we last sent to instead of doing blocking DNS here.
                self.last_target?.ip()
            }
            _ => return None,
        };
        let port = u16::from_be_bytes(packet.get(pos..pos + 2)?.try_into().ok()?);
        pos += 2;
        Some((SocketAddr::new(ip, port), packet.get(pos..)?))
    }
}

fn negotiate(stream: &mut TcpStream, proxy: &Socks5Proxy) -> anyhow::Result<()> {
    let methods: &[u8] = if proxy.username.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] };
    stream.write_all(methods)?;
    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply)?;
    if reply[0] != 5 {
        bail!("SOCKS5 proxy returned version {}", reply[0]);
    }
    match reply[1] {
        0 => Ok(()),
        2 => {
            let user = proxy
                .username
                .as_deref()
                .context("SOCKS5 proxy asked for a username but none was configured")?;
            let pass = proxy.password.as_deref().unwrap_or("");
            if user.len() > 255 || pass.len() > 255 {
                bail!("SOCKS5 username or password is longer than 255 bytes");
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(1);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            stream.write_all(&auth)?;
            let mut status = [0u8; 2];
            stream.read_exact(&mut status)?;
            if status[1] != 0 {
                bail!("SOCKS5 authentication failed (status {})", status[1]);
            }
            Ok(())
        }
        0xFF => bail!("SOCKS5 proxy accepts none of the offered authentication methods"),
        method => bail!("SOCKS5 proxy selected unsupported authentication method {method}"),
    }
}

fn udp_associate(stream: &mut TcpStream) -> anyhow::Result<SocketAddr> {
    // VER=5, CMD=UDP ASSOCIATE, RSV=0, ATYP=IPv4, 0.0.0.0:0 (any target).
    stream.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])?;
    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    if head[0] != 5 {
        bail!("SOCKS5 proxy returned version {}", head[0]);
    }
    if head[1] != 0 {
        bail!("SOCKS5 UDP ASSOCIATE failed (reply {})", head[1]);
    }
    let ip = match head[3] {
        1 => {
            let mut bytes = [0u8; 4];
            stream.read_exact(&mut bytes)?;
            IpAddr::V4(Ipv4Addr::from(bytes))
        }
        4 => {
            let mut bytes = [0u8; 16];
            stream.read_exact(&mut bytes)?;
            IpAddr::V6(Ipv6Addr::from(bytes))
        }
        3 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len)?;
            let mut name = vec![0u8; len[0] as usize];
            stream.read_exact(&mut name)?;
            let name = String::from_utf8(name).context("SOCKS5 relay hostname is not UTF-8")?;
            (name.as_str(), 0)
                .to_socket_addrs()?
                .next()
                .context("cannot resolve the SOCKS5 relay hostname")?
                .ip()
        }
        atyp => bail!("SOCKS5 proxy returned unknown address type {atyp}"),
    };
    let mut port = [0u8; 2];
    stream.read_exact(&mut port)?;
    let port = u16::from_be_bytes(port);
    let peer = stream.peer_addr()?;
    // Some proxies return 0.0.0.0:0 and expect the TCP peer address.
    let ip = if ip.is_unspecified() { peer.ip() } else { ip };
    let port = if port == 0 { peer.port() } else { port };
    Ok(SocketAddr::new(ip, port))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(high * 16 + low);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn parses_proxy_urls() {
        let p = Socks5Proxy::parse("socks5://127.0.0.1:1080").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("127.0.0.1", 1080));
        assert!(p.username.is_none());

        let p = Socks5Proxy::parse("socks5h://user:p%40ss@example.com").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("example.com", 1080));
        assert_eq!(p.username.as_deref(), Some("user"));
        assert_eq!(p.password.as_deref(), Some("p@ss"));
        assert_eq!(p.http_url(), "socks5h://user:p%40ss@example.com:1080");

        assert!(Socks5Proxy::parse("http://127.0.0.1:8080").is_err());
    }

    #[test]
    fn parses_provider_host_port_user_pass() {
        let p = Socks5Proxy::parse("proxy.growtechcentral.com:10012:543022a9b6f076b3ea93__cr.us:f82dfea558c70e53").unwrap();
        assert_eq!(p.host, "proxy.growtechcentral.com");
        assert_eq!(p.port, 10012);
        assert_eq!(p.username.as_deref(), Some("543022a9b6f076b3ea93__cr.us"));
        assert_eq!(p.password.as_deref(), Some("f82dfea558c70e53"));
        assert_eq!(p.http_url(), "socks5h://543022a9b6f076b3ea93__cr.us:f82dfea558c70e53@proxy.growtechcentral.com:10012");

        // A password with colons stays whole.
        let p = Socks5Proxy::parse("h:1:u:p:a:s:s").unwrap();
        assert_eq!(p.password.as_deref(), Some("p:a:s:s"));

        // A bare host:port is still valid, with no auth.
        let p = Socks5Proxy::parse("127.0.0.1:1080").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("127.0.0.1", 1080));
        assert!(p.username.is_none());
    }

    #[test]
    fn udp_round_trip_through_a_fake_socks5_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let relay = UdpSocket::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay.local_addr().unwrap();
        let target = UdpSocket::bind("127.0.0.1:0").unwrap();
        let target_addr = target.local_addr().unwrap();

        let (ready_tx, ready_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            // VER, NMETHODS=1, METHOD=0 (no authentication).
            let mut methods = [0u8; 3];
            tcp.read_exact(&mut methods).unwrap();
            assert_eq!(methods, [5, 1, 0]);
            tcp.write_all(&[5, 0]).unwrap();

            let mut request = [0u8; 10];
            tcp.read_exact(&mut request).unwrap();
            assert_eq!(request, [5, 3, 0, 1, 0, 0, 0, 0, 0, 0]);

            let mut reply = vec![5, 0, 0, 1];
            match relay_addr {
                SocketAddr::V4(a) => reply.extend_from_slice(&a.ip().octets()),
                SocketAddr::V6(a) => {
                    reply[3] = 4;
                    reply.extend_from_slice(&a.ip().octets());
                }
            }
            reply.extend_from_slice(&relay_addr.port().to_be_bytes());
            tcp.write_all(&reply).unwrap();
            ready_tx.send(()).unwrap();

            let mut buffer = [0u8; 2048];
            let (n, from) = relay.recv_from(&mut buffer).unwrap();
            let (destination, payload) = parse_udp(&buffer[..n]);
            target.send_to(payload, destination).unwrap();

            let (n, _) = target.recv_from(&mut buffer).unwrap();
            let answer = encode_udp(target_addr, &buffer[..n]);
            relay.send_to(&answer, from).unwrap();

            // Keep the control connection open until the client drops it.
            let mut sink = [0u8; 1];
            let _ = tcp.read(&mut sink);
            let _ = answer.len();
        });

        let proxy = Socks5Proxy::parse(&format!("socks5://{proxy_addr}")).unwrap();
        let mut socket = Socks5UdpSocket::connect(&proxy).unwrap();
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let payload = b"zephyr";
        socket.send(target_addr, payload).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut buffer = [0u8; enet::MTU_MAX];
        loop {
            if let Some((address, packet)) = socket.receive(&mut buffer).unwrap() {
                assert_eq!(address, target_addr);
                match packet {
                    enet::PacketReceived::Complete(n) => assert_eq!(&buffer[..n], payload),
                    enet::PacketReceived::Partial => panic!("unexpected partial packet"),
                }
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for the SOCKS5 UDP reply");
            std::thread::sleep(Duration::from_millis(5));
        }

        drop(socket);
        server.join().unwrap();
    }

    fn parse_udp(packet: &[u8]) -> (SocketAddr, &[u8]) {
        assert_eq!(&packet[..3], &[0, 0, 0]);
        let mut pos = 3;
        let ip = match packet[pos] {
            1 => {
                pos += 1;
                let bytes: [u8; 4] = packet[pos..pos + 4].try_into().unwrap();
                pos += 4;
                IpAddr::V4(Ipv4Addr::from(bytes))
            }
            4 => {
                pos += 1;
                let bytes: [u8; 16] = packet[pos..pos + 16].try_into().unwrap();
                pos += 16;
                IpAddr::V6(Ipv6Addr::from(bytes))
            }
            atyp => panic!("unexpected address type {atyp}"),
        };
        let port = u16::from_be_bytes(packet[pos..pos + 2].try_into().unwrap());
        pos += 2;
        (SocketAddr::new(ip, port), &packet[pos..])
    }

    fn encode_udp(address: SocketAddr, payload: &[u8]) -> Vec<u8> {
        let mut packet = vec![0, 0, 0];
        match address {
            SocketAddr::V4(a) => {
                packet.push(1);
                packet.extend_from_slice(&a.ip().octets());
            }
            SocketAddr::V6(a) => {
                packet.push(4);
                packet.extend_from_slice(&a.ip().octets());
            }
        }
        packet.extend_from_slice(&address.port().to_be_bytes());
        packet.extend_from_slice(payload);
        packet
    }
}
