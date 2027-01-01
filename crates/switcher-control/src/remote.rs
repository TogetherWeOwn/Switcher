use super::*;
use std::time::Instant;
use switcher_desktop::DesktopError;
use switcher_remote::{
    phone::{LocalControl, PhoneAction, PhoneHandler, PhoneSnapshot, SessionState},
    sharing::*,
    AccessError, DeviceToken, HostTransport, TransportError,
};

impl From<AccessError> for Error {
    fn from(e: AccessError) -> Self {
        if e == AccessError::InvalidSnapshot {
            return Self::new(500, "invalid remote registry");
        }
        Self::new(403, format!("access denied: {e:?}"))
    }
}

impl LocalControl for Service {
    fn dispatch(
        &mut self,
        method: &str,
        path: &str,
        body: &Value,
    ) -> std::result::Result<Value, AccessError> {
        self.handle(method, path, body)
            .map_err(|_| AccessError::Forbidden)
    }
}

impl From<TransportError> for Error {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::InvalidAddress => Self::new(
                400,
                "expected a loopback or authorized tailnet peer with a port",
            ),
            TransportError::InvalidCode => AccessError::InvalidCode.into(),
            TransportError::Status(status @ 400..=599) => {
                Self::new(status, "peer rejected request")
            }
            TransportError::Unavailable => Self::new(503, "peer unavailable"),
            _ => Self::new(502, "invalid peer response"),
        }
    }
}

const SHARING: &str = "remote.sharing_v1";
const PHONE: &str = "remote.phone_v1";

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

enum Target {
    Local(DeviceToken, Network),
    Peer(HostTransport),
}

