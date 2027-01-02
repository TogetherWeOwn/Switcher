//! Host sharing, phone pairing allowlist, and peer loopback/tailnet transport.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const SHARING: &str = "remote.sharing_v1";
const PHONE: &str = "remote.phone_v1";
const FALLBACK_DELAY: Duration = Duration::from_secs(30);
const PEER_TIMEOUT: Duration = Duration::from_secs(2);
const PEER_MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessError {
    Disabled,
    InvalidCode,
    InvalidSnapshot,
    UnknownDevice,
    Pending,
    Denied,
    Revoked,
    Forbidden,
    Stale,
}

impl From<AccessError> for Error {
    fn from(e: AccessError) -> Self {
        if e == AccessError::InvalidSnapshot {
            return Self::new(500, "invalid remote registry");
        }
        Self::new(403, format!("access denied: {e:?}"))
    }
}

fn sha256(s: &str) -> [u8; 32] {
    Sha256::digest(s).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_digest(value: &str) -> std::result::Result<[u8; 32], AccessError> {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Network {
    Local,
    Tailnet,
}

fn requested_network(body: &Value) -> Result<Network> {
    match body.get("tailnet") {
        None | Some(Value::Bool(false)) => Ok(Network::Local),
        Some(Value::Bool(true)) => Ok(Network::Tailnet),
        _ => Err("expected a boolean".into()),
    }
}

fn no_host() -> Error {
    Error::new(409, "no paired host")
}

struct Pairing {
    digest: [u8; 32],
    expires: Duration,
    remaining: u8,
}

struct Device {
    id: String,
    name: String,
    revoked: bool,
}

#[derive(Default)]
struct SharingManager {
    enabled: bool,
    tailnet: bool,
    pairing: Option<Pairing>,
    devices: HashMap<[u8; 32], Device>,
}

impl SharingManager {
    fn to_json(&self) -> Value {
        let mut devices: Vec<_> = self
            .devices
            .iter()
            .map(|(digest, d)| {
                (
                    d.id.as_str(),
                    json!({
                        "token_sha256_hex": hex(digest),
                        "id": d.id,
                        "name": d.name,
                        "revoked": d.revoked,
                    }),
                )
            })
            .collect();
        devices.sort_unstable_by_key(|(id, _)| *id);
        json!({
            "enabled": self.enabled,
            "tailnet": self.tailnet,
            "devices": devices.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        })
    }

    fn from_json(value: &Value) -> std::result::Result<Self, AccessError> {
        let invalid = AccessError::InvalidSnapshot;
        let enabled = value["enabled"].as_bool().ok_or(invalid)?;
        let tailnet = value["tailnet"].as_bool().ok_or(invalid)?;
        if tailnet && !enabled {
            return Err(invalid);
        }
        let mut devices = HashMap::new();
        let mut ids = HashSet::new();
        for d in value["devices"].as_array().ok_or(invalid)? {
            let digest = parse_digest(d["token_sha256_hex"].as_str().ok_or(invalid)?)?;
            let id = d["id"].as_str().ok_or(invalid)?;
            let name = d["name"].as_str().ok_or(invalid)?;
            let revoked = d["revoked"].as_bool().ok_or(invalid)?;
            if id.is_empty() || !ids.insert(id.to_owned()) || devices.contains_key(&digest) {
                return Err(invalid);
            }
            devices.insert(
                digest,
                Device {
                    id: id.into(),
                    name: name.into(),
                    revoked,
                },
            );
        }
        Ok(Self {
            enabled,
            tailnet,
            pairing: None,
            devices,
        })
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pairing = None;
            self.tailnet = false;
        }
    }

    fn set_tailnet(&mut self, enabled: bool) -> Result<()> {
        if !self.enabled {
            return Err(AccessError::Disabled.into());
        }
        self.tailnet = enabled;
        Ok(())
    }

    fn discoverable(&self, network: Network) -> bool {
        self.enabled && (network == Network::Local || self.tailnet)
    }

    fn issue_code(&mut self, now: Duration) -> Result<String> {
        if !self.enabled {
            return Err(AccessError::Disabled.into());
        }
        let code = local_file::random_hex::<6>()?;
        self.pairing = Some(Pairing {
            digest: sha256(&code),
            expires: now.saturating_add(Duration::from_secs(300)),
            remaining: 5,
        });
        Ok(code)
    }

    fn pair(&mut self, network: Network, code: &str, name: &str, now: Duration) -> Result<String> {
        if !self.discoverable(network) {
            return Err(AccessError::Disabled.into());
        }
        let invite = self
            .pairing
            .as_mut()
            .filter(|p| p.expires > now && p.remaining > 0)
            .ok_or(AccessError::InvalidCode)?;
        invite.remaining -= 1;
        if invite.digest != sha256(code) {
            return Err(AccessError::InvalidCode.into());
        }
        let token = local_file::random_hex::<32>()?;
        let id = local_file::random_hex::<16>()?;
        self.devices.insert(
            sha256(&token),
            Device {
                id,
                name: name.into(),
                revoked: false,
            },
        );
        self.pairing = None;
        Ok(token)
    }

    fn revoke(&mut self, id: &str) -> Result<()> {
        self.devices
            .values_mut()
            .find(|d| d.id == id)
            .ok_or(AccessError::UnknownDevice)?
            .revoked = true;
        Ok(())
    }

    fn authorize(&self, network: Network, token: &str) -> std::result::Result<(), AccessError> {
        if !self.discoverable(network) {
            return Err(AccessError::Disabled);
        }
        let device = self
            .devices
            .get(&sha256(token))
            .ok_or(AccessError::UnknownDevice)?;
        if device.revoked {
            return Err(AccessError::Revoked);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Pending,
    Approved,
    Denied,
    Revoked,
}

impl SessionState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Revoked => "revoked",
        }
    }
}

