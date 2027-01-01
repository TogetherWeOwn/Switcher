use super::*;
use std::time::Instant;
use switcher_desktop::DesktopError;
use switcher_remote::{
    phone::{LocalControl, PhoneAction, PhoneHandler, SessionState},
    sharing::*,
    AccessError, DeviceToken,
};

impl From<AccessError> for Error {
    fn from(e: AccessError) -> Self {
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

pub(super) struct Remote {
    start: Instant,
    host: SharingManager,
    client: Option<(Client, DeviceToken, Network)>,
    phone: PhoneHandler,
}

impl Default for Remote {
    fn default() -> Self {
        Self {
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

    pub(super) fn sharing(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        let r = &mut self.remote;
        let enabled = || boolean(&body["enabled"]);
        if path[0] == "phone" {
            match (method, &path[1..]) {
                ("GET", []) => (),
                ("POST", ["access"]) if body["request"] == true => {
                    let (id, token) = r.phone.request_access()?;
                    return Ok(json!({"id":id,"token":token.as_str(),"status":"pending"}));
                }
                ("POST", ["access"]) => r.phone.set_tailnet_access(enabled()?),
                ("POST", ["approve"]) => r
                    .phone
                    .decide(string(&body["id"])?, SessionState::Approved)?,
                ("POST", ["deny"]) => r.phone.decide(string(&body["id"])?, SessionState::Denied)?,
                ("DELETE", ["devices", id]) => r.phone.decide(id, SessionState::Revoked)?,
                _ => return Err(missing()),
            }
            return Ok(
                json!({"enabled":r.phone.enabled(),"devices":r.phone.sessions().map(|(id,state)|json!({"id":id,"state":format!("{state:?}").to_lowercase()})).collect::<Vec<_>>()}),
            );
        }
        let now = r.start.elapsed();
        match (method, &path[1..]) {
            ("GET", []) => (),
            ("POST", ["host"]) => r.host.set_enabled(enabled()?),
            ("POST", ["host", "pairing"]) => {
                return Ok(json!({"code":r.host.issue_code(now)?,"expires_in":300}))
            }
            ("POST", ["host", "tailnet"] | ["tailnet"]) => r.host.set_tailnet(enabled()?)?,
            ("POST", ["tailnet", "remove"]) => {
                confirmed(body)?;
                r.host.set_tailnet(false)?;
            }
            ("DELETE", ["host", "devices", id]) => r.host.revoke(id)?,
            ("GET", ["discover"]) => {
                return Ok(
                    json!({"hosts":if r.host.discoverable(Network::Local){vec!["local"]}else{vec![]},"scope":"loopback"}),
                )
            }
            ("POST", ["connect"]) => {
                if r.client.is_some() {
                    confirmed(body)?
                }
                if !matches!(
                    body["address"].as_str(),
                    Some("local" | "localhost" | "127.0.0.1")
                ) {
                    return Err(Error::new(
                        409,
                        "only local pairing is available without a trusted remote transport",
                    ));
                }
                let context = WorkingContext {
                    directory: std::env::current_dir()?,
                    tools: vec![],
                    settings: json!(self
                        .store
                        .get_settings()?
                        .into_iter()
                        .filter(|(k, _)| BOOLEAN_SETTINGS.contains(&k.as_str()))
                        .collect::<HashMap<_, _>>()),
                };
                let network = if body["tailnet"] == true {
                    Network::Tailnet
                } else {
                    Network::Local
                };
                let token = r.host.pair(
                    network,
                    string(&body["code"])?,
                    body["name"].as_str().unwrap_or("local"),
                    now,
                )?;
                r.client = Some((Client::connected(context), token, network))
            }
            ("POST", ["disconnect"]) => r.client = None,
            ("POST", ["use-host"]) => {
                let (client, _, _) = r
                    .client
                    .as_mut()
                    .ok_or_else(|| Error::new(409, "no paired host"))?;
                if enabled()? {
                    client.use_host()
                } else {
                    client.work_locally()
                }
            }
            ("GET" | "POST", ["host-update"]) => {
                let (_, token, network) = r
                    .client
                    .as_ref()
                    .ok_or_else(|| Error::new(409, "no paired host"))?;
                r.host
                    .execute(*network, token, HostAction::UpdateHost, |_| ())?;
                return self.lifecycle(method, &["update"], body);
            }
            _ => return Err(missing()),
        }
        let mode = r.client.as_mut().map(|(client, token, network)| {
            let healthy = r
                .host
                .execute(*network, token, HostAction::Status, |_| ())
                .is_ok();
            client.health(now, healthy);
            format!("{:?}", client.mode())
        });
        Ok(
            json!({"enabled":r.host.discoverable(Network::Local),"tailnet":r.host.discoverable(Network::Tailnet),
            "scope":"loopback","mode":mode,"devices":r.host.devices().map(|d|json!({"id":d.id,"name":d.name,"revoked":d.revoked})).collect::<Vec<_>>()}),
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