struct Connection {
    client: Client,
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
        use PhoneAction::*;
        if let Some(t) = token {
            self.remote
                .phone
                .check_device(&DeviceToken::from_wire(t.into()))?
        }
        // No queue here. Validate the entire target including escapes and query before dispatch.
        let action = PhoneAction::parse(method, path)?;
        if let Edit(id) | Activate(id) | Inactive(id) | Refresh(id) | UseReset(id) = &action {
            if !self
                .store
                .account_identities()?
                .iter()
                .any(|(_, i, _)| i == id)
            {
                return Err(AccessError::Stale.into());
            }
        }
        let mut result = self.handle(method, path, &body)?;
        if action == State {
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
        // Hand-back resets Remote. Do not reactivate either registry on a read.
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
            Some(value) => SharingManager::restore(SharingSnapshot::from_json(&value)?)?,
            None => SharingManager::default(),
        };
        let phone = match read(PHONE)? {
            Some(value) => PhoneHandler::restore(PhoneSnapshot::from_json(&value)?)?,
            None => PhoneHandler::default(),
        };
        self.remote.host = host;
        self.remote.phone = phone;
        self.remote.loaded = true;
        Ok(())
    }

    fn save_registry(&mut self, key: &str, snapshot: Value) -> Result<()> {
        // StateStore commits a single setting in a transaction. On failure,
        // reload both registries before any further authorization decision.
        if let Err(error) = self.store.set_setting(key, snapshot) {
            self.remote.loaded = false;
            return Err(error.into());
        }
        Ok(())
    }

    fn save_host(&mut self) -> Result<()> {
        self.save_registry(SHARING, self.remote.host.snapshot().to_json())
    }

    fn pair_device(&mut self, body: &Value, network: Network) -> Result<DeviceToken> {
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

    // The loopback server routes non-admin bearers only through /phone/api/.
    // Peer tokens have a separate namespace and a disjoint, closed allowlist.
    fn peer_request(
        &mut self,
        bearer: &str,
        method: &str,
        target: &str,
        body: &Value,
    ) -> Result<Value> {
        let (network, path) = if let Some(path) = target.strip_prefix("local/") {
            (Network::Local, path)
        } else if let Some(path) = target.strip_prefix("tailnet/") {
            (Network::Tailnet, path)
        } else {
            return Err(AccessError::Forbidden.into());
        };
        let action = match (method, path) {
            ("POST", "api/remote/host/pair") => {
                if body["code"] != bearer || network != requested_network(body)? {
                    return Err(AccessError::Forbidden.into());
                }
                return self.handle(method, "/api/remote/host/pair", body);
            }
            ("GET", "api/remote" | "api/system/fleet") => HostAction::Status,
            ("GET" | "POST", "api/remote/host-update") => HostAction::UpdateHost,
            _ => return Err(AccessError::Forbidden.into()),
        };
        self.remote.host.execute(
            network,
            &DeviceToken::from_wire(bearer.into()),
            action,
            |_| (),
        )?;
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
            ("POST", ["access"]) => phone.set_tailnet_access(boolean(&body["enabled"])?),
            ("POST", ["approve"]) => phone.decide(string(&body["id"])?, SessionState::Approved)?,
            ("POST", ["deny"]) => phone.decide(string(&body["id"])?, SessionState::Denied)?,
            ("DELETE", ["devices", id]) => phone.decide(id, SessionState::Revoked)?,
            _ => return Err(missing()),
        }
        if method != "GET" {
            self.save_registry(PHONE, self.remote.phone.snapshot().to_json())?;
        }
        if let Some((id, token)) = pending {
            return Ok(json!({"id":id,"token":token.as_str(),"status":"pending"}));
        }
        let phone = &self.remote.phone;
        let devices: Vec<_> = phone
            .sessions()
            .map(|(id, state)| json!({"id":id,"state":state.as_str()}))
            .collect();
        Ok(json!({"enabled":phone.enabled(),"devices":devices}))
    }

    fn connect(&mut self, body: &Value) -> Result<()> {
        if self.remote.client.is_some() {
            confirmed(body)?;
        }
        let address = string(&body["address"])?;
        let network = requested_network(body)?;
        let context = WorkingContext {
            directory: std::env::current_dir()?,
            tools: vec![],
            settings: self.settings()?,
        };
        let target = match address {
            "local" | "localhost" | "127.0.0.1" => {
                Target::Local(self.pair_device(body, network)?, network)
            }
            _ => Target::Peer(HostTransport::pair(
                address,
                network,
                string(&body["code"])?,
                body.get("name").map(string).transpose()?.unwrap_or("peer"),
            )?),
        };
        self.remote.client = Some(Connection {
            client: Client::connected(context),
            target,
        });
        Ok(())
    }

    fn paired(&mut self, method: &str, fleet: bool, body: &Value) -> Result<Value> {
        let connection = self.remote.client.as_ref().ok_or_else(no_host)?;
        if fleet && connection.client.mode() != Mode::Host {
            return Err(Error::new(409, "not using the host"));
        }
        if method == "POST" {
            confirmed(body)?;
        }
        match &connection.target {
            Target::Peer(peer) if fleet => Ok(peer.fleet()?),
            Target::Peer(peer) => Ok(peer.host_update(method == "POST")?),
            Target::Local(token, network) => {
                let action = if fleet {
                    HostAction::Status
                } else {
                    HostAction::UpdateHost
                };
                self.remote.host.execute(*network, token, action, |_| ())?;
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
                return Ok(json!({"token":token.as_str()}));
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
                    client.use_host();
                    probe = true;
                } else {
                    client.work_locally()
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
                Target::Local(token, network) => Some(
                    r.host
                        .execute(*network, token, HostAction::Status, |_| ())
                        .is_ok(),
                ),
                Target::Peer(peer) if probe => Some(peer.health().unwrap_or(false)),
                _ => None,
            };
            if let Some(ok) = check {
                healthy = Some(ok);
                connection.client.health(r.start.elapsed(), ok);
            }
            format!("{:?}", connection.client.mode())
        });
        Ok(
            json!({"enabled":r.host.discoverable(Network::Local),"tailnet":r.host.discoverable(Network::Tailnet),
            "scope":"loopback","mode":mode,"healthy":healthy,"devices":r.host.devices().map(|d|json!({"id":d.id,"name":d.name,"revoked":d.revoked})).collect::<Vec<_>>()}),
        )
    }

    pub(super) fn desktop(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        if self.desktop.is_none() {
            self.desktop = Some(Desktop::open(
                LinuxDesktop,
                self.store.path().with_added_extension("desktop"),
            )?)
        }
        let desktop = self.desktop.as_mut().unwrap();
        if path != "/api/claude/sync" {
            return Ok(desktop.handle(method, path, body)?);
        }
        confirmed(body)?;
        let sync = desktop
            .session_sync()
            .ok_or(DesktopError::RegistryUnavailable)?;
        let changed = if body["restore"] == true {
            sync.restore(true)?
        } else {
            let discoveries=serde_json::from_value(body.get("sessions").cloned().ok_or_else(||Error::new(409,"native Linux Desktop discovery unavailable, supply local session references"))?).map_err(|_|"invalid session index")?;
            let changed = sync.prepare(&discoveries, true)?;
            if changed {
                sync.apply()?;
                sync.finish()?;
            }
            changed
        };
        Ok(
            json!({"changed":changed,"sessions":sync.sessions()?.len(),"native_linux_session_index":false}),
        )
    }
}

impl From<DesktopError> for Error {
    fn from(e: DesktopError) -> Self {
        use DesktopError::*;
        Self::new(
            match e {
                UnknownRoute | UnknownScope => 404,
                InvalidInput => 400,
                CredentialSubstitutionForbidden => 403,
                _ => 409,
            },
            format!("Desktop: {e:?}"),
        )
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
            .devices()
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
        let check = |token: &str| {
            restarted.remote.host.execute(
                Network::Tailnet,
                &DeviceToken::from_wire(token.into()),
                HostAction::Status,
                |_| (),
            )
        };
        assert_eq!(check(&devices[0]), Ok(()));
        assert_eq!(check(&devices[1]), Err(AccessError::Revoked));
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