struct PhoneSession {
    id: String,
    state: SessionState,
}

#[derive(Default)]
struct PhoneHandler {
    enabled: bool,
    sessions: HashMap<[u8; 32], PhoneSession>,
}

impl PhoneHandler {
    fn to_json(&self) -> Value {
        let mut sessions: Vec<_> = self
            .sessions
            .iter()
            .map(|(digest, s)| {
                (
                    s.id.as_str(),
                    json!({
                        "token_sha256_hex": hex(digest),
                        "id": s.id,
                        "state": s.state.as_str(),
                    }),
                )
            })
            .collect();
        sessions.sort_unstable_by_key(|(id, _)| *id);
        json!({
            "enabled": self.enabled,
            "sessions": sessions.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        })
    }

    fn from_json(value: &Value) -> std::result::Result<Self, AccessError> {
        let invalid = AccessError::InvalidSnapshot;
        let enabled = value["enabled"].as_bool().ok_or(invalid)?;
        let mut sessions = HashMap::new();
        let mut ids = HashSet::new();
        for s in value["sessions"].as_array().ok_or(invalid)? {
            let digest = parse_digest(s["token_sha256_hex"].as_str().ok_or(invalid)?)?;
            let id = s["id"].as_str().ok_or(invalid)?;
            let state = match s["state"].as_str() {
                Some("pending") => SessionState::Pending,
                Some("approved") => SessionState::Approved,
                Some("denied") => SessionState::Denied,
                Some("revoked") => SessionState::Revoked,
                _ => return Err(invalid),
            };
            if id.is_empty()
                || !ids.insert(id.to_owned())
                || sessions.contains_key(&digest)
                || (!enabled && state != SessionState::Revoked)
            {
                return Err(invalid);
            }
            sessions.insert(
                digest,
                PhoneSession {
                    id: id.into(),
                    state,
                },
            );
        }
        Ok(Self { enabled, sessions })
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            for s in self.sessions.values_mut() {
                s.state = SessionState::Revoked;
            }
        }
    }

    fn request_access(&mut self) -> Result<(String, String)> {
        if !self.enabled {
            return Err(AccessError::Disabled.into());
        }
        let token = local_file::random_hex::<32>()?;
        let id = local_file::random_hex::<16>()?;
        self.sessions.insert(
            sha256(&token),
            PhoneSession {
                id: id.clone(),
                state: SessionState::Pending,
            },
        );
        Ok((id, token))
    }

    fn decide(&mut self, id: &str, decision: SessionState) -> Result<()> {
        let session = self
            .sessions
            .values_mut()
            .find(|s| s.id == id)
            .ok_or(AccessError::UnknownDevice)?;
        match (session.state, decision) {
            (SessionState::Pending, SessionState::Approved | SessionState::Denied)
            | (_, SessionState::Revoked) => session.state = decision,
            _ => return Err(AccessError::Forbidden.into()),
        }
        Ok(())
    }

    fn check(&self, token: &str) -> std::result::Result<(), AccessError> {
        if !self.enabled {
            return Err(AccessError::Disabled);
        }
        match self
            .sessions
            .get(&sha256(token))
            .ok_or(AccessError::UnknownDevice)?
            .state
        {
            SessionState::Pending => Err(AccessError::Pending),
            SessionState::Approved => Ok(()),
            SessionState::Denied => Err(AccessError::Denied),
            SessionState::Revoked => Err(AccessError::Revoked),
        }
    }
}

