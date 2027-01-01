//! Restricted dispatcher for a trusted tailnet ingress. The local administrator
//! alone calls request approval, denial and revocation methods.
use super::*;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use switcher_domain::AccountId;

pub trait LocalControl {
    fn dispatch(&mut self, method: &str, path: &str, body: &Value) -> Result<Value>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionState {
    Pending,
    Approved,
    Denied,
    Revoked,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Revoked => "revoked",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PersistedPhoneSession {
    pub token_sha256_hex: String,
    pub id: String,
    pub state: SessionState,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhoneSnapshot {
    pub enabled: bool,
    pub sessions: Vec<PersistedPhoneSession>,
}

impl PhoneSnapshot {
    pub fn to_json(&self) -> Value {
        let sessions: Vec<_> = self
            .sessions
            .iter()
            .map(|s| {
                json!({
                    "token_sha256_hex":s.token_sha256_hex, "id":s.id, "state":s.state.as_str(),
                })
            })
            .collect();
        json!({"enabled":self.enabled, "sessions":sessions})
    }

    pub fn from_json(value: &Value) -> Result<Self> {
        let invalid = AccessError::InvalidSnapshot;
        let sessions = value["sessions"]
            .as_array()
            .ok_or(invalid)?
            .iter()
            .map(|s| {
                Ok(PersistedPhoneSession {
                    token_sha256_hex: s["token_sha256_hex"].as_str().ok_or(invalid)?.into(),
                    id: s["id"].as_str().ok_or(invalid)?.into(),
                    state: match s["state"].as_str() {
                        Some("pending") => SessionState::Pending,
                        Some("approved") => SessionState::Approved,
                        Some("denied") => SessionState::Denied,
                        Some("revoked") => SessionState::Revoked,
                        _ => return Err(invalid),
                    },
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            enabled: value["enabled"].as_bool().ok_or(invalid)?,
            sessions,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PhoneAction {
    State,
    RefreshUsage,
    Tokens,
    RefreshTokens,
    Apps,
    Fleet,
    FleetApps,
    Limits,
    Edit(AccountId),
    Activate(AccountId),
    Refresh(AccountId),
    UseReset(AccountId),
    Inactive(AccountId),
}

impl PhoneAction {
    pub fn parse(method: &str, path: &str) -> Result<Self> {
        use PhoneAction::*;
        let id = |s: &str| {
            if matches!(s, "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            {
                return Err(AccessError::Forbidden);
            }
            AccountId::new(s).map_err(|_| AccessError::Forbidden)
        };
        Ok(match (method, path) {
            ("GET", "/api/state") => State,
            ("POST", "/api/usage/refresh") => RefreshUsage,
            ("GET", "/api/tokens") => Tokens,
            ("POST", "/api/tokens/refresh") => RefreshTokens,
            ("GET", "/api/system/apps") => Apps,
            ("GET", "/api/system/fleet") => Fleet,
            ("GET", "/api/system/fleet/apps") => FleetApps,
            ("GET", "/api/insights/limits") => Limits,
            _ => {
                let parts: Vec<_> = path
                    .strip_prefix("/api/accounts/")
                    .ok_or(AccessError::Forbidden)?
                    .split('/')
                    .collect();
                match (method, parts.as_slice()) {
                    ("PATCH", [s]) => Edit(id(s)?),
                    ("POST", [s, "activate"]) => Activate(id(s)?),
                    ("POST", [s, "refresh"]) => Refresh(id(s)?),
                    ("POST", [s, "use-reset"]) => UseReset(id(s)?),
                    ("POST", [s, "inactive"]) => Inactive(id(s)?),
                    _ => return Err(AccessError::Forbidden),
                }
            }
        })
    }
}

/// A queued action cannot be retargeted or copied after authorization.
pub struct Command {
    device: [u8; 32],
    action: PhoneAction,
    body: Value,
}

struct Session {
    id: String,
    state: SessionState,
}

#[derive(Default)]
pub struct PhoneHandler {
    enabled: bool,
    sessions: HashMap<[u8; 32], Session>,
}

impl PhoneHandler {
    pub fn snapshot(&self) -> PhoneSnapshot {
        let mut sessions: Vec<_> = self
            .sessions
            .iter()
            .map(|(digest, session)| PersistedPhoneSession {
                token_sha256_hex: hex(digest),
                id: session.id.clone(),
                state: session.state,
            })
            .collect();
        sessions.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        PhoneSnapshot {
            enabled: self.enabled,
            sessions,
        }
    }

    pub fn restore(snapshot: PhoneSnapshot) -> Result<Self> {
        let mut sessions = HashMap::new();
        let mut ids = HashSet::new();
        for session in snapshot.sessions {
            let digest = parse_digest(&session.token_sha256_hex)?;
            if session.id.is_empty()
                || !ids.insert(session.id.clone())
                || sessions.contains_key(&digest)
                || (!snapshot.enabled && session.state != SessionState::Revoked)
            {
                return Err(AccessError::InvalidSnapshot);
            }
            sessions.insert(
                digest,
                Session {
                    id: session.id,
                    state: session.state,
                },
            );
        }
        Ok(Self {
            enabled: snapshot.enabled,
            sessions,
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn check_device(&self, token: &DeviceToken) -> Result<()> {
        self.authorize(&token.digest())
    }

    pub fn set_tailnet_access(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            for session in self.sessions.values_mut() {
                session.state = SessionState::Revoked;
            }
        }
    }

    pub fn request_access(&mut self) -> Result<(String, DeviceToken)> {
        if !self.enabled {
            return Err(AccessError::Disabled);
        }
        let token = DeviceToken::generate()?;
        let id = random::<16>()?;
        self.sessions.insert(
            token.digest(),
            Session {
                id: id.clone(),
                state: SessionState::Pending,
            },
        );
        Ok((id, token))
    }

    pub fn sessions(&self) -> impl Iterator<Item = (&str, SessionState)> {
        self.sessions.values().map(|s| (s.id.as_str(), s.state))
    }

    pub fn decide(&mut self, id: &str, decision: SessionState) -> Result<()> {
        use SessionState::*;
        let session = self
            .sessions
            .values_mut()
            .find(|s| s.id == id)
            .ok_or(AccessError::UnknownDevice)?;
        match (session.state, decision) {
            (Pending, Approved | Denied) | (_, Revoked) => session.state = decision,
            _ => return Err(AccessError::Forbidden),
        }
        Ok(())
    }

    fn authorize(&self, device: &[u8; 32]) -> Result<()> {
        if !self.enabled {
            return Err(AccessError::Disabled);
        }
        match self
            .sessions
            .get(device)
            .ok_or(AccessError::UnknownDevice)?
            .state
        {
            SessionState::Pending => Err(AccessError::Pending),
            SessionState::Approved => Ok(()),
            SessionState::Denied => Err(AccessError::Denied),
            SessionState::Revoked => Err(AccessError::Revoked),
        }
    }

    pub fn queue(
        &self,
        token: &DeviceToken,
        method: &str,
        path: &str,
        body: Value,
    ) -> Result<Command> {
        let device = token.digest();
        self.authorize(&device)?;
        Ok(Command {
            device,
            action: PhoneAction::parse(method, path)?,
            body,
        })
    }

    /// The extension receives only a typed action. Refresh and reset actions
    /// must use host harness adapters with their own spending checks.
    pub fn execute(
        &self,
        command: Command,
        service: &mut impl LocalControl,
        extension: impl FnOnce(PhoneAction, Value) -> Result<Value>,
    ) -> Result<Value> {
        self.authorize(&command.device)?;
        use PhoneAction::*;
        let mut local = |method: &str, path: &str| {
            service
                .dispatch(method, path, &command.body)
                .map_err(|_| AccessError::Forbidden)
        };
        // The local CLI accepts fuzzy selectors. A delayed phone command
        // must never be redirected to a different account by prefix matching.
        if let Edit(id) | Activate(id) | Inactive(id) | Refresh(id) | UseReset(id) = &command.action
        {
            let state = local("GET", "/api/state")?;
            if !state["accounts"]
                .as_array()
                .is_some_and(|accounts| accounts.iter().any(|a| a["id"] == id.as_str()))
            {
                return Err(AccessError::Stale);
            }
        }
        match command.action {
            State => {
                let mut value = local("GET", "/api/state")?;
                if let Some(state) = value.as_object_mut() {
                    state.remove("settings");
                }
                Ok(value)
            }
            Edit(id) => local("PATCH", &format!("/api/accounts/{}", id.as_str())),
            Activate(id) => local("POST", &format!("/api/accounts/{}/activate", id.as_str())),
            Inactive(id) => local("POST", &format!("/api/accounts/{}/inactive", id.as_str())),
            action => extension(action, command.body),
        }
    }
}
