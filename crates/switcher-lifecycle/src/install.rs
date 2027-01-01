use crate::files::{self, Fingerprint, Node};
use crate::transaction::{Activity, Change, Store};
use crate::{Error, LocalService, Recovery, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const UNIT: &str = include_str!("../../../packaging/systemd/switcher.service");
pub const SHIM_NAMES: [&str; 8] = [
    "codex",
    "claude",
    "agy",
    "antigravity",
    "grok",
    "opencode",
    "gemini",
    "copilot",
];

#[derive(Clone, Debug)]
pub struct InstallPlan {
    pub(crate) home: PathBuf,
    prefix: PathBuf,
    units: PathBuf,
    pub(crate) state: PathBuf,
}

#[derive(Debug)]
pub struct InstallManifest {
    pub(crate) files: BTreeMap<PathBuf, Fingerprint>,
    pub(crate) update: Value,
}

impl InstallManifest {
    pub fn sha256(&self, path: &Path) -> Option<&str> {
        match self.files.get(path)? {
            Fingerprint::File { sha256, .. } | Fingerprint::Link { sha256, .. } => Some(sha256),
            _ => None,
        }
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.keys().map(PathBuf::as_path)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutostartStatus {
    NotInstalled,
    Disabled,
    Enabled,
    Modified,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub preserved: Vec<PathBuf>,
}

impl InstallPlan {
    pub fn from_env() -> Result<Self> {
        use std::env::var_os;
        let home = PathBuf::from(var_os("HOME").ok_or(Error::Invalid("set HOME"))?);
        let xdg = |key, folder: &str| {
            var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(folder))
        };
        Self::with_xdg(
            home.clone(),
            var_os("SWITCHER_PREFIX").map(PathBuf::from),
            xdg("XDG_CONFIG_HOME", ".config"),
            xdg("XDG_STATE_HOME", ".local/state"),
        )
    }

    pub fn handed_back(&self) -> Result<bool> {
        Ok(!matches!(Node::read(&self.hand_back_path())?, Node::Absent))
    }

    pub fn new(home: impl Into<PathBuf>, prefix: Option<PathBuf>) -> Result<Self> {
        let home = home.into();
        let config = home.join(".config");
        let state = home.join(".local/state");
        Self::with_xdg(home, prefix, config, state)
    }

    pub fn with_xdg(
        home: PathBuf,
        prefix: Option<PathBuf>,
        config_home: PathBuf,
        state_home: PathBuf,
    ) -> Result<Self> {
        let plan = Self {
            prefix: prefix.unwrap_or_else(|| home.join(".local")),
            units: config_home.join("systemd/user"),
            state: state_home.join("switcher/lifecycle"),
            home,
        };
        for path in [&plan.home, &plan.prefix, &plan.units, &plan.state] {
            files::path_text(path)?;
        }
        Ok(plan)
    }

    pub fn binary(&self) -> PathBuf {
        self.prefix.join("bin/switcher")
    }

    pub fn shim_dir(&self) -> PathBuf {
        self.prefix.join("lib/switcher/bin")
    }

    pub fn user_unit(&self) -> PathBuf {
        self.units.join("switcher.service")
    }

    pub fn autostart_link(&self) -> PathBuf {
        self.units.join("default.target.wants/switcher.service")
    }

    pub fn recover(&self, service: &dyn LocalService) -> Result<Recovery> {
        Store::open(&self.state)?.recover(service)
    }

    pub fn manifest(&self) -> Result<Option<InstallManifest>> {
        let Some(store) = Store::open_existing(&self.state)? else {
            return Ok(None);
        };
        store.require_settled()?;
        self.read_manifest(&Node::read(&self.manifest_path())?)
    }

    pub fn install(&self, artifact: &Path, service: &dyn LocalService) -> Result<InstallManifest> {
        let store = Store::ready(&self.state, service)?;
        self.require_managed()?;
        let (before, recorded) = self.load_manifest()?;
        let mut manifest = recorded.unwrap_or_else(|| InstallManifest {
            files: BTreeMap::new(),
            update: Value::Null,
        });
        let mut changes = Vec::new();
        let artifact = Node::file(files::read_artifact(artifact)?, 0o755);
        let binary = self.binary();
        if manifest
            .files
            .get(&binary)
            .is_some_and(|expected| expected != &artifact.fingerprint())
        {
            return Err(Error::Invalid(
                "use a signed update to replace the installed binary",
            ));
        }
        own(&mut manifest, &mut changes, binary, artifact)?;
        for name in SHIM_NAMES {
            own(
                &mut manifest,
                &mut changes,
                self.shim_dir().join(name),
                self.shim()?,
            )?;
        }
        own(
            &mut manifest,
            &mut changes,
            self.user_unit(),
            self.render_unit()?,
        )?;
        let activity = if changes.iter().any(|change| change.path == self.user_unit()) {
            Activity::Reload
        } else {
            Activity::None
        };
        changes.push(self.save_manifest(before, &manifest));
        store.apply(changes, service, activity, |_| {})?;
        Ok(manifest)
    }

    pub fn uninstall(&self, service: &dyn LocalService) -> Result<UninstallReport> {
        let store = Store::ready(&self.state, service)?;
        let (before, Some(manifest)) = self.load_manifest()? else {
            return Ok(UninstallReport::default());
        };
        let mut report = UninstallReport::default();
        let mut changes = Vec::new();
        for (path, expected) in manifest.files {
            let current = Node::read(&path)?;
            if current.fingerprint() == expected {
                changes.push(Change::new(path, current, Node::Absent));
            } else if !matches!(current, Node::Absent) {
                report.preserved.push(path);
            }
        }
        let hand_back_path = self.hand_back_path();
        let hand_back = Node::read(&hand_back_path)?;
        if let Some(record) = hand_back.json()? {
            self.check_layout(&record)?;
            changes.push(Change::new(hand_back_path, hand_back, Node::Absent));
        }
        let activity = if changes.iter().any(|change| change.path == self.user_unit()) {
            Activity::Running {
                before: service.is_running()?,
                after: false,
            }
        } else if changes
            .iter()
            .any(|change| change.path == self.autostart_link())
        {
            Activity::Reload
        } else {
            Activity::None
        };
        changes.push(Change::new(self.manifest_path(), before, Node::Absent));
        store.apply(changes, service, activity, |_| {})?;
        Ok(report)
    }

    pub fn autostart_status(&self) -> Result<AutostartStatus> {
        let Some(store) = Store::open_existing(&self.state)? else {
            return Ok(AutostartStatus::NotInstalled);
        };
        store.require_settled()?;
        self.status(self.load_manifest()?.1.as_ref())
    }

    pub fn set_autostart(
        &self,
        enable: bool,
        service: &dyn LocalService,
    ) -> Result<AutostartStatus> {
        let store = Store::ready(&self.state, service)?;
        self.require_managed()?;
        let (before, Some(mut manifest)) = self.load_manifest()? else {
            return Err(Error::Invalid("Switcher is not installed"));
        };
        let path = self.autostart_link();
        let current = self.status(Some(&manifest))?;
        let mut changes = Vec::new();
        if enable {
            if current == AutostartStatus::Modified {
                let unit = self.user_unit();
                let conflict =
                    if manifest.files.get(&unit) == Some(&Node::read(&unit)?.fingerprint()) {
                        path
                    } else {
                        unit
                    };
                return Err(Error::Conflict(conflict));
            }
            own(
                &mut manifest,
                &mut changes,
                path,
                Node::Link("../switcher.service".into()),
            )?;
        } else {
            let link = Node::read(&path)?;
            match manifest.files.get(&path) {
                Some(expected) if link.fingerprint() == *expected => {
                    manifest.files.remove(&path);
                    changes.push(Change::new(path, link, Node::Absent));
                }
                _ if matches!(link, Node::Absent) => {
                    manifest.files.remove(&path);
                }
                _ => return Err(Error::Conflict(path)),
            }
        }
        let activity = if changes.is_empty() {
            Activity::None
        } else {
            Activity::Reload
        };
        changes.push(self.save_manifest(before, &manifest));
        store.apply(changes, service, activity, |_| {})?;
        self.status(Some(&manifest))
    }

    fn status(&self, manifest: Option<&InstallManifest>) -> Result<AutostartStatus> {
        let Some(manifest) = manifest else {
            return Ok(AutostartStatus::NotInstalled);
        };
        let unit = self.user_unit();
        if manifest.files.get(&unit) != Some(&Node::read(&unit)?.fingerprint()) {
            return Ok(AutostartStatus::Modified);
        }
        let path = self.autostart_link();
        let current = Node::read(&path)?.fingerprint();
        Ok(match manifest.files.get(&path) {
            Some(expected) if *expected == current => AutostartStatus::Enabled,
            None if current == Fingerprint::Absent => AutostartStatus::Disabled,
            _ => AutostartStatus::Modified,
        })
    }

    fn shim(&self) -> Result<Node> {
        Ok(Node::Link(files::path_text(&self.binary())?.into()))
    }

    fn render_unit(&self) -> Result<Node> {
        let binary = files::path_text(&self.binary())?
            .replace('%', "%%")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let marker = self.hand_back_path();
        let marker = files::path_text(&marker)?.replace('%', "%%");
        let mut unit = String::new();
        for line in UNIT.lines() {
            if line.starts_with("ExecStart=") {
                unit.push_str(&line.replace("%h/.local/bin/switcher", &binary));
            } else if line.starts_with("ConditionPathExists=") {
                unit.push_str(
                    &line.replace("%h/.local/state/switcher/lifecycle/hand-back.json", &marker),
                );
            } else {
                unit.push_str(line);
            }
            unit.push('\n');
        }
        Ok(Node::file(unit.into_bytes(), 0o644))
    }

    fn manifest_path(&self) -> PathBuf {
        self.state.join("install.json")
    }

    pub(crate) fn hand_back_path(&self) -> PathBuf {
        self.state.join("hand-back.json")
    }

    pub(crate) fn previous_binary(&self) -> PathBuf {
        self.binary().with_file_name("switcher.prev")
    }

    pub(crate) fn require_managed(&self) -> Result<()> {
        matches!(Node::read(&self.hand_back_path())?, Node::Absent)
            .then_some(())
            .ok_or(Error::Invalid("Switcher is handed back"))
    }

    pub(crate) fn layout(&self) -> Value {
        json!({"prefix": self.prefix, "units": self.units, "home": self.home})
    }

    pub(crate) fn check_layout(&self, record: &Value) -> Result<()> {
        (record["schema"].as_u64() == Some(1) && record["layout"] == self.layout())
            .then_some(())
            .ok_or(Error::Invalid(
                "lifecycle record belongs to a different installation",
            ))
    }

    pub(crate) fn load_manifest(&self) -> Result<(Node, Option<InstallManifest>)> {
        let node = Node::read(&self.manifest_path())?;
        let manifest = self.read_manifest(&node)?;
        Ok((node, manifest))
    }

    fn read_manifest(&self, node: &Node) -> Result<Option<InstallManifest>> {
        let Some(value) = node.json()? else {
            return Ok(None);
        };
        self.check_layout(&value)?;
        let mut allowed = vec![
            self.binary(),
            self.previous_binary(),
            self.user_unit(),
            self.autostart_link(),
        ];
        allowed.extend(SHIM_NAMES.map(|name| self.shim_dir().join(name)));
        let files = value["files"]
            .as_object()
            .ok_or(Error::Invalid("invalid install manifest"))?
            .iter()
            .map(|(path, entry)| {
                let path = PathBuf::from(path);
                let fingerprint = Fingerprint::parse(entry)?;
                if !allowed.contains(&path)
                    || matches!(fingerprint, Fingerprint::Absent | Fingerprint::Other)
                {
                    return Err(Error::Invalid("invalid owned file in install manifest"));
                }
                Ok((path, fingerprint))
            })
            .collect::<Result<_>>()?;
        Ok(Some(InstallManifest {
            files,
            update: value["update"].clone(),
        }))
    }

    pub(crate) fn save_manifest(&self, before: Node, manifest: &InstallManifest) -> Change {
        let files: BTreeMap<_, _> = manifest
            .files
            .iter()
            .map(|(path, fingerprint)| {
                (
                    path.to_str().expect("validated manifest path"),
                    fingerprint.to_json(),
                )
            })
            .collect();
        let record = json!({"schema": 1, "layout": self.layout(), "files": files, "update": manifest.update});
        Change::new(self.manifest_path(), before, files::json_file(&record))
    }
}

fn own(
    manifest: &mut InstallManifest,
    changes: &mut Vec<Change>,
    path: PathBuf,
    desired: Node,
) -> Result<()> {
    let current = Node::read(&path)?;
    let now = current.fingerprint();
    let expected = manifest.files.get(&path).unwrap_or(&Fingerprint::Absent);
    if now != *expected && now != Fingerprint::Absent {
        return Err(Error::Conflict(path));
    }
    let next = desired.fingerprint();
    if now != next {
        changes.push(Change::new(path.clone(), current, desired));
    }
    manifest.files.insert(path, next);
    Ok(())
}
