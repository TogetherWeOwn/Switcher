//! Single-writer local management. No provider transports or credentials.
mod accounts;
mod adapters;
mod codex;
mod desktop;
mod enrollment;
mod harness;
mod http;
mod lifecycle;
mod linux;
mod local_file;
mod remote;
mod skill;
mod telemetry;
mod usage;
use accounts::now;
pub use adapters::antigravity_statusline;
pub use harness::launch_env;
pub use lifecycle::InstallPlan;
use std::path::PathBuf;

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
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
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

// Both the embedded API and HTTP use the same validated routes, including
// phone authorization. HTTP takes the job before releasing the dispatch lock.
type Job = Box<dyn FnOnce(Access<'_>) -> Result<Value> + Send>;

enum Access<'a> {
    Inline(&'a mut Service),
    Shared(&'a std::sync::Mutex<Service>),
}

impl Access<'_> {
    fn with<T>(&mut self, f: impl FnOnce(&mut Service) -> Result<T>) -> Result<T> {
        match self {
            Self::Inline(s) => f(s),
            Self::Shared(m) => f(&mut m.lock().unwrap()),
        }
    }
}

pub struct Service {
    http: bool,
    job: Option<Job>,
    store: StateStore,
    logins: HashMap<String, enrollment::Login>,
    closed_logins: VecDeque<String>,
    quitting: bool,
    awake: linux::AwakeController,
    awake_options: linux::AwakeOptions,
    metrics: linux::MetricsReader,
    remote: remote::Remote,
    desktop: Option<desktop::Desktop>,
    archive: Option<usage::Archive>,
}

// SAFETY: StateStore and Archive uniquely own raw handles to bundled,
// thread-safe SQLite. Statements never escape their synchronous calls.
// Moving ownership between threads is safe, sharing without a mutex is not.
unsafe impl Send for Service {}

impl Service {
    fn submit(
        &mut self,
        job: impl FnOnce(Access<'_>) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        if self.http {
            debug_assert!(self.job.is_none());
            self.job = Some(Box::new(job));
            Ok(Value::Null)
        } else {
            job(Access::Inline(self))
        }
    }

    fn ensure_running(&self) -> Result<()> {
        if self.quitting
            || self
                .store
                .get_settings()?
                .get("handed_back")
                .is_some_and(|s| s == "true")
        {
            return Err(Error::new(409, "Switcher is stopping or handed back"));
        }
        Ok(())
    }

    pub fn new(store: StateStore) -> Self {
        Self {
            store,
            http: false,
            job: None,
            logins: HashMap::new(),
            closed_logins: VecDeque::new(),
            quitting: false,
            awake: linux::AwakeController::default(),
            awake_options: Default::default(),
            metrics: linux::MetricsReader::default(),
            remote: remote::Remote::default(),
            desktop: None,
            archive: None,
        }
    }

    fn home(&self) -> Result<PathBuf> {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| Error::new(409, "set an absolute HOME"))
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
        if method != "GET" && !matches!(target, "/api/handback" | "/api/quit") {
            self.ensure_running()?;
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path.starts_with("/v0/management/") {
            return self.hub(method, path, body);
        }
        if let Some(api) = target.strip_prefix("/phone/") {
            return self.phone_request(None, method, &format!("/{api}"), body.clone());
        }
        let parts: Vec<_> = path
            .strip_prefix("/api/")
            .unwrap_or("")
            .split('/')
            .collect();
        match (method, parts.as_slice()) {
            (_, ["tokens" | "insights", ..]) => self.usage(method, &parts, query, body),
            (_, ["awake" | "system", ..]) => self.linux(method, &parts, body),
            (_, ["remote" | "phone", ..]) => self.sharing(method, &parts, body),
            (_, ["desktop-relay", ..]) | ("POST", ["claude", "sync"]) => {
                self.desktop(method, path, body)
            }
            (_, ["antigravity", "local", rest @ ..]) => self.antigravity(method, rest, body),
            (_, ["autostart" | "cli-setup" | "update" | "handback", ..]) => {
                self.lifecycle(method, &parts, body)
            }
            ("POST", ["usage", "refresh"]) => self.refresh_all(),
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

fn confirmed(body: &Value) -> Result<()> {
    if body["confirmed"] != true {
        return Err("explicit confirmation required".into());
    }
    Ok(())
}

fn missing() -> Error {
    Error::new(404, "unknown management route")
}