/// Validates the closed 13-route phone allowlist and returns the targeted
/// AccountId (if any) plus whether this is `GET /api/state`.
fn parse_phone_route(
    method: &str,
    path: &str,
) -> std::result::Result<(bool, Option<AccountId>), AccessError> {
    match (method, path) {
        ("GET", "/api/state") => Ok((true, None)),
        (
            "GET",
            "/api/tokens"
            | "/api/system/apps"
            | "/api/system/fleet"
            | "/api/system/fleet/apps"
            | "/api/insights/limits",
        )
        | ("POST", "/api/usage/refresh" | "/api/tokens/refresh") => Ok((false, None)),
        _ => {
            let parts: Vec<_> = path
                .strip_prefix("/api/accounts/")
                .ok_or(AccessError::Forbidden)?
                .split('/')
                .collect();
            let raw = match (method, parts.as_slice()) {
                ("PATCH", [id])
                | ("POST", [id, "activate" | "refresh" | "use-reset" | "inactive"]) => *id,
                _ => return Err(AccessError::Forbidden),
            };
            if matches!(raw, "." | "..")
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            {
                return Err(AccessError::Forbidden);
            }
            let id = AccountId::new(raw).map_err(|_| AccessError::Forbidden)?;
            Ok((false, Some(id)))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Host,
    Unreachable { since: Duration },
    Fallback { successes: u8 },
    Local,
}

struct ClientState {
    mode: Mode,
    last_check: Option<Duration>,
}

impl ClientState {
    fn connected() -> Self {
        Self {
            mode: Mode::Host,
            last_check: None,
        }
    }

    fn health(&mut self, now: Duration, healthy: bool) {
        if self.last_check.is_some_and(|last| last >= now) {
            return;
        }
        self.last_check = Some(now);
        if let Mode::Unreachable { since } = self.mode {
            if now.saturating_sub(since) >= FALLBACK_DELAY {
                self.mode = Mode::Fallback { successes: 0 };
            }
        }
        self.mode = match (self.mode, healthy) {
            (Mode::Host, false) => Mode::Unreachable { since: now },
            (Mode::Unreachable { .. }, true) | (Mode::Fallback { successes: 1 }, true) => {
                Mode::Host
            }
            (Mode::Fallback { .. }, _) => Mode::Fallback {
                successes: u8::from(healthy),
            },
            (mode, _) => mode,
        };
    }
}

struct PeerClient {
    address: SocketAddr,
    prefix: &'static str,
    token: String,
}

fn tailnet_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => u32::from(ip) >> 22 == 0x6440_0000 >> 22, // 100.64.0.0/10
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn resolve_peer(address: &str, network: Network) -> Result<SocketAddr> {
    let bad = || {
        Error::new(
            400,
            "expected a loopback or authorized tailnet peer with a port",
        )
    };
    let (host, port) = address.rsplit_once(':').ok_or_else(bad)?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(bad)?;
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    if let Ok(addr) = address.parse::<SocketAddr>() {
        if addr.ip().is_loopback() || (network == Network::Tailnet && tailnet_ip(addr.ip())) {
            return Ok(addr);
        }
        return Err(bad());
    }
    if network != Network::Tailnet
        || host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return Err(bad());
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
        .map_err(|_| Error::new(503, "peer unavailable"))?;
    rx.recv_timeout(PEER_TIMEOUT)
        .map_err(|_| Error::new(503, "peer unavailable"))?
        .ok_or_else(bad)
}

impl PeerClient {
    fn pair(address: &str, network: Network, code: &str, name: &str) -> Result<Self> {
        let address = resolve_peer(address, network)?;
        if code.len() != 12 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AccessError::InvalidCode.into());
        }
        let body = json!({"code":code, "name":name, "tailnet":network == Network::Tailnet});
        let send = |prefix| peer_http(address, prefix, code, "/api/remote/host/pair", Some(&body));
        let (prefix, reply) = match send("") {
            Err(e) if e.status == 401 => {
                let prefix = match network {
                    Network::Local => "/phone/api/peer/local",
                    Network::Tailnet => "/phone/api/peer/tailnet",
                };
                (prefix, send(prefix)?)
            }
            result => ("", result?),
        };
        let token = reply["token"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| Error::new(502, "invalid peer response"))?;
        Ok(Self {
            address,
            prefix,
            token: token.into(),
        })
    }

    fn send(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        peer_http(self.address, self.prefix, &self.token, path, body)
    }
}

