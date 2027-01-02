//! A Switcher-owned Linux session index. Only IDs and local references are
//! tracked. No Mac database access, message copying or changes to originals.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub type Index = BTreeMap<String, String>;

#[derive(Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Prepared,
    Applied,
}

pub struct SessionSync {
    root: PathBuf,
    _lock: File,
}

impl Drop for SessionSync {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

const INDEX: &str = "session-index.json";

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid session index or sync phase",
    )
}

fn index(value: &Value) -> io::Result<Index> {
    serde_json::from_value(value.clone()).map_err(|_| invalid())
}

impl SessionSync {
    /// Use a private, dedicated Switcher directory. A single atomic snapshot
    /// keeps the visible index, prior version and pending work together.
    pub fn open(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref().to_owned();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("sync.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let sync = Self { root, _lock: lock };
        sync.read()?;
        Ok(sync)
    }

    pub(super) fn read(&self) -> io::Result<Value> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join(INDEX))
        {
            Ok(f) if f.metadata()?.is_file() => f,
            Ok(_) => return Err(invalid()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"index":{}, "backup":null, "pending":null}))
            }
            Err(e) => return Err(e),
        };
        let state: Value = serde_json::from_reader(file)?;
        index(&state["index"])?;
        for key in ["backup", "pending"] {
            if !state[key].is_null() {
                index(&state[key])?;
            }
        }
        if !state["pending"].is_null()
            && (state["backup"].is_null()
                || (state["index"] != state["backup"] && state["index"] != state["pending"]))
        {
            return Err(invalid());
        }
        Ok(state)
    }

    pub(super) fn save(&self, state: Value) -> io::Result<()> {
        let temp = self.root.join("session-index.next");
        // A crash before rename leaves an unpublished staging file.
        match fs::remove_file(&temp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => (),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&serde_json::to_vec(&state)?)?;
        file.sync_all()?;
        fs::rename(temp, self.root.join(INDEX))?;
        File::open(&self.root)?.sync_all()
    }

    pub fn sessions(&self) -> io::Result<Index> {
        index(&self.read()?["index"])
    }

    pub fn phase(&self) -> io::Result<Phase> {
        let state = self.read()?;
        Ok(if state["pending"].is_null() {
            Phase::Idle
        } else if state["index"] == state["pending"] {
            Phase::Applied
        } else {
            Phase::Prepared
        })
    }

    /// Merge discoveries without replacing an existing session's origin.
    pub fn prepare(&mut self, discoveries: &Index, confirmed: bool) -> io::Result<bool> {
        if !confirmed {
            return Ok(false);
        }
        let mut state = self.read()?;
        if !state["pending"].is_null() {
            return Err(invalid());
        }
        let mut updated = index(&state["index"])?;
        for (id, origin) in discoveries {
            if id.trim().is_empty()
                || origin.trim().is_empty()
                || updated.get(id).is_some_and(|old| old != origin)
            {
                return Err(invalid());
            }
            updated.insert(id.clone(), origin.clone());
        }
        if json!(updated) == state["index"] {
            return Ok(false);
        }
        state["backup"] = state["index"].clone();
        state["pending"] = json!(updated);
        self.save(state)?;
        Ok(true)
    }

    pub fn apply(&mut self) -> io::Result<()> {
        let mut state = self.read()?;
        if state["pending"].is_null() {
            return Err(invalid());
        }
        state["index"] = state["pending"].clone();
        self.save(state)
    }

    pub fn finish(&mut self) -> io::Result<()> {
        let mut state = self.read()?;
        if state["index"] != state["pending"] {
            return Err(invalid());
        }
        state["pending"] = Value::Null;
        self.save(state)
    }

    /// Also rolls back a prepared or applied sync after process interruption.
    pub fn restore(&mut self, confirmed: bool) -> io::Result<bool> {
        if !confirmed {
            return Ok(false);
        }
        let mut state = self.read()?;
        if state["backup"].is_null() {
            return Ok(false);
        }
        state["index"] = state["backup"].take();
        state["pending"] = Value::Null;
        self.save(state)?;
        Ok(true)
    }
}
