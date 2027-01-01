use super::*;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Network {
    Local,
    Tailnet,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostAction {
    Status,
    Enroll,
    Select,
    Refresh,
    UpdateHost,
    Import,
    Remove,
}

struct Pairing {
    digest: [u8; 32],
    expires: Duration,
    remaining: u8,
}

#[derive(Debug)]
pub struct Device {
    pub name: String,
    pub id: String,
    pub revoked: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PersistedDevice {
    pub token_sha256_hex: String,
    pub id: String,
    pub name: String,
    pub revoked: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SharingSnapshot {
    pub enabled: bool,
    pub tailnet: bool,
    pub devices: Vec<PersistedDevice>,
}

impl SharingSnapshot {
    pub fn to_json(&self) -> Value {
        let devices: Vec<_> = self.devices.iter().map(|d| json!({
            "token_sha256_hex":d.token_sha256_hex, "id":d.id, "name":d.name, "revoked":d.revoked,
        })).collect();
        json!({"enabled":self.enabled, "tailnet":self.tailnet, "devices":devices})
    }

    pub fn from_json(value: &Value) -> Result<Self> {
        let invalid = AccessError::InvalidSnapshot;
        let devices = value["devices"]
            .as_array()
            .ok_or(invalid)?
            .iter()
            .map(|d| {
                Ok(PersistedDevice {
                    token_sha256_hex: d["token_sha256_hex"].as_str().ok_or(invalid)?.into(),
                    id: d["id"].as_str().ok_or(invalid)?.into(),
                    name: d["name"].as_str().ok_or(invalid)?.into(),
                    revoked: d["revoked"].as_bool().ok_or(invalid)?,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            enabled: value["enabled"].as_bool().ok_or(invalid)?,
            tailnet: value["tailnet"].as_bool().ok_or(invalid)?,
            devices,
        })
    }
}

#[derive(Default)]
pub struct SharingManager {
    enabled: bool,
    tailnet: bool,
    pairing: Option<Pairing>,
    devices: HashMap<[u8; 32], Device>,
}

impl SharingManager {
    /// Invitations and their monotonic deadlines are process-local.
    pub fn snapshot(&self) -> SharingSnapshot {
        let mut devices: Vec<_> = self
            .devices
            .iter()
            .map(|(digest, device)| PersistedDevice {
                token_sha256_hex: hex(digest),
                id: device.id.clone(),
                name: device.name.clone(),
                revoked: device.revoked,
            })
            .collect();
        devices.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        SharingSnapshot {
            enabled: self.enabled,
            tailnet: self.tailnet,
            devices,
        }
    }

    pub fn restore(snapshot: SharingSnapshot) -> Result<Self> {
        if snapshot.tailnet && !snapshot.enabled {
            return Err(AccessError::InvalidSnapshot);
        }
        let mut devices = HashMap::new();
        let mut ids = HashSet::new();
        for device in snapshot.devices {
            let digest = parse_digest(&device.token_sha256_hex)?;
            if device.id.is_empty()
                || !ids.insert(device.id.clone())
                || devices.contains_key(&digest)
            {
                return Err(AccessError::InvalidSnapshot);
            }
            devices.insert(
                digest,
                Device {
                    id: device.id,
                    name: device.name,
                    revoked: device.revoked,
                },
            );
        }
        Ok(Self {
            enabled: snapshot.enabled,
            tailnet: snapshot.tailnet,
            devices,
            pairing: None,
        })
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pairing = None;
            self.tailnet = false;
        }
    }

    pub fn set_tailnet(&mut self, enabled: bool) -> Result<()> {
        if !self.enabled {
            return Err(AccessError::Disabled);
        }
        self.tailnet = enabled;
        Ok(())
    }

    pub fn discoverable(&self, network: Network) -> bool {
        self.enabled && (network == Network::Local || self.tailnet)
    }

    /// Issue one short-lived code, invalidating any earlier invitation.
    /// All clock inputs use the host's monotonic clock.
    pub fn issue_code(&mut self, now: Duration) -> Result<String> {
        if !self.enabled {
            return Err(AccessError::Disabled);
        }
        let code = random::<6>()?;
        self.pairing = Some(Pairing {
            digest: Sha256::digest(&code).into(),
            expires: now.saturating_add(Duration::from_secs(300)),
            remaining: 5,
        });
        Ok(code)
    }

    pub fn pair(
        &mut self,
        network: Network,
        code: &str,
        name: &str,
        now: Duration,
    ) -> Result<DeviceToken> {
        if !self.discoverable(network) {
            return Err(AccessError::Disabled);
        }
        let invite = self
            .pairing
            .as_mut()
            .filter(|p| p.expires > now && p.remaining > 0)
            .ok_or(AccessError::InvalidCode)?;
        invite.remaining -= 1;
        if invite.digest != Sha256::digest(code)[..] {
            return Err(AccessError::InvalidCode);
        }
        let token = DeviceToken::generate()?;
        let device = Device {
            id: random::<16>()?,
            name: name.into(),
            revoked: false,
        };
        self.devices.insert(token.digest(), device);
        self.pairing = None;
        Ok(token)
    }

    pub fn devices(&self) -> impl Iterator<Item = &Device> {
        self.devices.values()
    }

    pub fn revoke(&mut self, id: &str) -> Result<()> {
        self.devices
            .values_mut()
            .find(|d| d.id == id)
            .ok_or(AccessError::UnknownDevice)?
            .revoked = true;
        Ok(())
    }

    /// Invoke on the host at execution time. Enrollment and provider work
    /// stay on that host. No provider binding crosses the device registry.
    pub fn execute<T>(
        &self,
        network: Network,
        token: &DeviceToken,
        action: HostAction,
        dispatch: impl FnOnce(HostAction) -> T,
    ) -> Result<T> {
        if !self.discoverable(network) {
            return Err(AccessError::Disabled);
        }
        let device = self
            .devices
            .get(&token.digest())
            .ok_or(AccessError::UnknownDevice)?;
        if device.revoked {
            return Err(AccessError::Revoked);
        }
        if matches!(action, HostAction::Import | HostAction::Remove) {
            return Err(AccessError::LocalOnly);
        }
        Ok(dispatch(action))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Host,
    Unreachable { since: Duration },
    Fallback { successes: u8 },
    Local,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkingContext {
    pub directory: PathBuf,
    pub tools: Vec<PathBuf>,
    pub settings: serde_json::Value,
}

pub const FALLBACK_DELAY: Duration = Duration::from_secs(30);

/// An in-flight selection is scoped to the current connection generation.
#[derive(Debug)]
pub struct SelectionTicket(Arc<()>);

pub struct Client {
    context: WorkingContext,
    mode: Mode,
    generation: Arc<()>,
    last_check: Option<Duration>,
}

impl Client {
    pub fn connected(context: WorkingContext) -> Self {
        Self {
            context,
            mode: Mode::Host,
            generation: Arc::new(()),
            last_check: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub fn context(&self) -> &WorkingContext {
        &self.context
    }

    pub fn select_on_host(&mut self) -> Result<SelectionTicket> {
        if self.mode != Mode::Host {
            return Err(AccessError::Disabled);
        }
        self.generation = Arc::new(());
        Ok(SelectionTicket(self.generation.clone()))
    }

    pub fn accept_selection<T>(
        &self,
        ticket: SelectionTicket,
        apply: impl FnOnce() -> T,
    ) -> Result<T> {
        if self.mode != Mode::Host || !Arc::ptr_eq(&ticket.0, &self.generation) {
            return Err(AccessError::Stale);
        }
        Ok(apply())
    }

    pub fn work_locally(&mut self) {
        self.generation = Arc::new(());
        self.mode = Mode::Local;
    }

    pub fn use_host(&mut self) {
        if self.mode == Mode::Local {
            self.mode = Mode::Fallback { successes: 0 };
        }
    }

    pub fn tick(&mut self, now: Duration) {
        if let Mode::Unreachable { since } = self.mode {
            if now.saturating_sub(since) >= FALLBACK_DELAY {
                self.mode = Mode::Fallback { successes: 0 };
            }
        }
    }

    pub fn health(&mut self, now: Duration, healthy: bool) {
        if self.last_check.is_some_and(|last| last >= now) {
            return;
        }
        self.last_check = Some(now);
        self.tick(now);
        self.mode = match (self.mode, healthy) {
            (Mode::Host, false) => {
                self.generation = Arc::new(());
                Mode::Unreachable { since: now }
            }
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
