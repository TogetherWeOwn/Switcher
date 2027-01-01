use crate::files::{self, Fingerprint, Node};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Service control for this machine and user. Recovery can repeat each call.
pub trait LocalService {
    fn is_running(&self) -> Result<bool>;
    fn stop(&self) -> Result<()>;
    fn start(&self) -> Result<()>;
    fn reload(&self) -> Result<()>;
}

/// For staging in an isolated home without a running user manager.
pub struct FilesystemOnly;

impl LocalService for FilesystemOnly {
    fn is_running(&self) -> Result<bool> {
        Ok(false)
    }
    fn stop(&self) -> Result<()> {
        Ok(())
    }
    fn start(&self) -> Result<()> {
        Ok(())
    }
    fn reload(&self) -> Result<()> {
        Ok(())
    }
}

pub struct SystemdUser;

impl SystemdUser {
    fn command(args: &[&str]) -> Result<Output> {
        Ok(Command::new("systemctl")
            .arg("--user")
            .args(args)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .output()?)
    }

    fn perform(args: &[&str]) -> Result<()> {
        Self::command(args)?
            .status
            .success()
            .then_some(())
            .ok_or(Error::Service)
    }
}

impl LocalService for SystemdUser {
    fn is_running(&self) -> Result<bool> {
        let output = Self::command(&["is-active", "switcher.service"])?;
        match (output.status.code(), output.stdout.as_slice()) {
            (Some(0), b"active\n" | b"reloading\n" | b"refreshing\n") => Ok(true),
            (Some(3), b"activating\n" | b"deactivating\n") => Ok(true),
            (Some(3 | 4), b"inactive\n" | b"failed\n" | b"unknown\n") => Ok(false),
            _ => Err(Error::Service),
        }
    }

    fn stop(&self) -> Result<()> {
        if self.is_running()? {
            Self::perform(&["stop", "switcher.service"])?;
        }
        Ok(())
    }

    fn start(&self) -> Result<()> {
        Self::perform(&["start", "switcher.service"])
    }

    fn reload(&self) -> Result<()> {
        Self::perform(&["daemon-reload"])
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    pub rolled_back: bool,
    pub preserved: Vec<PathBuf>,
}

pub(crate) struct Store {
    pub(crate) root: PathBuf,
    _lock: File,
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}

impl Store {
    pub(crate) fn require_settled(&self) -> Result<()> {
        matches!(
            Node::read(&self.root.join("transaction/journal.json"))?,
            Node::Absent
        )
        .then_some(())
        .ok_or(Error::Invalid(
            "interrupted lifecycle operation requires recovery",
        ))
    }

    pub(crate) fn open(root: &Path) -> Result<Self> {
        files::exists_dir(root, Some(0o700))?;
        Self::lock(root)
    }

    pub(crate) fn open_existing(root: &Path) -> Result<Option<Self>> {
        if files::exists_dir(root, None)? {
            return Self::lock(root).map(Some);
        }
        Ok(None)
    }