fn peer_http(
    address: SocketAddr,
    prefix: &str,
    bearer: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value> {
    let unavailable = || Error::new(503, "peer unavailable");
    let invalid = || Error::new(502, "invalid peer response");
    let mut socket =
        TcpStream::connect_timeout(&address, PEER_TIMEOUT).map_err(|_| unavailable())?;
    socket
        .set_write_timeout(Some(PEER_TIMEOUT))
        .map_err(|_| unavailable())?;
    let method = if body.is_some() { "POST" } else { "GET" };
    let payload = body.map(Value::to_string).unwrap_or_default();
    write!(
        socket,
        "{method} {prefix}{path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
         Authorization: Bearer {bearer}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    )
    .map_err(|_| unavailable())?;
    let deadline = Instant::now() + PEER_TIMEOUT;
    let mut response = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(unavailable)?;
        socket
            .set_read_timeout(Some(remaining))
            .map_err(|_| unavailable())?;
        let n = socket.read(&mut buf).map_err(|_| unavailable())?;
        if n == 0 {
            break;
        }
        if response.len() + n > PEER_MAX_RESPONSE {
            return Err(invalid());
        }
        response.extend_from_slice(&buf[..n]);
    }
    let end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(invalid)?;
    let headers = std::str::from_utf8(&response[..end]).map_err(|_| invalid())?;
    let body = &response[end + 4..];
    let mut lines = headers.split("\r\n");
    let status = lines
        .next()
        .and_then(|s| s.strip_prefix("HTTP/1.1 "))
        .and_then(|s| s.split_once(' '))
        .filter(|(s, r)| s.len() == 3 && !r.contains(char::is_control))
        .and_then(|(s, _)| s.parse::<u16>().ok())
        .filter(|s| (100..600).contains(s))
        .ok_or_else(invalid)?;
    let mut length = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or_else(invalid)?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.contains(['\r', '\n', '\0'])
            || key.eq_ignore_ascii_case("transfer-encoding")
        {
            return Err(invalid());
        }
        if key.eq_ignore_ascii_case("content-length") {
            let v = value.trim();
            if length.is_some() || !v.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            length = Some(v.parse::<usize>().map_err(|_| invalid())?);
        }
    }
    if length != Some(body.len()) {
        return Err(invalid());
    }
    if status != 200 {
        return Err(if (400..=599).contains(&status) {
            Error::new(status, "peer rejected request")
        } else {
            invalid()
        });
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    value.is_object().then_some(value).ok_or_else(invalid)
}

enum Target {
    Local(String, Network),
    Peer(PeerClient),
}

struct Connection {
    client: ClientState,
    target: Target,
}

pub(super) struct Remote {
    loaded: bool,
    start: Instant,
    host: SharingManager,
    client: Option<Connection>,
    phone: PhoneHandler,
}

impl Default for Remote {
    fn default() -> Self {
        Self {
            loaded: false,
            start: Instant::now(),
            host: SharingManager::default(),
            client: None,
            phone: PhoneHandler::default(),
        }
    }
}

impl Service {
    pub(super) fn phone_request(
        &mut self,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: Value,
    ) -> Result<Value> {
        self.ensure_remote_loaded()?;
        if let (Some(bearer), Some(target)) = (token, path.strip_prefix("/api/peer/")) {
            return self.peer_request(bearer, method, target, &body);
        }
        if let Some(t) = token {
            self.remote.phone.check(t)?;
        }
        let (is_state, account_id) = parse_phone_route(method, path)?;
        if let Some(id) = account_id {
            if !self
                .store
                .account_identities()?
                .iter()
                .any(|(_, i, _)| i == &id)
            {
                return Err(AccessError::Stale.into());
            }
        }
        let mut result = self.handle(method, path, &body)?;
        if is_state {
            if let Some(obj) = result.as_object_mut() {
                obj.remove("settings");
            }
        }
        Ok(result)
    }

    fn ensure_remote_loaded(&mut self) -> Result<()> {
        if self.remote.loaded {
            return Ok(());
        }
        let settings = self.store.get_settings()?;
        if settings.get("handed_back").is_some_and(|v| v == "true") {
            return Ok(());
        }
        let read = |key: &str| {
            settings
                .get(key)
                .map(|s| serde_json::from_str::<Value>(s).map_err(|_| AccessError::InvalidSnapshot))
                .transpose()
        };
        let host = match read(SHARING)? {
            Some(v) => SharingManager::from_json(&v)?,
            None => SharingManager::default(),
        };
        let phone = match read(PHONE)? {
            Some(v) => PhoneHandler::from_json(&v)?,
            None => PhoneHandler::default(),
        };
        self.remote.host = host;
        self.remote.phone = phone;
        self.remote.loaded = true;
        Ok(())
    }

