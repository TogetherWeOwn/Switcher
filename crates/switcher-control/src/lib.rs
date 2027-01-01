//! Single-writer local management. No provider transports or credentials.
mod accounts;
mod enrollment;
mod http;
mod local_file;
mod skill;

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io;
use switcher_domain::*;
use switcher_state::{StateError, StateStore, BOOLEAN_SETTINGS};

pub use http::{component, request, serve, LocalToken};

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub message: String,
}

impl Error {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}
impl From<&'static str> for Error {
    fn from(message: &'static str) -> Self {
        Self::new(400, message)
    }
}
impl From<StateError> for Error {
    fn from(e: StateError) -> Self {
        match e {
            StateError::Invalid(msg) => msg.into(),
            StateError::NotFound => Self::new(404, "record not found"),
            StateError::Conflict { .. } => Self::new(409, e.to_string()),
            _ => Self::new(500, "state operation failed"),
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::new(500, e.to_string())
    }
}
type Result<T> = std::result::Result<T, Error>;

fn string(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
        .ok_or_else(|| "expected a nonempty string".into())
}

fn boolean(value: &Value) -> Result<bool> {
    value.as_bool().ok_or_else(|| "expected a boolean".into())
}

pub struct Service {
    store: StateStore,
    logins: HashMap<String, enrollment::Login>,
    closed_logins: VecDeque<String>,
    quitting: bool,
}

impl Service {
    pub fn new(store: StateStore) -> Self {
        Self {
            store,
            logins: HashMap::new(),
            closed_logins: VecDeque::new(),
            quitting: false,
        }
    }

    fn settings(&self) -> Result<Value> {
        let values = self.store.get_settings()?;
        let mut settings = json!({});
        for key in BOOLEAN_SETTINGS {
            settings[key] = json!(values.get(key).is_some_and(|s| s == "true"));
        }
        Ok(settings)
    }

    fn providers(&self) -> Result<Value> {
        let mut providers = Vec::new();
        for (index, (p, hidden, rev)) in self.store.providers()?.into_iter().enumerate() {
            providers.push(json!({
                "id": p.as_str(), "hidden": hidden,
                "sort_order": index, "revision": rev.0
            }));
        }
        Ok(json!(providers))
    }

    pub fn handle(&mut self, method: &str, target: &str, body: &Value) -> Result<Value> {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let parts: Vec<_> = path
            .strip_prefix("/api/")
            .unwrap_or("")
            .split('/')
            .collect();
        match (method, parts.as_slice()) {
            ("GET", ["state"]) => self.state(),
            ("GET", ["state", "changes"]) => Ok(json!({"revision":self.store.revision()?.0})),
            ("GET", ["settings"]) => self.settings(),
            ("PATCH", ["settings"]) => {
                let mut values = Vec::new();
                for (key, value) in body.as_object().ok_or("expected settings object")? {
                    if !BOOLEAN_SETTINGS.contains(&key.as_str()) {
                        return Err("unknown setting".into());
                    }
                    values.push((key.as_str(), boolean(value)?.to_string()));
                }
                if values.is_empty() {
                    return Err("empty settings patch".into());
                }
                self.store.set_settings(&values)?;
                self.settings()
            }
            ("PATCH", ["providers", "order"]) => {
                let order = body
                    .get("order")
                    .unwrap_or(body)
                    .as_array()
                    .ok_or("expected provider order")?;
                let providers = order
                    .iter()
                    .map(|v| Ok(string(v)?.parse()?))
                    .collect::<Result<Vec<_>>>()?;
                self.store.order_providers(&providers)?;
                self.providers()
            }
            ("POST", ["providers", p, action @ ("hide" | "show")]) => {
                self.store.set_hidden(p.parse()?, *action == "hide")?;
                self.providers()
            }
            ("POST", ["accounts"]) => self.add_key(body),
            (_, ["accounts", selector, action @ ..]) => {
                self.account(method, &http::decode(selector)?, action, body)
            }
            (_, ["login", rest @ ..]) => self.login(method, rest, body),
            ("GET", ["agent-skill"]) => {
                let dir = query.strip_prefix("dir=").map(http::decode).transpose()?;
                skill::manage("inspect", dir.as_deref())
            }
            ("POST", ["agent-skill"]) => skill::manage(
                string(&body["action"])?,
                body.get("dir").map(string).transpose()?,
            ),
            ("POST", ["quit"]) => {
                self.logins.clear();
                self.closed_logins.clear();
                self.quitting = true;
                Ok(json!({"status":"stopping"}))
            }
            _ => Err(Error::new(404, "unknown management route")),
        }
    }
}