    fn lock(root: &Path) -> Result<Self> {
        let lock = files::open_regular(root)?;
        if lock.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(Error::Conflict(root.to_owned()));
        }
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::Busy,
            TryLockError::Error(error) => error.into(),
        })?;
        Ok(Self {
            root: root.into(),
            _lock: lock,
        })
    }

    pub(crate) fn ready(root: &Path, service: &dyn LocalService) -> Result<Self> {
        let store = Self::open(root)?;
        let recovery = store.recover(service)?;
        if let Some(path) = recovery.preserved.into_iter().next() {
            return Err(Error::Conflict(path));
        }
        Ok(store)
    }

    pub(crate) fn recover(&self, service: &dyn LocalService) -> Result<Recovery> {
        discard(&self.root.join("codex-preview"))?;
        let directory = self.root.join("transaction");
        let journal = directory.join("journal.json");
        let Some(record) = Node::read(&journal)?.json()? else {
            discard(&directory)?;
            return Ok(Recovery::default());
        };
        let persisted = Journal::parse(&record)?;
        let mut recovery = Recovery {
            rolled_back: true,
            preserved: Vec::new(),
        };
        if matches!(
            persisted.service,
            Activity::Running {
                before: false,
                after: true
            }
        ) {
            service.stop()?;
        }
        for (index, change) in persisted.changes.iter().enumerate().rev() {
            let stage = stage_path(&change.path, &persisted.id, index);
            if let Some(path) =
                files::settle_stage(&change.path, &stage, &change.before, &change.after)?
            {
                recovery.preserved.push(path);
                continue;
            }
            let current = Node::read(&change.path)?.fingerprint();
            if current == change.before {
                continue;
            }
            if current != change.after {
                recovery.preserved.push(change.path.clone());
                continue;
            }
            let previous = match &change.before {
                Fingerprint::Absent => Node::Absent,
                Fingerprint::Link { target, .. } => Node::Link(target.clone()),
                Fingerprint::File { mode, .. } => {
                    let bytes = fs::read(directory.join(index.to_string()))?;
                    Node::file(bytes, *mode)
                }
                Fingerprint::Other => return Err(Error::Invalid("invalid rollback fingerprint")),
            };
            if previous.fingerprint() != change.before {
                return Err(Error::Invalid("rollback backup checksum mismatch"));
            }
            let result = files::replace(&change.path, &stage, &change.after, &previous);
            if let Some(path) =
                files::settle_stage(&change.path, &stage, &change.after, &change.before)?
            {
                recovery.preserved.push(path);
            } else {
                match result {
                    Err(Error::Conflict(path)) => recovery.preserved.push(path),
                    outcome => outcome?,
                }
            }
        }
        apply_service(service, persisted.service, false, &recovery.preserved)?;
        complete(&directory, &journal)?;
        Ok(recovery)
    }

    pub(crate) fn apply(
        &self,
        changes: Vec<Change>,
        service: &dyn LocalService,
        activity: Activity,
        mut after_change: impl FnMut(&Path),
    ) -> Result<()> {
        let changes: Vec<_> = changes
            .into_iter()
            .filter(|c| c.before.fingerprint() != c.after.fingerprint())
            .collect();
        if changes.is_empty() && activity == Activity::None {
            return Ok(());
        }
        let directory = self.root.join("transaction");
        let journal = directory.join("journal.json");
        if !matches!(Node::read(&journal)?, Node::Absent) {
            return Err(Error::Invalid(
                "interrupted lifecycle operation requires recovery",
            ));
        }
        discard(&directory)?;
        let id = random_id()?;
        let mut seen = BTreeSet::new();
        let mut saved = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            let path = files::path_text(&change.path)?;
            if !seen.insert(path) || change.path.starts_with(&directory) {
                return Err(Error::Invalid("overlapping transaction paths"));
            }
            let stage = stage_path(&change.path, &id, index);
            for path in [&stage, &stage.with_extension("moved")] {
                if !matches!(Node::read(path)?, Node::Absent) {
                    return Err(Error::Conflict(path.clone()));
                }
            }
            if matches!(change.before, Node::Other) || matches!(change.after, Node::Other) {
                return Err(Error::Conflict(change.path.clone()));
            }
            saved.push(Entry {
                path: change.path.clone(),
                before: change.before.fingerprint(),
                after: change.after.fingerprint(),
            });
        }
        files::exists_dir(&directory, Some(0o700))?;
        for (index, change) in changes.iter().enumerate() {
            if let Node::File { bytes, .. } = &change.before {
                files::write_new(&directory.join(index.to_string()), bytes, 0o600)?;
            }
        }
        let record = Journal {
            id,
            changes: saved,
            service: activity,
        };
        // The journal and all undo data are durable before publishing any change.
        let staged = directory.join("journal.tmp");
        files::write_new(&staged, record.to_json().to_string().as_bytes(), 0o600)?;
        fs::rename(staged, &journal)?;
        files::sync_dir(&directory)?;

        let operation = (|| {
            if matches!(activity, Activity::Running { after: false, .. }) {
                service.stop()?;
            }
            for (index, change) in changes.into_iter().enumerate() {
                let stage = stage_path(&change.path, &record.id, index);
                files::replace(
                    &change.path,
                    &stage,
                    &record.changes[index].before,
                    &change.after,
                )?;
                after_change(&change.path);
            }
            apply_service(service, activity, true, &[])?;
            complete(&directory, &journal)
        })();
        if let Err(operation) = operation {
            return match self.recover(service) {
                Ok(recovery) => Err(recovery
                    .preserved
                    .into_iter()
                    .next()
                    .map_or(operation, Error::Conflict)),
                Err(recovery) => Err(Error::Rollback {
                    operation: Box::new(operation),
                    recovery: Box::new(recovery),
                }),
            };
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    None,
    Reload,
    Running { before: bool, after: bool },
}

