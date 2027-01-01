#![forbid(unsafe_code)]
//! Management operations for use behind an authenticated transport. A host
//! must validate origin, CSRF and network membership before dispatch.
pub mod hub;
pub mod phone;
pub mod sharing;

use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    Disabled,
    InvalidCode,
    InvalidSnapshot,
    UnknownDevice,
    Pending,
    Denied,
    Revoked,
    LocalOnly,
    Forbidden,
    Stale,
    EntropyUnavailable,
}
type Result<T> = std::result::Result<T, AccessError>;

fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|_| AccessError::EntropyUnavailable)?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_digest(value: &str) -> Result<[u8; 32]> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AccessError::InvalidSnapshot);
    }
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16)
            .map_err(|_| AccessError::InvalidSnapshot)?;
    }
    Ok(digest)
}

/// Management-only secret. Keep this on the paired client.
pub struct DeviceToken(String);

impl DeviceToken {
    pub fn from_wire(token: String) -> Self {
        Self(token)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    fn generate() -> Result<Self> {
        Ok(Self(random::<32>()?))
    }
    fn digest(&self) -> [u8; 32] {
        Sha256::digest(&self.0).into()
    }
}

pub use transport::{HostTransport, TransportError};

/// Switcher management only. No caller-supplied paths, headers, redirects or
/// arbitrary request bodies can cross this boundary.
mod transport {
    use super::{sharing::Network, DeviceToken};
    use serde_json::{json, Value};
    use std::io::{Read, Write};
    use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
    use std::time::{Duration, Instant};

    const TIMEOUT: Duration = Duration::from_secs(2);
    const MAX_RESPONSE: usize = 4 * 1024 * 1024;

    #[derive(Debug, PartialEq, Eq)]
    pub enum TransportError {
        InvalidAddress,
        InvalidCode,
        Unavailable,
        InvalidResponse,
        Status(u16),
    }
    use TransportError::*;
    type Result<T> = std::result::Result<T, TransportError>;

    pub struct HostTransport {
        address: SocketAddr,
        prefix: &'static str,
        token: DeviceToken,
    }

