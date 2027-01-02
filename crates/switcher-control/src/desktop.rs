//! Switcher-owned Linux Desktop pin store and local session index.
use super::*;
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

const INDEX: &str = "session-index.json";

#[derive(Clone, Default)]
struct Scope {
    sessions: BTreeMap<String, AccountId>,
    conversations: BTreeMap<String, AccountId>,
}

pub(super) struct Desktop {
    root: PathBuf,
    _lock: File,
    scopes: BTreeMap<String, Scope>,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

fn valid(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
}

fn invalid_input() -> Error {
    Error::new(400, "Desktop: InvalidInput")
}

fn registry_unavailable() -> Error {
    Error::new(409, "Desktop: RegistryUnavailable")
}

fn parse_index(value: &Value) -> Result<BTreeMap<String, String>> {
    serde_json::from_value(value.clone()).map_err(|_| registry_unavailable())
}

fn parse_pins(value: &Value) -> Result<BTreeMap<String, AccountId>> {
    value
        .as_object()
        .ok_or_else(invalid_input)?
        .iter()
        .map(|(k, v)| {
            let id = v.as_str().filter(|_| valid(k)).ok_or_else(invalid_input)?;
            Ok((k.clone(), AccountId::new(id).map_err(|_| invalid_input())?))
        })
        .collect()
}

impl Desktop {
    pub(super) fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_owned();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .map_err(|_| registry_unavailable())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("sync.lock"))
            .map_err(|_| registry_unavailable())?;
        lock.try_lock().map_err(|_| registry_unavailable())?;
        let mut desktop = Self {
            root,
            _lock: lock,
            scopes: BTreeMap::new(),
        };
        let state = desktop.read()?;
        if let Some(scopes) = state.get("scopes") {
            for scope in scopes.as_array().ok_or_else(invalid_input)? {
                let name = scope["scope"]
                    .as_str()
                    .filter(|s| valid(s))
                    .ok_or_else(invalid_input)?;
                let saved = Scope {
                    sessions: parse_pins(&scope["sessions"])?,
                    conversations: parse_pins(&scope["conversations"])?,
                };
                if desktop.scopes.insert(name.into(), saved).is_some() {
                    return Err(invalid_input());
                }
            }
        }
        Ok(desktop)
    }

    fn read(&self) -> Result<Value> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(INDEX))
        {
            Ok(f) if f.metadata().map_err(|_| registry_unavailable())?.is_file() => f,
            Ok(_) => return Err(registry_unavailable()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"index":{}, "backup":null}))
            }
            Err(_) => return Err(registry_unavailable()),
        };
        let state: Value = serde_json::from_reader(file).map_err(|_| registry_unavailable())?;
        parse_index(&state["index"])?;
        if !state["backup"].is_null() {
            parse_index(&state["backup"])?;
        }
        Ok(state)
    }

    fn save(&self, state: &Value) -> Result<()> {
        let temp = self.root.join("session-index.next");
        match fs::remove_file(&temp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(registry_unavailable()),
            _ => (),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|_| registry_unavailable())?;
        file.write_all(&serde_json::to_vec(state).map_err(|_| registry_unavailable())?)
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::rename(&temp, self.root.join(INDEX)))
            .and_then(|_| File::open(&self.root)?.sync_all())
            .map_err(|_| registry_unavailable())
    }

    fn scopes_json(&self) -> Value {
        fn view(pins: &BTreeMap<String, AccountId>) -> BTreeMap<&String, &str> {
            pins.iter().map(|(k, id)| (k, id.as_str())).collect()
        }
        json!(self
            .scopes
            .iter()
            .map(|(name, s)| json!({
                "scope": name,
                "sessions": view(&s.sessions),
                "conversations": view(&s.conversations),
            }))
            .collect::<Vec<_>>())
    }

    pub(super) fn handle(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let Some(rest) = path.strip_prefix("/api/desktop-relay") else {
            return Err(Error::new(404, "Desktop: UnknownRoute"));
        };
        let parts: Vec<_> = rest.split('/').collect();
        let mut persist = false;
        let previous = self.scopes.clone();
        match (method, parts.as_slice()) {
            ("GET", [""]) | ("POST", ["", "stop"]) => (),
            ("POST", ["", "start"]) => {
                return Err(Error::new(409, "Desktop: LinuxDesktopUnavailable"))
            }
            ("POST", ["", "configure" | "restore" | "restart-desktop"]) => {
                if body["confirmed"] != true {
                    return Err(Error::new(409, "Desktop: Cancelled"));
                }
                if parts[1] != "restore" {
                    return Err(Error::new(409, "Desktop: LinuxDesktopUnavailable"));
                }
            }
            ("POST", ["", "scopes"]) => {
                let name = body["scope"]
                    .as_str()
                    .filter(|s| valid(s))
                    .ok_or_else(invalid_input)?;
                self.scopes.entry(name.into()).or_default();
                persist = true;
            }
            ("DELETE", ["", "scopes", scope]) if valid(scope) => {
                self.scopes
                    .remove(*scope)
                    .ok_or_else(|| Error::new(404, "Desktop: UnknownScope"))?;
                persist = true;
            }
            ("POST" | "DELETE", ["", "scopes", scope, kind, id, "account"])
                if valid(scope) && valid(id) =>
            {
                let entry = self
                    .scopes
                    .get_mut(*scope)
                    .ok_or_else(|| Error::new(404, "Desktop: UnknownScope"))?;
                let pins = match *kind {
                    "sessions" => &mut entry.sessions,
                    "conversations" => &mut entry.conversations,
                    _ => return Err(Error::new(404, "Desktop: UnknownRoute")),
                };
                if method == "DELETE" {
                    pins.remove(*id);
                } else {
                    let account = body["account_id"].as_str().ok_or_else(invalid_input)?;
                    pins.insert(
                        (*id).into(),
                        AccountId::new(account).map_err(|_| invalid_input())?,
                    );
                }
                persist = true;
            }
            _ => return Err(Error::new(404, "Desktop: UnknownRoute")),
        }
        let scopes = self.scopes_json();
        if persist {
            let saved = self.read().and_then(|mut data| {
                data["scopes"] = scopes.clone();
                self.save(&data)
            });
            if saved.is_err() {
                self.scopes = previous;
                return Err(registry_unavailable());
            }
        }
        Ok(json!({
            "running": false,
            "configured": false,
            "scopes": scopes,
            "native_linux_session_index": false,
            "credential_substitution": false,
        }))
    }

    pub(super) fn sync(&mut self, body: &Value) -> Result<Value> {
        confirmed(body)?;
        let mut state = self.read()?;
        let changed = if body["restore"] == true {
            if state["backup"].is_null() {
                false
            } else {
                state["index"] = state["backup"].take();
                self.save(&state)?;
                true
            }
        } else {
            let discoveries: BTreeMap<String, String> = serde_json::from_value(
                body.get("sessions").cloned().ok_or_else(|| {
                    Error::new(
                        409,
                        "native Linux Desktop discovery unavailable, supply local session references",
                    )
                })?,
            )
            .map_err(|_| "invalid session index")?;
            let mut updated = parse_index(&state["index"])?;
            for (id, origin) in discoveries {
                if id.trim().is_empty()
                    || origin.trim().is_empty()
                    || updated.get(&id).is_some_and(|old| old != &origin)
                {
                    return Err(Error::new(500, "invalid session index or sync phase"));
                }
                updated.insert(id, origin);
            }
            let next = json!(updated);
            if next == state["index"] {
                false
            } else {
                state["backup"] = state["index"].clone();
                state["index"] = next;
                self.save(&state)?;
                true
            }
        };
        let count = parse_index(&state["index"])?.len();
        Ok(json!({
            "changed": changed,
            "sessions": count,
            "native_linux_session_index": false,
        }))
    }
}