    fn save_registry(&mut self, key: &str, snapshot: Value) -> Result<()> {
        if let Err(error) = self.store.set_setting(key, snapshot) {
            self.remote.loaded = false;
            return Err(error.into());
        }
        Ok(())
    }

    fn save_host(&mut self) -> Result<()> {
        self.save_registry(SHARING, self.remote.host.to_json())
    }

    fn pair_device(&mut self, body: &Value, network: Network) -> Result<String> {
        let name = body.get("name").map(string).transpose()?.unwrap_or("local");
        let token = self.remote.host.pair(
            network,
            string(&body["code"])?,
            name,
            self.remote.start.elapsed(),
        )?;
        self.save_host()?;
        Ok(token)
    }

    fn peer_request(
        &mut self,
        bearer: &str,
        method: &str,
        target: &str,
        body: &Value,
    ) -> Result<Value> {
        let (network, path) = if let Some(p) = target.strip_prefix("local/") {
            (Network::Local, p)
        } else if let Some(p) = target.strip_prefix("tailnet/") {
            (Network::Tailnet, p)
        } else {
            return Err(AccessError::Forbidden.into());
        };
        match (method, path) {
            ("POST", "api/remote/host/pair") => {
                if body["code"] != bearer || network != requested_network(body)? {
                    return Err(AccessError::Forbidden.into());
                }
                return self.handle(method, "/api/remote/host/pair", body);
            }
            ("GET", "api/remote" | "api/system/fleet")
            | ("GET" | "POST", "api/remote/host-update") => (),
            _ => return Err(AccessError::Forbidden.into()),
        }
        self.remote.host.authorize(network, bearer)?;
        match path {
            "api/remote" => Ok(json!({"enabled":true})),
            "api/system/fleet" => self.handle(method, "/api/system/fleet", &Value::Null),
            _ => self.handle(method, "/api/update", body),
        }
    }

    fn phone_admin(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        let phone = &mut self.remote.phone;
        let mut pending = None;
        match (method, path) {
            ("GET", []) => (),
            ("POST", ["access"]) if body["request"] == true => {
                pending = Some(phone.request_access()?);
            }
            ("POST", ["access"]) => phone.set_enabled(boolean(&body["enabled"])?),
            ("POST", ["approve"]) => phone.decide(string(&body["id"])?, SessionState::Approved)?,
            ("POST", ["deny"]) => phone.decide(string(&body["id"])?, SessionState::Denied)?,
            ("DELETE", ["devices", id]) => phone.decide(id, SessionState::Revoked)?,
            _ => return Err(missing()),
        }
        if method != "GET" {
            self.save_registry(PHONE, self.remote.phone.to_json())?;
        }
        if let Some((id, token)) = pending {
            return Ok(json!({"id":id,"token":token,"status":"pending"}));
        }
        let devices: Vec<_> = self
            .remote
            .phone
            .sessions
            .values()
            .map(|s| json!({"id":s.id,"state":s.state.as_str()}))
            .collect();
        Ok(json!({"enabled":self.remote.phone.enabled,"devices":devices}))
    }

    fn connect(&mut self, body: &Value) -> Result<()> {
        if self.remote.client.is_some() {
            confirmed(body)?;
        }
        let address = string(&body["address"])?;
        let network = requested_network(body)?;
        let target = match address {
            "local" | "localhost" | "127.0.0.1" => {
                Target::Local(self.pair_device(body, network)?, network)
            }
            _ => Target::Peer(PeerClient::pair(
                address,
                network,
                string(&body["code"])?,
                body.get("name").map(string).transpose()?.unwrap_or("peer"),
            )?),
        };
        self.remote.client = Some(Connection {
            client: ClientState::connected(),
            target,
        });
        Ok(())
    }

    fn paired(&mut self, method: &str, fleet: bool, body: &Value) -> Result<Value> {
        let connection = self.remote.client.as_ref().ok_or_else(no_host)?;
        if fleet && connection.client.mode != Mode::Host {
            return Err(Error::new(409, "not using the host"));
        }
        if method == "POST" {
            confirmed(body)?;
        }
        match &connection.target {
            Target::Peer(peer) if fleet => peer.send("/api/system/fleet", None),
            Target::Peer(peer) => {
                let body = (method == "POST").then(|| json!({"confirmed":true}));
                peer.send("/api/remote/host-update", body.as_ref())
            }
            Target::Local(token, network) => {
                self.remote.host.authorize(*network, token)?;
                let path = if fleet {
                    "/api/system/fleet"
                } else {
                    "/api/update"
                };
                self.handle(method, path, body)
            }
        }
    }

