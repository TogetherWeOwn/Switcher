//! Switcher-owned Linux Desktop pin store and local session index.
use super::*;
use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, OpenOptions};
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

fn err_in() -> Error {
    Error::new(400, "Desktop: InvalidInput")
}
fn err_reg() -> Error {
    Error::new(409, "Desktop: RegistryUnavailable")
}
fn parse_index(v: &Value) -> Result<BTreeMap<String, String>> {
    serde_json::from_value(v.clone()).map_err(|_| err_reg())
}
fn parse_pins(v: &Value) -> Result<BTreeMap<String, AccountId>> {
    v.as_object()
        .ok_or_else(err_in)?
        .iter()
        .map(|(k, v)| {
            let id = v.as_str().filter(|_| valid(k)).ok_or_else(err_in)?;
            Ok((k.clone(), AccountId::new(id).map_err(|_| err_in())?))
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
            .map_err(|_| err_reg())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("sync.lock"))
            .map_err(|_| err_reg())?;
        lock.try_lock().map_err(|_| err_reg())?;
        let mut desktop = Self {
            root,
            _lock: lock,
            scopes: BTreeMap::new(),
        };
        if let Some(scopes) = desktop.read()?.get("scopes") {
            for scope in scopes.as_array().ok_or_else(err_in)? {
                let name = scope["scope"]
                    .as_str()
                    .filter(|s| valid(s))
                    .ok_or_else(err_in)?;
                let saved = Scope {
                    sessions: parse_pins(&scope["sessions"])?,
                    conversations: parse_pins(&scope["conversations"])?,
                };
                if desktop.scopes.insert(name.into(), saved).is_some() {
                    return Err(err_in());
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
            Ok(f) if f.metadata().map_err(|_| err_reg())?.is_file() => f,
            Ok(_) => return Err(err_reg()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"index":{}, "backup":null}));
            }
            Err(_) => return Err(err_reg()),
        };
        let state: Value = serde_json::from_reader(file).map_err(|_| err_reg())?;
        parse_index(&state["index"])?;
        if !state["backup"].is_null() {
            parse_index(&state["backup"])?;
        }
        Ok(state)
    }

    fn save(&self, state: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(state).map_err(|_| err_reg())?;
        local_file::StagedFile::write(&self.root, &bytes, 0o600)
            .and_then(|s| s.replace(&self.root.join(INDEX)))
            .map_err(|_| err_reg())
    }

    fn scopes_json(&self) -> Value {
        fn view(pins: &BTreeMap<String, AccountId>) -> BTreeMap<&String, &str> {
            pins.iter().map(|(k, id)| (k, id.as_str())).collect()
        }
        json!(self
            .scopes
            .iter()
            .map(|(n, s)| json!({"scope": n, "sessions": view(&s.sessions), "conversations": view(&s.conversations)}))
            .collect::<Vec<_>>())
    }

    pub(super) fn handle(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let parts: Vec<_> = path
            .strip_prefix("/api/desktop-relay")
            .ok_or_else(|| Error::new(404, "Desktop: UnknownRoute"))?
            .split('/')
            .collect();
        let (mut persist, previous) = (false, self.scopes.clone());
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
                    .ok_or_else(err_in)?;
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
                    let acct = body["account_id"].as_str().ok_or_else(err_in)?;
                    pins.insert((*id).into(), AccountId::new(acct).map_err(|_| err_in())?);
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
                return Err(err_reg());
            }
        }
        Ok(json!({
            "running": false, "configured": false, "scopes": scopes,
            "native_linux_session_index": false, "credential_substitution": false,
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
            let raw = body.get("sessions").cloned().ok_or_else(|| {
                Error::new(
                    409,
                    "native Linux Desktop discovery unavailable, supply local session references",
                )
            })?;
            let discoveries: BTreeMap<String, String> =
                serde_json::from_value(raw).map_err(|_| "invalid session index")?;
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
        Ok(json!({
            "changed": changed,
            "sessions": parse_index(&state["index"])?.len(),
            "native_linux_session_index": false,
        }))
    }
}