fn apply_service(
    service: &dyn LocalService,
    activity: Activity,
    applying: bool,
    preserved: &[PathBuf],
) -> Result<()> {
    match activity {
        Activity::None => (),
        Activity::Reload => service.reload()?,
        Activity::Running { before, after } => {
            service.reload()?;
            let wanted = if applying { after } else { before };
            if wanted {
                // A concurrent edit can make restarting the old service unsafe.
                if preserved.iter().all(|path| {
                    !matches!(
                        path.file_name().and_then(|name| name.to_str()),
                        Some("switcher.service" | "switcher" | "hand-back.json" | "install.json")
                    )
                }) {
                    service.start()?;
                }
            } else {
                service.stop()?;
            }
        }
    }
    Ok(())
}

pub(crate) struct Change {
    pub(crate) path: PathBuf,
    pub(crate) before: Node,
    pub(crate) after: Node,
}

impl Change {
    pub(crate) fn new(path: PathBuf, before: Node, after: Node) -> Self {
        Self {
            path,
            before,
            after,
        }
    }
}

struct Entry {
    path: PathBuf,
    before: Fingerprint,
    after: Fingerprint,
}

struct Journal {
    id: String,
    changes: Vec<Entry>,
    service: Activity,
}

impl Journal {
    fn to_json(&self) -> Value {
        let service = match self.service {
            Activity::None => Value::Null,
            Activity::Reload => json!("reload"),
            Activity::Running { before, after } => json!([before, after]),
        };
        let changes: Vec<_> = self.changes.iter().map(|change| json!({
            "path": change.path, "before": change.before.to_json(), "after": change.after.to_json(),
        })).collect();
        json!({"id": self.id, "changes": changes, "service": service})
    }

    fn parse(record: &Value) -> Result<Self> {
        const INVALID: Error = Error::Invalid("invalid lifecycle journal");
        let id = record["id"]
            .as_str()
            .filter(|id| files::valid_digest(id))
            .ok_or(INVALID)?;
        let mut changes = Vec::new();
        for item in record["changes"].as_array().ok_or(INVALID)? {
            let path = PathBuf::from(item["path"].as_str().ok_or(INVALID)?);
            files::path_text(&path)?;
            changes.push(Entry {
                path,
                before: Fingerprint::parse(item.get("before").ok_or(INVALID)?)?,
                after: Fingerprint::parse(item.get("after").ok_or(INVALID)?)?,
            });
        }
        let service = match &record["service"] {
            Value::Null => Activity::None,
            Value::String(value) if value == "reload" => Activity::Reload,
            Value::Array(values) if values.len() == 2 => Activity::Running {
                before: values[0].as_bool().ok_or(INVALID)?,
                after: values[1].as_bool().ok_or(INVALID)?,
            },
            _ => return Err(INVALID),
        };
        Ok(Self {
            id: id.into(),
            changes,
            service,
        })
    }
}

fn random_id() -> Result<String> {
    let mut random = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(files::digest(&random))
}

fn stage_path(path: &Path, id: &str, index: usize) -> PathBuf {
    path.with_file_name(format!(".switcher-{id}-{index}.tmp"))
}

fn complete(directory: &Path, journal: &Path) -> Result<()> {
    files::remove_if_present(journal)?;
    discard(directory)
}

fn discard(directory: &Path) -> Result<()> {
    match fs::remove_dir_all(directory) {
        Ok(()) => files::sync_dir(directory.parent().expect("transaction parent"))?,
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