    pub(super) fn sharing(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        self.ensure_remote_loaded()?;
        if path[0] == "phone" {
            return self.phone_admin(method, &path[1..], body);
        }
        let r = &mut self.remote;
        let enabled = || boolean(&body["enabled"]);
        let mut probe = false;
        match (method, &path[1..]) {
            ("GET", []) => probe = true,
            ("POST", ["health-check"]) => {
                if r.client.is_none() {
                    return Err(no_host());
                }
                probe = true;
            }
            ("POST", ["host"]) => {
                r.host.set_enabled(enabled()?);
                self.save_host()?;
            }
            ("POST", ["host", "pairing"]) => {
                return Ok(json!({"code":r.host.issue_code(r.start.elapsed())?,"expires_in":300}))
            }
            ("POST", ["host", "pair"]) => {
                let token = self.pair_device(body, requested_network(body)?)?;
                return Ok(json!({"token":token}));
            }
            ("POST", ["host", "tailnet"] | ["tailnet"]) => {
                r.host.set_tailnet(enabled()?)?;
                self.save_host()?;
            }
            ("POST", ["tailnet", "remove"]) => {
                confirmed(body)?;
                r.host.set_tailnet(false)?;
                self.save_host()?;
            }
            ("DELETE", ["host", "devices", id]) => {
                r.host.revoke(id)?;
                self.save_host()?;
            }
            ("GET", ["discover"]) => {
                return Ok(
                    json!({"hosts":if r.host.discoverable(Network::Local){vec!["local"]}else{vec![]},"scope":"loopback"}),
                )
            }
            ("POST", ["connect"]) => self.connect(body)?,
            ("POST", ["disconnect"]) => r.client = None,
            ("POST", ["use-host"]) => {
                let client = &mut r.client.as_mut().ok_or_else(no_host)?.client;
                if enabled()? {
                    if client.mode == Mode::Local {
                        client.mode = Mode::Fallback { successes: 0 };
                    }
                    probe = true;
                } else {
                    client.mode = Mode::Local;
                }
            }
            ("GET" | "POST", ["host-update"]) => return self.paired(method, false, body),
            ("GET", ["fleet"]) => return self.paired(method, true, body),
            _ => return Err(missing()),
        }
        let r = &mut self.remote;
        let mut healthy = None;
        let mode = r.client.as_mut().map(|connection| {
            let check = match &connection.target {
                Target::Local(token, network) => Some(r.host.authorize(*network, token).is_ok()),
                Target::Peer(peer) if probe => Some(
                    peer.send("/api/remote", None)
                        .ok()
                        .and_then(|v| v["enabled"].as_bool())
                        .unwrap_or(false),
                ),
                _ => None,
            };
            if let Some(ok) = check {
                healthy = Some(ok);
                connection.client.health(r.start.elapsed(), ok);
            }
            format!("{:?}", connection.client.mode)
        });
        Ok(json!({
            "enabled": r.host.discoverable(Network::Local),
            "tailnet": r.host.discoverable(Network::Tailnet),
            "scope": "loopback",
            "mode": mode,
            "healthy": healthy,
            "devices": r.host.devices.values().map(|d| json!({"id":d.id,"name":d.name,"revoked":d.revoked})).collect::<Vec<_>>(),
        }))
    }