    fn tailnet_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ip) => u32::from(ip) >> 22 == 0x6440_0000 >> 22, // 100.64.0.0/10
            IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        }
    }

    // Pin one numeric destination at pairing. A hostname must resolve to a
    // tailnet address and is never resolved again with the device bearer.
    fn resolve(address: &str, network: Network) -> Result<SocketAddr> {
        let (host, port) = address.rsplit_once(':').ok_or(InvalidAddress)?;
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or(InvalidAddress)?;
        if host.eq_ignore_ascii_case("localhost") {
            return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
        }
        if let Ok(addr) = address.parse::<SocketAddr>() {
            if addr.ip().is_loopback() || (network == Network::Tailnet && tailnet_ip(addr.ip())) {
                return Ok(addr);
            }
            return Err(InvalidAddress);
        }
        if network != Network::Tailnet
            || host.is_empty()
            || host.len() > 253
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        {
            return Err(InvalidAddress);
        }
        let host = host.to_owned();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .spawn(move || {
                let addr = (host.as_str(), port)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut ips| ips.find(|a| tailnet_ip(a.ip())));
                let _ = tx.send(addr);
            })
            .map_err(|_| Unavailable)?;
        rx.recv_timeout(TIMEOUT)
            .map_err(|_| Unavailable)?
            .ok_or(InvalidAddress)
    }

    impl HostTransport {
        pub fn pair(address: &str, network: Network, code: &str, name: &str) -> Result<Self> {
            let address = resolve(address, network)?;
            if code.len() != 12 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(InvalidCode);
            }
            let body = json!({"code":code, "name":name, "tailnet":network == Network::Tailnet});
            let pair =
                |prefix| request(address, prefix, code, "/api/remote/host/pair", Some(&body));
            // The local control server reserves bare /api for administrators.
            // A 401 occurs before dispatch, so no invitation has been consumed.
            let (prefix, reply) = match pair("") {
                Err(Status(401)) => {
                    let prefix = match network {
                        Network::Local => "/phone/api/peer/local",
                        Network::Tailnet => "/phone/api/peer/tailnet",
                    };
                    (prefix, pair(prefix)?)
                }
                result => ("", result?),
            };
            let token = reply["token"]
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or(InvalidResponse)?;
            Ok(Self {
                address,
                prefix,
                token: DeviceToken::from_wire(token.into()),
            })
        }

        fn send(&self, path: &str, body: Option<&Value>) -> Result<Value> {
            request(self.address, self.prefix, self.token.as_str(), path, body)
        }

        pub fn health(&self) -> Result<bool> {
            self.send("/api/remote", None)?["enabled"]
                .as_bool()
                .ok_or(InvalidResponse)
        }

        pub fn fleet(&self) -> Result<Value> {
            self.send("/api/system/fleet", None)
        }

        /// A write is only issued after explicit confirmation by the caller.
        pub fn host_update(&self, confirmed: bool) -> Result<Value> {
            let body = confirmed.then(|| json!({"confirmed":true}));
            self.send("/api/remote/host-update", body.as_ref())
        }
    }

    fn request(
        address: SocketAddr,
        prefix: &str,
        bearer: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut socket = TcpStream::connect_timeout(&address, TIMEOUT).map_err(|_| Unavailable)?;
        socket
            .set_write_timeout(Some(TIMEOUT))
            .map_err(|_| Unavailable)?;
        let method = if body.is_some() { "POST" } else { "GET" };
        let body = body.map(Value::to_string).unwrap_or_default();
        let message = format!(
            "{method} {prefix}{path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
             Authorization: Bearer {bearer}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(message.as_bytes())
            .map_err(|_| Unavailable)?;

        let deadline = Instant::now() + TIMEOUT;
        let mut response = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Unavailable)?;
            socket
                .set_read_timeout(Some(remaining))
                .map_err(|_| Unavailable)?;
            let n = socket.read(&mut buffer).map_err(|_| Unavailable)?;
            if n == 0 {
                break;
            }
            if response.len() + n > MAX_RESPONSE {
                return Err(InvalidResponse);
            }
            response.extend_from_slice(&buffer[..n]);
        }
        parse(&response)
    }

    fn parse(response: &[u8]) -> Result<Value> {
        let end = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or(InvalidResponse)?;
        let headers = std::str::from_utf8(&response[..end]).map_err(|_| InvalidResponse)?;
        let body = &response[end + 4..];
        let mut lines = headers.split("\r\n");
        let status = lines
            .next()
            .and_then(|s| s.strip_prefix("HTTP/1.1 "))
            .and_then(|s| s.split_once(' '))
            .filter(|(s, reason)| s.len() == 3 && !reason.contains(char::is_control))
            .and_then(|(s, _)| s.parse::<u16>().ok())
            .filter(|s| (100..600).contains(s))
            .ok_or(InvalidResponse)?;
        let mut length = None;
        for line in lines {
            let (key, value) = line.split_once(':').ok_or(InvalidResponse)?;
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || value.contains(['\r', '\n', '\0'])
                || key.eq_ignore_ascii_case("transfer-encoding")
            {
                return Err(InvalidResponse);
            }
            if key.eq_ignore_ascii_case("content-length") {
                let value = value.trim();
                if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(InvalidResponse);
                }
                length = Some(value.parse::<usize>().map_err(|_| InvalidResponse)?);
            }
        }
        if length != Some(body.len()) {
            return Err(InvalidResponse);
        }
        if status != 200 {
            return Err(Status(status));
        }
        let value: Value = serde_json::from_slice(body).map_err(|_| InvalidResponse)?;
        if !value.is_object() {
            return Err(InvalidResponse);
        }
        Ok(value)
    }
}
