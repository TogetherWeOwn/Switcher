#![forbid(unsafe_code)]
//! Claude Desktop routing at a harness control boundary, before any provider
//! bytes exist. No HTTP interception or credential substitution.
pub mod sync;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use switcher_domain::AccountId;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopError {
    UnknownRoute,
    InvalidInput,
    UnknownScope,
    Cancelled,
    Offline,
    RegistryUnavailable,
    LinuxDesktopUnavailable,
    CredentialSubstitutionForbidden,
    IdentityMismatch,
}
pub type Result<T> = std::result::Result<T, DesktopError>;

#[derive(Debug, Eq, PartialEq)]
pub enum Route<'a> {
    Status,
    Start,
    Stop,
    Configure,
    Restore,
    Restart,
    AddScope,
    RemoveScope(&'a str),
    Pin {
        scope: &'a str,
        target: Target<'a>,
        remove: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target<'a> {
    Session(&'a str),
    Conversation(&'a str),
}

fn valid(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
}

impl<'a> Route<'a> {
    pub fn parse(method: &str, path: &'a str) -> Result<Self> {
        let path = path
            .strip_prefix("/api/desktop-relay")
            .ok_or(DesktopError::UnknownRoute)?;
        let parts: Vec<_> = path.split('/').collect();
        Ok(match (method, parts.as_slice()) {
            ("GET", [""]) => Self::Status,
            ("POST", ["", "start"]) => Self::Start,
            ("POST", ["", "stop"]) => Self::Stop,
            ("POST", ["", "configure"]) => Self::Configure,
            ("POST", ["", "restore"]) => Self::Restore,
            ("POST", ["", "restart-desktop"]) => Self::Restart,
            ("POST", ["", "scopes"]) => Self::AddScope,
            ("DELETE", ["", "scopes", scope]) if valid(scope) => Self::RemoveScope(scope),
            ("POST" | "DELETE", ["", "scopes", scope, kind, id, "account"])
                if valid(scope) && valid(id) =>
            {
                let target = match *kind {
                    "sessions" => Target::Session(id),
                    "conversations" => Target::Conversation(id),
                    _ => return Err(DesktopError::UnknownRoute),
                };
                Self::Pin {
                    scope,
                    target,
                    remove: method == "DELETE",
                }
            }
            _ => return Err(DesktopError::UnknownRoute),
        })
    }
}

/// Platform adapters must preserve unrelated settings, compare the expected
/// version on restore and never restart as a side effect of configuration.
pub trait DesktopAdapter {
    fn set_running(&mut self, _enabled: bool) -> Result<()> {
        Err(DesktopError::LinuxDesktopUnavailable)
    }
    fn configure(&mut self) -> Result<()> {
        Err(DesktopError::LinuxDesktopUnavailable)
    }
    fn restore(&mut self) -> Result<()> {
        Err(DesktopError::LinuxDesktopUnavailable)
    }
    fn restart(&mut self) -> Result<()> {
        Err(DesktopError::LinuxDesktopUnavailable)
    }

    /// Return the identity actually reported by the harness. Adapters which
    /// would need to edit requests must refuse the transition.
    fn select_before_request(
        &mut self,
        _chat: &Conversation<'_>,
        _account: &AccountId,
    ) -> Result<AccountId> {
        Err(DesktopError::CredentialSubstitutionForbidden)
    }
}

pub struct LinuxDesktop;
impl DesktopAdapter for LinuxDesktop {}

pub struct Conversation<'a> {
    pub scope: &'a str,
    pub session: &'a str,
    pub conversation: &'a str,
}

#[derive(Clone, Default)]
struct Scope {
    sessions: BTreeMap<String, AccountId>,
    conversations: BTreeMap<String, AccountId>,
}

pub struct Desktop<A = LinuxDesktop> {
    adapter: A,
    storage: Option<sync::SessionSync>,
    running: bool,
    configured: bool,
    scopes: BTreeMap<String, Scope>,
}

impl<A: DesktopAdapter> Desktop<A> {
    pub fn new(adapter: A) -> Self {
        Self {
            adapter,
            storage: None,
            running: false,
            configured: false,
            scopes: BTreeMap::new(),
        }
    }

    /// Reopen the private index and pins without starting or restarting Desktop.
    pub fn open(adapter: A, root: impl AsRef<std::path::Path>) -> Result<Self> {
        fn pins(value: &Value) -> Result<BTreeMap<String, AccountId>> {
            let entries = value.as_object().ok_or(DesktopError::InvalidInput)?;
            entries
                .iter()
                .map(|(key, value)| {
                    let id = value
                        .as_str()
                        .filter(|_| valid(key))
                        .ok_or(DesktopError::InvalidInput)?;
                    Ok((
                        key.clone(),
                        AccountId::new(id).map_err(|_| DesktopError::InvalidInput)?,
                    ))
                })
                .collect()
        }
        let storage =
            sync::SessionSync::open(root).map_err(|_| DesktopError::RegistryUnavailable)?;
        let state = storage
            .read()
            .map_err(|_| DesktopError::RegistryUnavailable)?;
        let mut desktop = Self::new(adapter);
        if let Some(scopes) = state.get("scopes") {
            for scope in scopes.as_array().ok_or(DesktopError::InvalidInput)? {
                let name = scope["scope"]
                    .as_str()
                    .filter(|s| valid(s))
                    .ok_or(DesktopError::InvalidInput)?;
                let saved = Scope {
                    sessions: pins(&scope["sessions"])?,
                    conversations: pins(&scope["conversations"])?,
                };
                if desktop.scopes.insert(name.into(), saved).is_some() {
                    return Err(DesktopError::InvalidInput);
                }
            }
        }
        desktop.storage = Some(storage);
        Ok(desktop)
    }

    pub fn session_sync(&mut self) -> Option<&mut sync::SessionSync> {
        self.storage.as_mut()
    }

    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    pub fn intended_account(&self, chat: &Conversation<'_>) -> Result<Option<&AccountId>> {
        let scope = self
            .scopes
            .get(chat.scope)
            .ok_or(DesktopError::UnknownScope)?;
        Ok(scope
            .conversations
            .get(chat.conversation)
            .or_else(|| scope.sessions.get(chat.session)))
    }

    pub fn prepare(&mut self, chat: &Conversation<'_>) -> Result<Option<AccountId>> {
        if !self.running || !self.configured {
            return Err(DesktopError::Offline);
        }
        let Some(account) = self.intended_account(chat)?.cloned() else {
            return Ok(None);
        };
        let observed = self.adapter.select_before_request(chat, &account)?;
        if observed != account {
            return Err(DesktopError::IdentityMismatch);
        }
        Ok(Some(observed))
    }

    pub fn handle(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let route = Route::parse(method, path)?;
        if matches!(route, Route::Configure | Route::Restore | Route::Restart)
            && body["confirmed"] != true
        {
            return Err(DesktopError::Cancelled);
        }
        let previous = (self.storage.is_some()
            && matches!(
                route,
                Route::AddScope | Route::RemoveScope(_) | Route::Pin { .. }
            ))
        .then(|| self.scopes.clone());
        match route {
            Route::Status => (),
            Route::Start | Route::Stop => {
                let enabled = route == Route::Start;
                if self.running != enabled {
                    self.adapter.set_running(enabled)?;
                    self.running = enabled;
                }
            }
            Route::Configure => {
                if !self.configured {
                    self.adapter.configure()?;
                    self.configured = true;
                }
            }
            Route::Restore => {
                if self.configured {
                    self.adapter.restore()?;
                    self.configured = false;
                }
            }
            Route::Restart => self.adapter.restart()?,
            Route::AddScope => {
                let name = body["scope"]
                    .as_str()
                    .filter(|s| valid(s))
                    .ok_or(DesktopError::InvalidInput)?;
                self.scopes.entry(name.into()).or_default();
            }
            Route::RemoveScope(name) => {
                self.scopes.remove(name).ok_or(DesktopError::UnknownScope)?;
            }
            Route::Pin {
                scope,
                target,
                remove,
            } => {
                let scope = self
                    .scopes
                    .get_mut(scope)
                    .ok_or(DesktopError::UnknownScope)?;
                let (pins, key) = match target {
                    Target::Session(key) => (&mut scope.sessions, key),
                    Target::Conversation(key) => (&mut scope.conversations, key),
                };
                if remove {
                    pins.remove(key);
                } else {
                    let account = body["account_id"]
                        .as_str()
                        .ok_or(DesktopError::InvalidInput)?;
                    pins.insert(
                        key.into(),
                        AccountId::new(account).map_err(|_| DesktopError::InvalidInput)?,
                    );
                }
            }
        }
        fn view(pins: &BTreeMap<String, AccountId>) -> BTreeMap<&String, &str> {
            pins.iter()
                .map(|(key, id)| (key, id.as_str()))
                .collect::<BTreeMap<_, _>>()
        }
        let scopes = self.scopes.iter().map(|(name,s)|json!({
            "scope": name, "sessions":view(&s.sessions), "conversations":view(&s.conversations)
        })).collect::<Vec<_>>();
        if let (Some(storage), Some(previous)) = (&self.storage, previous) {
            let result = storage.read().and_then(|mut data| {
                data["scopes"] = json!(scopes);
                storage.save(data)
            });
            if result.is_err() {
                self.scopes = previous;
                return Err(DesktopError::RegistryUnavailable);
            }
        }
        Ok(
            json!({"running": self.running, "configured":self.configured,"scopes":scopes,
            "native_linux_session_index": false, "credential_substitution":false}),
        )
    }
}