    pub(super) fn desktop(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        if self.desktop.is_none() {
            self.desktop = Some(desktop::Desktop::open(
                self.store.path().with_added_extension("desktop"),
            )?);
        }
        let desktop = self.desktop.as_mut().unwrap();
        if path == "/api/claude/sync" {
            desktop.sync(body)
        } else {
            desktop.handle(method, path, body)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, net::TcpListener, thread};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "switcher-peer-{}",
                local_file::random_hex::<12>().unwrap()
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn db(&self) -> PathBuf {
            self.0.join("state.db")
        }

        fn open(&self) -> Service {
            Service::new(StateStore::open(self.db()).unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn post(service: &mut Service, path: &str, body: Value) -> Value {
        service.handle("POST", path, &body).unwrap()
    }

    #[test]
    fn registries_survive_restart_without_bearers_or_invitations() {
        let fixture = Fixture::new();
        let mut service = fixture.open();
        let enable = json!({"enabled":true});
        post(&mut service, "/api/remote/host", enable.clone());
        post(&mut service, "/api/remote/tailnet", enable.clone());
        post(&mut service, "/api/phone/access", enable);
        let mut devices = Vec::new();
        for name in ["laptop", "desktop"] {
            let invite = post(&mut service, "/api/remote/host/pairing", json!({}));
            let device = post(
                &mut service,
                "/api/remote/host/pair",
                json!({"code":invite["code"],"name":name}),
            );
            devices.push(device["token"].as_str().unwrap().to_owned());
        }
        let id = service
            .remote
            .host
            .devices
            .values()
            .find(|d| d.name == "desktop")
            .unwrap()
            .id
            .clone();
        service
            .handle(
                "DELETE",
                &format!("/api/remote/host/devices/{id}"),
                &Value::Null,
            )
            .unwrap();
        let phone = post(&mut service, "/api/phone/access", json!({"request":true}));
        post(
            &mut service,
            "/api/phone/approve",
            json!({"id":phone["id"]}),
        );
        let invite = post(&mut service, "/api/remote/host/pairing", json!({}));
        let bearer = phone["token"].as_str().unwrap();
        let settings = service.store.get_settings().unwrap();
        for key in [SHARING, PHONE] {
            assert!(settings[key].contains("token_sha256_hex"));
        }
        for file in fs::read_dir(&fixture.0).unwrap() {
            let bytes = fs::read(file.unwrap().path()).unwrap();
            for secret in [
                bearer,
                &devices[0],
                &devices[1],
                invite["code"].as_str().unwrap(),
            ] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
            }
        }
        drop(service);

        let mut restarted = fixture.open();
        let state = restarted
            .phone_request(Some(bearer), "GET", "/api/state", Value::Null)
            .unwrap();
        assert!(state.get("settings").is_none());
        let status = restarted
            .handle("GET", "/api/remote", &Value::Null)
            .unwrap();
        assert_eq!(status["tailnet"], true);
        assert_eq!(status["devices"].as_array().unwrap().len(), 2);
        assert!(status["mode"].is_null());
        assert_eq!(
            restarted
                .remote
                .host
                .authorize(Network::Tailnet, &devices[0]),
            Ok(())
        );
        assert_eq!(
            restarted
                .remote
                .host
                .authorize(Network::Tailnet, &devices[1]),
            Err(AccessError::Revoked)
        );
        assert_eq!(
            restarted
                .handle("POST", "/api/remote/host/pair", &invite)
                .unwrap_err()
                .status,
            403
        );
        restarted
            .handle(
                "DELETE",
                &format!("/api/phone/devices/{}", phone["id"].as_str().unwrap()),
                &Value::Null,
            )
            .unwrap();
        drop(restarted);
        assert_eq!(
            fixture
                .open()
                .phone_request(Some(bearer), "GET", "/api/state", Value::Null)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn peer_and_phone_authorizations_remain_separate() {
        let fixture = Fixture::new();
        let mut service = fixture.open();
        post(&mut service, "/api/remote/host", json!({"enabled":true}));
        post(&mut service, "/api/phone/access", json!({"enabled":true}));
        let phone = post(&mut service, "/api/phone/access", json!({"request":true}));
        post(
            &mut service,
            "/api/phone/approve",
            json!({"id":phone["id"]}),
        );
        let invite = post(&mut service, "/api/remote/host/pairing", json!({}));
        let pair = |service: &mut Service| {
            service.phone_request(
                invite["code"].as_str(),
                "POST",
                "/api/peer/tailnet/api/remote/host/pair",
                json!({"code":invite["code"],"name":"peer","tailnet":true}),
            )
        };
        assert_eq!(pair(&mut service).unwrap_err().status, 403);
        post(&mut service, "/api/remote/tailnet", json!({"enabled":true}));
        let peer = pair(&mut service).unwrap();
        let peer_token = peer["token"].as_str();
        let status = "/api/peer/tailnet/api/remote";
        assert!(service
            .phone_request(peer_token, "GET", status, Value::Null)
            .is_ok());
        for (token, path) in [
            (phone["token"].as_str(), status),
            (peer_token, "/api/state"),
            (peer_token, "/api/peer/tailnet/api/settings"),
            (peer_token, "/api/peer/tailnet/api/remote/host/pairing"),
        ] {
            assert_eq!(
                service
                    .phone_request(token, "GET", path, Value::Null)
                    .unwrap_err()
                    .status,
                403
            );
        }
        post(
            &mut service,
            "/api/remote/tailnet",
            json!({"enabled":false}),
        );
        assert_eq!(
            service
                .phone_request(peer_token, "GET", status, Value::Null)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn malformed_registry_is_never_silently_overwritten() {
        let fixture = Fixture::new();
        let mut service = fixture.open();
        let bad = json!({"enabled":true,"sessions":[{
            "token_sha256_hex":"invalid","id":"device","state":"approved"
        }]});
        service.store.set_setting(PHONE, &bad).unwrap();
        assert_eq!(
            service
                .handle("POST", "/api/phone/access", &json!({"enabled":false}))
                .unwrap_err()
                .status,
            500
        );
        assert!(!service.remote.loaded);
        assert_eq!(
            service.store.get_settings().unwrap()[PHONE],
            bad.to_string()
        );
    }

    #[test]
    fn peer_connect_uses_live_host_for_health_fleet_and_revocation() {
        let host = Fixture::new();
        let local = Fixture::new();
        let mut client = local.open();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let start = |listener| {
            let db = host.db();
            let token = LocalToken::load_or_create(&db).unwrap();
            thread::spawn(move || {
                serve(listener, Service::new(StateStore::open(db).unwrap()), token).unwrap()
            })
        };
        let server = start(listener);
        let admin =
            |method, path: &str, body| request(addr, &host.db(), method, path, &body).unwrap();
        admin("POST", "/api/remote/host", json!({"enabled":true}));
        admin("PUT", "/api/system/device", json!({"name":"source"}));
        let code = admin("POST", "/api/remote/host/pairing", json!({}));
        let connect = json!({"address":format!("localhost:{}",addr.port()),"name":"client","code":code["code"]});
        let status = post(&mut client, "/api/remote/connect", connect.clone());
        assert_eq!(status["mode"], "Host");
        assert_eq!(status["enabled"], false);
        assert_eq!(
            client
                .handle(
                    "POST",
                    "/api/remote/connect",
                    &json!({
                        "address":connect["address"],"code":code["code"],"confirmed":true
                    })
                )
                .unwrap_err()
                .status,
            403
        );
        let get = |client: &mut Service, path| client.handle("GET", path, &Value::Null);
        assert_eq!(get(&mut client, "/api/remote").unwrap()["healthy"], true);
        assert_eq!(
            get(&mut client, "/api/remote/fleet").unwrap()["local"]["name"],
            "source"
        );
        assert!(get(&mut client, "/api/remote/host-update").unwrap()["version"].is_string());
        assert_eq!(
            post(
                &mut client,
                "/api/remote/use-host",
                json!({"enabled":false})
            )["mode"],
            "Local"
        );
        assert_eq!(
            get(&mut client, "/api/remote/fleet").unwrap_err().status,
            409
        );
        assert_eq!(
            post(&mut client, "/api/remote/use-host", json!({"enabled":true}))["mode"],
            "Fallback { successes: 1 }"
        );
        assert_eq!(
            post(&mut client, "/api/remote/health-check", json!({}))["mode"],
            "Host"
        );

        admin("POST", "/api/quit", json!({}));
        server.join().unwrap();
        assert_eq!(get(&mut client, "/api/remote").unwrap()["healthy"], false);
        client.remote.start -= FALLBACK_DELAY;
        assert_eq!(
            post(&mut client, "/api/remote/health-check", json!({}))["mode"],
            "Fallback { successes: 0 }"
        );
        let server = start(TcpListener::bind(addr).unwrap());
        assert_eq!(
            get(&mut client, "/api/remote").unwrap()["mode"],
            "Fallback { successes: 1 }"
        );
        assert_eq!(
            post(&mut client, "/api/remote/health-check", json!({}))["mode"],
            "Host"
        );

        let status = admin("GET", "/api/remote", Value::Null);
        let device = &status["devices"][0];
        assert_eq!(device["name"], "client");
        admin(
            "DELETE",
            &format!(
                "/api/remote/host/devices/{}",
                device["id"].as_str().unwrap()
            ),
            json!({}),
        );
        assert_eq!(
            get(&mut client, "/api/remote/fleet").unwrap_err().status,
            403
        );
        assert_eq!(
            post(&mut client, "/api/remote/health-check", json!({}))["healthy"],
            false
        );
        assert_eq!(
            get(&mut client, "/api/remote/host-update")
                .unwrap_err()
                .status,
            403
        );
        assert!(post(&mut client, "/api/remote/disconnect", json!({}))["mode"].is_null());
        admin("POST", "/api/quit", json!({}));
        server.join().unwrap();
    }
}
