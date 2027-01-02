use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

const SHARING: &str = "remote.sharing_v1";
const PHONE: &str = "remote.phone_v1";
const FALLBACK_DELAY: Duration = Duration::from_secs(30);
const PEER_TIMEOUT: Duration = Duration::from_secs(2);

fn denied(reason: &str) -> Error {
    Error::new(403, format!("access denied: {reason}"))
}
fn bad_snap() -> Error {
    Error::new(500, "invalid remote registry")
}
fn no_host() -> Error {
    Error::new(409, "no paired host")
}
fn sha256(s: &str) -> [u8; 32] {
    Sha256::digest(s).into()
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn parse_digest(value: &str) -> Result<[u8; 32]> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad_snap());
    }
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16).map_err(|_| bad_snap())?;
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
                    json!({"token_sha256_hex": hex(digest), "id": d.id, "name": d.name, "revoked": d.revoked}),
                )
            })
            .collect();
        devices.sort_unstable_by_key(|(id, _)| *id);
        json!({"enabled": self.enabled, "tailnet": self.tailnet, "devices": devices.into_iter().map(|(_, v)| v).collect::<Vec<_>>()})
    }

    fn from_json(value: &Value) -> Result<Self> {
        let enabled = value["enabled"].as_bool().ok_or_else(bad_snap)?;
        let tailnet = value["tailnet"].as_bool().ok_or_else(bad_snap)?;
        if tailnet && !enabled {
            return Err(bad_snap());
        }
        let (mut devices, mut ids) = (HashMap::new(), HashSet::new());
        for d in value["devices"].as_array().ok_or_else(bad_snap)? {
            let digest = parse_digest(d["token_sha256_hex"].as_str().ok_or_else(bad_snap)?)?;
            let id = d["id"].as_str().ok_or_else(bad_snap)?;
            let name = d["name"].as_str().ok_or_else(bad_snap)?;
            let revoked = d["revoked"].as_bool().ok_or_else(bad_snap)?;
            if id.is_empty() || !ids.insert(id.to_owned()) || devices.contains_key(&digest) {
                return Err(bad_snap());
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

    fn discoverable(&self, network: Network) -> bool {
        self.enabled && (network == Network::Local || self.tailnet)
    }

    fn issue_code(&mut self, now: Duration) -> Result<String> {
        if !self.enabled {
            return Err(denied("Disabled"));
        }
        let code = switcher_core::fs_util::random_hex::<6>()?;
        self.pairing = Some(Pairing {
            digest: sha256(&code),
            expires: now.saturating_add(Duration::from_secs(300)),
            remaining: 5,
        });
        Ok(code)
    }

    fn pair(&mut self, network: Network, code: &str, name: &str, now: Duration) -> Result<String> {
        if !self.discoverable(network) {
            return Err(denied("Disabled"));
        }
        let invite = self
            .pairing
            .as_mut()
            .filter(|p| p.expires > now && p.remaining > 0)
            .ok_or_else(|| denied("InvalidCode"))?;
        invite.remaining -= 1;
        if invite.digest != sha256(code) {
            return Err(denied("InvalidCode"));
        }
        let token = switcher_core::fs_util::random_hex::<32>()?;
        let id = switcher_core::fs_util::random_hex::<16>()?;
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

    fn authorize(&self, network: Network, token: &str) -> Result<()> {
        if !self.discoverable(network) {
            return Err(denied("Disabled"));
        }
        let device = self
            .devices
            .get(&sha256(token))
            .ok_or_else(|| denied("UnknownDevice"))?;
        if device.revoked {
            return Err(denied("Revoked"));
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

#[derive(Default)]
struct PhoneHandler {
    enabled: bool,
    sessions: HashMap<[u8; 32], (String, SessionState)>,
}

impl PhoneHandler {
    fn to_json(&self) -> Value {
        let mut sessions: Vec<_> = self
            .sessions
            .iter()
            .map(|(digest, (id, st))| {
                (
                    id.as_str(),
                    json!({"token_sha256_hex": hex(digest), "id": id, "state": st.as_str()}),
                )
            })
            .collect();
        sessions.sort_unstable_by_key(|(id, _)| *id);
        json!({"enabled": self.enabled, "sessions": sessions.into_iter().map(|(_, v)| v).collect::<Vec<_>>()})
    }

    fn from_json(value: &Value) -> Result<Self> {
        let enabled = value["enabled"].as_bool().ok_or_else(bad_snap)?;
        let (mut sessions, mut ids) = (HashMap::new(), HashSet::new());
        for s in value["sessions"].as_array().ok_or_else(bad_snap)? {
            let digest = parse_digest(s["token_sha256_hex"].as_str().ok_or_else(bad_snap)?)?;
            let id = s["id"].as_str().ok_or_else(bad_snap)?;
            let state = match s["state"].as_str() {
                Some("pending") => SessionState::Pending,
                Some("approved") => SessionState::Approved,
                Some("denied") => SessionState::Denied,
                Some("revoked") => SessionState::Revoked,
                _ => return Err(bad_snap()),
            };
            if id.is_empty()
                || !ids.insert(id.to_owned())
                || sessions.contains_key(&digest)
                || (!enabled && state != SessionState::Revoked)
            {
                return Err(bad_snap());
            }
            sessions.insert(digest, (id.into(), state));
        }
        Ok(Self { enabled, sessions })
    }

    fn request_access(&mut self) -> Result<(String, String)> {
        if !self.enabled {
            return Err(denied("Disabled"));
        }
        let (token, id) = (
            switcher_core::fs_util::random_hex::<32>()?,
            switcher_core::fs_util::random_hex::<16>()?,
        );
        self.sessions
            .insert(sha256(&token), (id.clone(), SessionState::Pending));
        Ok((id, token))
    }

    fn decide(&mut self, id: &str, decision: SessionState) -> Result<()> {
        let (_, state) = self
            .sessions
            .values_mut()
            .find(|(sid, _)| sid == id)
            .ok_or_else(|| denied("UnknownDevice"))?;
        match (*state, decision) {
            (SessionState::Pending, SessionState::Approved | SessionState::Denied)
            | (_, SessionState::Revoked) => *state = decision,
            _ => return Err(denied("Forbidden")),
        }
        Ok(())
    }

    fn check(&self, token: &str) -> Result<()> {
        if !self.enabled {
            return Err(denied("Disabled"));
        }
        match self
            .sessions
            .get(&sha256(token))
            .ok_or_else(|| denied("UnknownDevice"))?
            .1
        {
            SessionState::Pending => Err(denied("Pending")),
            SessionState::Approved => Ok(()),
            SessionState::Denied => Err(denied("Denied")),
            SessionState::Revoked => Err(denied("Revoked")),
        }
    }
}

enum PhoneRoute {
    State,
    Global,
    Account(AccountId),
}

fn parse_phone_route(method: &str, path: &str) -> Result<PhoneRoute> {
    match (method, path) {
        ("GET", "/api/state") => Ok(PhoneRoute::State),
        (
            "GET",
            "/api/tokens"
            | "/api/system/apps"
            | "/api/system/fleet"
            | "/api/system/fleet/apps"
            | "/api/insights/limits",
        )
        | ("POST", "/api/usage/refresh" | "/api/tokens/refresh") => Ok(PhoneRoute::Global),
        _ => {
            let parts: Vec<_> = path
                .strip_prefix("/api/accounts/")
                .ok_or_else(|| denied("Forbidden"))?
                .split('/')
                .collect();
            let raw = match (method, parts.as_slice()) {
                ("PATCH", [id])
                | ("POST", [id, "activate" | "refresh" | "use-reset" | "inactive"]) => *id,
                _ => return Err(denied("Forbidden")),
            };
            if matches!(raw, "." | "..")
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            {
                return Err(denied("Forbidden"));
            }
            Ok(PhoneRoute::Account(
                AccountId::new(raw).map_err(|_| denied("Forbidden"))?,
            ))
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
    const TAILNET_V4_NET: std::net::Ipv4Addr = std::net::Ipv4Addr::new(100, 64, 0, 0);
    const TAILNET_V4_PREFIX_BITS: u32 = 10;
    const TAILNET_V4_MASK: u32 = !0u32 << (32 - TAILNET_V4_PREFIX_BITS);
    match ip {
        IpAddr::V4(ip) => (u32::from(ip) & TAILNET_V4_MASK) == u32::from(TAILNET_V4_NET),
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
        return (addr.ip().is_loopback() || (network == Network::Tailnet && tailnet_ip(addr.ip())))
            .then_some(addr)
            .ok_or_else(bad);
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
            let _ = tx.send(
                (host.as_str(), port)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut ips| ips.find(|a| tailnet_ip(a.ip()))),
            );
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
            return Err(denied("InvalidCode"));
        }
        let payload =
            json!({"code":code, "name":name, "tailnet":network == Network::Tailnet}).to_string();
        let send = |prefix| {
            http::send_json(
                address,
                "POST",
                &format!("{prefix}/api/remote/host/pair"),
                code,
                &payload,
                true,
            )
        };
        let (prefix, reply) = match send("") {
            Err(e) if e.status == 401 => {
                let prefix = if network == Network::Local {
                    "/phone/api/peer/local"
                } else {
                    "/phone/api/peer/tailnet"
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
        let (method, payload) = match body {
            Some(v) => ("POST", v.to_string()),
            None => ("GET", String::new()),
        };
        http::send_json(
            self.address,
            method,
            &format!("{}{path}", self.prefix),
            &self.token,
            &payload,
            true,
        )
    }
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
    ) -> Result<DispatchOutcome> {
        self.ensure_remote_loaded()?;
        if let (Some(bearer), Some(target)) = (token, path.strip_prefix("/api/peer/")) {
            return self
                .peer_request(bearer, method, target, &body)
                .map(DispatchOutcome::Immediate);
        }
        if let Some(t) = token {
            self.remote.phone.check(t)?;
        }
        match parse_phone_route(method, path)? {
            PhoneRoute::State => {
                let state = self.state()?;
                return Ok(DispatchOutcome::Immediate(json!({
                    "revision": state["revision"],
                    "providers": state["providers"],
                    "accounts": state["accounts"],
                })));
            }
            PhoneRoute::Account(id) => {
                if !self
                    .store
                    .account_identities()?
                    .iter()
                    .any(|(_, i, _)| i == &id)
                {
                    return Err(denied("Stale"));
                }
            }
            PhoneRoute::Global => (),
        }
        self.dispatch(method, path, &body)
    }

    fn ensure_remote_loaded(&mut self) -> Result<()> {
        if self.remote.loaded {
            return Ok(());
        }
        let settings = self.store.get_settings()?;
        if settings.get("handed_back").is_some_and(|v| v == "true") {
            return Ok(());
        }
        let read = |key| {
            settings
                .get(key)
                .map(|s| serde_json::from_str::<Value>(s).map_err(|_| bad_snap()))
                .transpose()
        };
        let host = read(SHARING)?.map_or_else(
            || Ok(SharingManager::default()),
            |v| SharingManager::from_json(&v),
        )?;
        let phone = read(PHONE)?.map_or_else(
            || Ok(PhoneHandler::default()),
            |v| PhoneHandler::from_json(&v),
        )?;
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

    fn pair_device(&mut self, body: &Value, network: Network) -> Result<String> {
        let name = body.get("name").map(string).transpose()?.unwrap_or("local");
        let token = self.remote.host.pair(
            network,
            string(&body["code"])?,
            name,
            self.remote.start.elapsed(),
        )?;
        self.save_registry(SHARING, self.remote.host.to_json())?;
        Ok(token)
    }

    fn peer_request(
        &mut self,
        bearer: &str,
        method: &str,
        target: &str,
        body: &Value,
    ) -> Result<Value> {
        let (network, path) = target
            .strip_prefix("local/")
            .map(|p| (Network::Local, p))
            .or_else(|| {
                target
                    .strip_prefix("tailnet/")
                    .map(|p| (Network::Tailnet, p))
            })
            .ok_or_else(|| denied("Forbidden"))?;
        match (method, path) {
            ("POST", "api/remote/host/pair") => {
                if body["code"] != bearer || network != requested_network(body)? {
                    return Err(denied("Forbidden"));
                }
                return self.handle(method, "/api/remote/host/pair", body);
            }
            ("GET", "api/remote" | "api/system/fleet")
            | ("GET" | "POST", "api/remote/host-update") => (),
            _ => return Err(denied("Forbidden")),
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
                pending = Some(phone.request_access()?)
            }
            ("POST", ["access"]) => {
                phone.enabled = boolean(&body["enabled"])?;
                if !phone.enabled {
                    for (_, st) in phone.sessions.values_mut() {
                        *st = SessionState::Revoked;
                    }
                }
            }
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
            .map(|(id, st)| json!({"id":id,"state":st.as_str()}))
            .collect();
        Ok(json!({"enabled":self.remote.phone.enabled,"devices":devices}))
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
                self.handle(
                    method,
                    if fleet {
                        "/api/system/fleet"
                    } else {
                        "/api/update"
                    },
                    body,
                )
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
        let (mut probe, mut save_host) = (false, false);
        match (method, &path[1..]) {
            ("GET", []) => probe = true,
            ("POST", ["health-check"]) => {
                if r.client.is_none() {
                    return Err(no_host());
                }
                probe = true;
            }
            ("POST", ["host"]) => {
                r.host.enabled = enabled()?;
                if !r.host.enabled {
                    r.host.pairing = None;
                    r.host.tailnet = false;
                }
                save_host = true;
            }
            ("POST", ["host", "pairing"]) => {
                return Ok(json!({"code":r.host.issue_code(r.start.elapsed())?,"expires_in":300}))
            }
            ("POST", ["host", "pair"]) => {
                return Ok(json!({"token":self.pair_device(body, requested_network(body)?)?}));
            }
            ("POST", ["host", "tailnet"] | ["tailnet"]) => {
                if !r.host.enabled {
                    return Err(denied("Disabled"));
                }
                r.host.tailnet = enabled()?;
                save_host = true;
            }
            ("POST", ["tailnet", "remove"]) => {
                confirmed(body)?;
                if !r.host.enabled {
                    return Err(denied("Disabled"));
                }
                r.host.tailnet = false;
                save_host = true;
            }
            ("DELETE", ["host", "devices", id]) => {
                r.host
                    .devices
                    .values_mut()
                    .find(|d| d.id == *id)
                    .ok_or_else(|| denied("UnknownDevice"))?
                    .revoked = true;
                save_host = true;
            }
            ("GET", ["discover"]) => {
                return Ok(
                    json!({"hosts":if r.host.discoverable(Network::Local){vec!["local"]}else{vec![]},"scope":"loopback"}),
                );
            }
            ("POST", ["connect"]) => {
                if r.client.is_some() {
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
                    client: ClientState {
                        mode: Mode::Host,
                        last_check: None,
                    },
                    target,
                });
            }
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
        if save_host {
            self.save_registry(SHARING, self.remote.host.to_json())?;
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
                switcher_core::fs_util::random_hex::<12>().unwrap()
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
    fn post(s: &mut Service, path: &str, body: Value) -> Value {
        s.handle("POST", path, &body).unwrap()
    }

    #[test]
    fn registries_survive_restart_without_bearers_or_invitations() {
        let fixture = Fixture::new();
        let mut s = fixture.open();
        let on = json!({"enabled":true});
        post(&mut s, "/api/remote/host", on.clone());
        post(&mut s, "/api/remote/tailnet", on.clone());
        post(&mut s, "/api/phone/access", on);
        let devices: Vec<String> = ["laptop", "desktop"]
            .into_iter()
            .map(|name| {
                let inv = post(&mut s, "/api/remote/host/pairing", json!({}));
                post(
                    &mut s,
                    "/api/remote/host/pair",
                    json!({"code":inv["code"],"name":name}),
                )["token"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let remote_status = s.handle("GET", "/api/remote", &Value::Null).unwrap();
        let id = remote_status["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "desktop")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        s.handle(
            "DELETE",
            &format!("/api/remote/host/devices/{id}"),
            &Value::Null,
        )
        .unwrap();
        let phone = post(&mut s, "/api/phone/access", json!({"request":true}));
        post(&mut s, "/api/phone/approve", json!({"id":phone["id"]}));
        let invite = post(&mut s, "/api/remote/host/pairing", json!({}));
        let bearer = phone["token"].as_str().unwrap();
        let settings = s.store.get_settings().unwrap();
        assert!(
            settings[SHARING].contains("token_sha256_hex")
                && settings[PHONE].contains("token_sha256_hex")
        );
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
        drop(s);

        let mut restarted = fixture.open();
        let phone_state = restarted
            .phone_request(Some(bearer), "GET", "/api/state", Value::Null)
            .unwrap()
            .into_immediate();
        assert!(phone_state.get("settings").is_none());
        assert!(phone_state.get("revision").is_some());
        let status = restarted
            .handle("GET", "/api/remote", &Value::Null)
            .unwrap();
        assert_eq!(status["tailnet"], true);
        assert_eq!(status["devices"].as_array().unwrap().len(), 2);
        assert!(status.get("mode").is_some_and(Value::is_null));
        let peer_ok = restarted
            .phone_request(
                Some(&devices[0]),
                "GET",
                "/api/peer/tailnet/api/remote",
                Value::Null,
            )
            .unwrap()
            .into_immediate();
        assert_eq!(peer_ok["enabled"], true);
        assert_eq!(
            restarted
                .phone_request(
                    Some(&devices[1]),
                    "GET",
                    "/api/peer/tailnet/api/remote",
                    Value::Null,
                )
                .unwrap_err()
                .status,
            403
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
        let mut s = fixture.open();
        post(&mut s, "/api/remote/host", json!({"enabled":true}));
        post(&mut s, "/api/phone/access", json!({"enabled":true}));
        let phone = post(&mut s, "/api/phone/access", json!({"request":true}));
        post(&mut s, "/api/phone/approve", json!({"id":phone["id"]}));
        let invite = post(&mut s, "/api/remote/host/pairing", json!({}));
        let pair = |s: &mut Service| {
            s.phone_request(
                invite["code"].as_str(),
                "POST",
                "/api/peer/tailnet/api/remote/host/pair",
                json!({"code":invite["code"],"name":"peer","tailnet":true}),
            )
        };
        assert_eq!(pair(&mut s).unwrap_err().status, 403);
        post(&mut s, "/api/remote/tailnet", json!({"enabled":true}));
        let peer = pair(&mut s).unwrap().into_immediate();
        let peer_token = peer["token"].as_str();
        let status = "/api/peer/tailnet/api/remote";
        let peer_remote = s
            .phone_request(peer_token, "GET", status, Value::Null)
            .unwrap()
            .into_immediate();
        assert_eq!(peer_remote["enabled"], true);
        for (token, path) in [
            (phone["token"].as_str(), status),
            (peer_token, "/api/state"),
            (peer_token, "/api/peer/tailnet/api/settings"),
            (peer_token, "/api/peer/tailnet/api/remote/host/pairing"),
        ] {
            assert_eq!(
                s.phone_request(token, "GET", path, Value::Null)
                    .unwrap_err()
                    .status,
                403
            );
        }
        post(&mut s, "/api/remote/tailnet", json!({"enabled":false}));
        assert_eq!(
            s.phone_request(peer_token, "GET", status, Value::Null)
                .unwrap_err()
                .status,
            403
        );
    }

    #[test]
    fn malformed_registry_is_never_silently_overwritten() {
        let fixture = Fixture::new();
        let mut s = fixture.open();
        let bad = json!({"enabled":true,"sessions":[{"token_sha256_hex":"invalid","id":"device","state":"approved"}]});
        s.store.set_setting(PHONE, &bad).unwrap();
        assert_eq!(
            s.handle("POST", "/api/phone/access", &json!({"enabled":false}))
                .unwrap_err()
                .status,
            500
        );
        assert_eq!(s.store.get_settings().unwrap()[PHONE], bad.to_string());
    }

    #[test]
    fn peer_connect_uses_live_host_for_health_fleet_and_revocation() {
        let (host, local) = (Fixture::new(), Fixture::new());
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
        let admin = |m, p: &str, b| request(addr, &host.db(), m, p, &b).unwrap();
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
                    &json!({"address":connect["address"],"code":code["code"],"confirmed":true})
                )
                .unwrap_err()
                .status,
            403
        );
        let get = |c: &mut Service, p| c.handle("GET", p, &Value::Null);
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

        let device = &admin("GET", "/api/remote", Value::Null)["devices"][0];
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
        assert!(post(&mut client, "/api/remote/disconnect", json!({}))
            .get("mode")
            .is_some_and(Value::is_null));
        admin("POST", "/api/quit", json!({}));
        server.join().unwrap();
    }
}
