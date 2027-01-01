use crate::files::{self, Fingerprint, Node};
use crate::transaction::{Activity, Change, Store};
use crate::{Error, InstallPlan, LocalService, Result, SHIM_NAMES};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use switcher_domain::AccountId;
use switcher_harness_codex::setup::{self, AuthStore, ConfigStatus, HandBack};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    Preview,
    Confirmed,
}

#[derive(Clone, Debug)]
pub struct CodexSelection {
    account: AccountId,
    profile: PathBuf,
}

impl CodexSelection {
    /// The caller supplies the authorized selection and its local profile root.
    pub fn new(account: AccountId, profile_root: PathBuf) -> Result<Self> {
        files::path_text(&profile_root)?;
        let mut components = Path::new(account.as_str()).components();
        if !matches!(components.next(), Some(Component::Normal(name)) if name == account.as_str())
            || components.next().is_some()
        {
            return Err(Error::Invalid("invalid Codex profile directory name"));
        }
        Self::from_profile(account.clone(), profile_root.join(account.as_str()))
    }

    pub fn from_profile(account: AccountId, profile: PathBuf) -> Result<Self> {
        files::path_text(&profile)?;
        Ok(Self { account, profile })
    }

    fn login(&self) -> PathBuf {
        self.profile.join("auth.json")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginOutcome {
    Preserved,
    Transferred,
    NoSelection,
    NoInstallation,
    NoFileLogin,
    Ineligible(AuthStore),
}

impl LoginOutcome {
    fn name(self) -> &'static str {
        match self {
            Self::Preserved => "preserved",
            Self::Transferred => "transferred",
            Self::NoSelection => "no-selection",
            Self::NoInstallation => "no-installation",
            Self::NoFileLogin => "no-file-login",
            Self::Ineligible(AuthStore::Keyring) => "keyring",
            Self::Ineligible(AuthStore::Auto) => "auto",
            Self::Ineligible(_) => "unknown",
        }
    }

    fn parse(name: &Value) -> Result<Self> {
        Ok(match name.as_str() {
            Some("preserved") => Self::Preserved,
            Some("transferred") => Self::Transferred,
            Some("no-selection") => Self::NoSelection,
            Some("no-installation") => Self::NoInstallation,
            Some("no-file-login") => Self::NoFileLogin,
            Some("keyring") => Self::Ineligible(AuthStore::Keyring),
            Some("auto") => Self::Ineligible(AuthStore::Auto),
            Some("unknown") => Self::Ineligible(AuthStore::Unknown),
            _ => return Err(Error::Invalid("invalid hand-back login outcome")),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct HandBackReport {
    pub handed_back: bool,
    pub codex_login: LoginOutcome,
    /// Files that differed from the recorded state and were kept.
    pub external_edits: Vec<PathBuf>,
}

pub struct HandBackManager<'a> {
    plan: &'a InstallPlan,
    service: &'a dyn LocalService,
    native: PathBuf,
}

impl<'a> HandBackManager<'a> {
    pub fn new(plan: &'a InstallPlan, service: &'a dyn LocalService) -> Self {
        Self {
            plan,
            service,
            native: plan.home.join(".codex"),
        }
    }

    pub fn with_codex_home(mut self, native: PathBuf) -> Result<Self> {
        files::path_text(&native)?;
        if !native.starts_with(&self.plan.home) || native == self.plan.home {
            return Err(Error::Invalid(
                "expected a local Codex home within the user home",
            ));
        }
        self.native = native;
        Ok(self)
    }

    pub fn hand_back(
        &self,
        confirmation: Confirmation,
        selection: Option<&CodexSelection>,
    ) -> Result<HandBackReport> {
        confirm(confirmation)?;
        let store = Store::ready(&self.plan.state, self.service)?;
        let record_path = self.plan.hand_back_path();
        let marker = Node::read(&record_path)?;
        if let Some(record) = marker.json()? {
            self.check_record(&record)?;
            return self.report(&record, true);
        }
        let (manifest_file, Some(mut manifest)) = self.plan.load_manifest()? else {
            return Err(Error::Invalid("Switcher is not installed"));
        };
        let mut changes = Vec::new();
        let mut suspended = BTreeMap::new();
        let mut preserved = BTreeMap::new();
        for path in self.suspendable() {
            let Some(expected) = manifest.files.get(&path) else {
                continue;
            };
            let current = Node::read(&path)?;
            if current.fingerprint() == *expected {
                suspended.insert(path.clone(), expected.to_json());
                manifest.files.remove(&path);
                changes.push(Change::new(path, current, Node::Absent));
            } else {
                preserved.insert(path, expected.to_json());
            }
        }

        let config_path = self.native.join("config.toml");
        let config = Node::read(&config_path)?;
        let clean = self.preview_config(&config, false)?;
        let config_fingerprint = clean.fingerprint();
        let backup = match &config {
            Node::File { bytes, mode } if config.fingerprint() != config_fingerprint => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| Error::Invalid("invalid Codex config encoding"))?;
                json!({"text": text, "mode": mode, "fingerprint": config.fingerprint().to_json()})
            }
            _ => Value::Null,
        };
        let auth_path = self.native.join("auth.json");
        let auth = Node::read(&auth_path)?;
        let (outcome, transfer) = self.login(&auth, selection)?;
        let auth_fingerprint = transfer.as_ref().unwrap_or(&auth).fingerprint();
        changes.push(Change::new(config_path, config, clean));
        if let Some(transfer) = transfer {
            changes.push(Change::new(auth_path, auth, transfer));
        }

        let running = self.service.is_running()?;
        let record = json!({
            "schema": 1, "layout": self.plan.layout(), "codex_home": self.native,
            "was_running": running, "suspended": suspended, "preserved": preserved,
            "codex_config": config_fingerprint.to_json(), "config_backup": backup,
            "codex_login": outcome.name(), "auth": auth_fingerprint.to_json(),
        });
        changes.push(self.plan.save_manifest(manifest_file, &manifest));
        changes.push(Change::new(record_path, marker, files::json_file(&record)));
        store.apply(
            changes,
            self.service,
            Activity::Running {
                before: running,
                after: false,
            },
            |_| {},
        )?;
        self.report(&record, true)
    }

    /// Reapply the local setup. Edits to the native config become the new
    /// baseline for a future hand-back. Native logins remain in the harness.
    pub fn reenable(&self, confirmation: Confirmation) -> Result<Option<HandBackReport>> {
        confirm(confirmation)?;
        let store = Store::ready(&self.plan.state, self.service)?;
        let record_path = self.plan.hand_back_path();
        let marker = Node::read(&record_path)?;
        let Some(record) = marker.json()? else {
            return Ok(None);
        };
        self.check_record(&record)?;
        let report = self.report(&record, false)?;
        let (before, Some(mut manifest)) = self.plan.load_manifest()? else {
            return Err(Error::Invalid("Switcher is not installed"));
        };
        let mut changes = Vec::new();
        let suspended = record["suspended"]
            .as_object()
            .ok_or(Error::Invalid("invalid suspended files"))?;
        for path in self.suspendable() {
            let Some(value) = suspended.get(files::path_text(&path)?) else {
                continue;
            };
            let previous = Fingerprint::parse(value)?;
            let Fingerprint::Link { target, .. } = &previous else {
                return Err(Error::Invalid("invalid suspended symlink"));
            };
            let expected = if path == self.plan.autostart_link() {
                PathBuf::from("../switcher.service")
            } else {
                self.plan.binary()
            };
            if Path::new(target) != expected {
                return Err(Error::Invalid("invalid suspended symlink target"));
            }
            if matches!(Node::read(&path)?, Node::Absent) {
                changes.push(Change::new(
                    path.clone(),
                    Node::Absent,
                    Node::Link(target.clone()),
                ));
                manifest.files.insert(path, previous);
            }
        }
        if !record["config_backup"].is_null() {
            let path = self.native.join("config.toml");
            let current = Node::read(&path)?;
            let restored = if current.fingerprint() == Fingerprint::parse(&record["codex_config"])?
            {
                parse_config_backup(&record["config_backup"])?
            } else {
                self.preview_config(&current, true)?
            };
            changes.push(Change::new(path, current, restored));
        }

        let running = record["was_running"]
            .as_bool()
            .ok_or(Error::Invalid("invalid hand-back service state"))?;
        if running {
            let unit = self.plan.user_unit();
            let binary = self.plan.binary();
            for path in [unit, binary] {
                if manifest.files.get(&path) != Some(&Node::read(&path)?.fingerprint()) {
                    return Err(Error::Conflict(path));
                }
            }
        }
        changes.push(self.plan.save_manifest(before, &manifest));
        changes.push(Change::new(record_path, marker, Node::Absent));
        store.apply(
            changes,
            self.service,
            Activity::Running {
                before: false,
                after: running,
            },
            |_| {},
        )?;
        Ok(Some(report))
    }

    fn check_record(&self, record: &Value) -> Result<()> {
        self.plan.check_layout(record)?;
        if record["codex_home"].as_str() != self.native.to_str() {
            return Err(Error::Invalid(
                "hand-back belongs to a different Codex home",
            ));
        }
        Ok(())
    }

    fn suspendable(&self) -> impl Iterator<Item = PathBuf> + '_ {
        SHIM_NAMES
            .into_iter()
            .map(|name| self.plan.shim_dir().join(name))
            .chain(std::iter::once(self.plan.autostart_link()))
    }

    fn report(&self, record: &Value, handed_back: bool) -> Result<HandBackReport> {
        let mut edits = Vec::new();
        for (path, expected) in [
            (
                self.native.join("config.toml"),
                Fingerprint::parse(&record["codex_config"])?,
            ),
            (
                self.native.join("auth.json"),
                Fingerprint::parse(&record["auth"])?,
            ),
        ] {
            if Node::read(&path)?.fingerprint() != expected {
                edits.push(path);
            }
        }
        let suspended = record["suspended"]
            .as_object()
            .ok_or(Error::Invalid("invalid suspended files"))?;
        let preserved = record["preserved"]
            .as_object()
            .ok_or(Error::Invalid("invalid preserved files"))?;
        for path in self.suspendable() {
            let key = files::path_text(&path)?;
            let expected = if suspended.contains_key(key) {
                Fingerprint::Absent
            } else if let Some(expected) = preserved.get(key) {
                Fingerprint::parse(expected)?
            } else {
                continue;
            };
            if Node::read(&path)?.fingerprint() != expected {
                edits.push(path);
            }
        }
        Ok(HandBackReport {
            handed_back,
            codex_login: LoginOutcome::parse(&record["codex_login"])?,
            external_edits: edits,
        })
    }

    fn login(
        &self,
        native: &Node,
        selected: Option<&CodexSelection>,
    ) -> Result<(LoginOutcome, Option<Node>)> {
        if !matches!(native, Node::Absent) {
            return Ok((LoginOutcome::Preserved, None));
        }
        let eligible = setup::hand_back(&self.native, selected.map(|s| &s.account))?;
        let outcome = match eligible {
            HandBack::PreserveExisting => LoginOutcome::Preserved,
            HandBack::NoInstallation => LoginOutcome::NoInstallation,
            HandBack::NoSelection => LoginOutcome::NoSelection,
            HandBack::Ineligible(store) => LoginOutcome::Ineligible(store),
            HandBack::Eligible(_) => {
                let path = selected.expect("eligible selection").login();
                if let Node::File { bytes, .. } = Node::read(&path)? {
                    if !bytes.is_empty() {
                        return Ok((LoginOutcome::Transferred, Some(Node::file(bytes, 0o600))));
                    }
                }
                LoginOutcome::NoFileLogin
            }
        };
        Ok((outcome, None))
    }

    fn preview_config(&self, original: &Node, enable: bool) -> Result<Node> {
        if !enable && matches!(original, Node::Absent) {
            return Ok(Node::Absent);
        }
        let scratch = self.plan.state.join("codex-preview");
        files::exists_dir(&scratch, Some(0o700))?;
        let scratch = Scratch(scratch);
        let path = scratch.0.join("config.toml");
        let mode = match original {
            Node::File { bytes, mode } => {
                files::write_new(&path, bytes, 0o600)?;
                *mode
            }
            Node::Absent => 0o600,
            _ => return Err(Error::Conflict(self.native.join("config.toml"))),
        };

        if enable {
            // Keep the new native selector as the baseline for the next hand-back.
            setup::install_config(&scratch.0)?;
        } else if setup::inspect_config(&scratch.0)? == ConfigStatus::LegacySwitcherPresent {
            setup::remove_legacy(&scratch.0)?;
        } else {
            setup::restore_config(&scratch.0)?;
        }
        match Node::read(&path)? {
            Node::File { bytes, .. } => Ok(Node::file(bytes, mode)),
            Node::Absent => Ok(Node::Absent),
            _ => Err(Error::Invalid("invalid Codex config preview")),
        }
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parse_config_backup(value: &Value) -> Result<Node> {
    const INVALID: Error = Error::Invalid("invalid Codex config backup");
    let text = value["text"].as_str().ok_or(INVALID)?;
    let mode = value["mode"]
        .as_u64()
        .filter(|mode| *mode <= 0o7777)
        .ok_or(INVALID)?;
    let original = Node::file(text.as_bytes(), mode as u32);
    if original.fingerprint() != Fingerprint::parse(&value["fingerprint"])? {
        return Err(INVALID);
    }
    Ok(original)
}

fn confirm(confirmation: Confirmation) -> Result<()> {
    (confirmation == Confirmation::Confirmed)
        .then_some(())
        .ok_or(Error::ConfirmationRequired)
}
