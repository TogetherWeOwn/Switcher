use crate::files::{self, Node};
use crate::transaction::{Activity, Change, Store};
use crate::{Error, InstallManifest, InstallPlan, LocalService, Result};
use serde_json::{json, Value};
use std::path::Path;

/// Validate the exact release-manifest bytes using a trusted release key.
pub trait SignatureVerifier {
    fn verify(&self, manifest: &[u8], signature: &[u8]) -> bool;
}

impl<F: Fn(&[u8], &[u8]) -> bool> SignatureVerifier for F {
    fn verify(&self, manifest: &[u8], signature: &[u8]) -> bool {
        self(manifest, signature)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Release {
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateCheck {
    Current(Release),
    Available(Release),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeepAwakeIntent {
    Indefinite,
    UntilUnixSeconds(u64),
}

impl KeepAwakeIntent {
    fn to_json(self) -> Value {
        match self {
            Self::Indefinite => json!("indefinite"),
            Self::UntilUnixSeconds(deadline) => json!({"until_unix_seconds": deadline}),
        }
    }

    fn parse(value: &Value) -> Result<Option<Self>> {
        match value {
            Value::Null => Ok(None),
            Value::String(value) if value == "indefinite" => Ok(Some(Self::Indefinite)),
            _ => value["until_unix_seconds"]
                .as_u64()
                .map(Self::UntilUnixSeconds)
                .map(Some)
                .ok_or(Error::Invalid("invalid keep-awake intent")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateProgress {
    BackupReady,
    BinarySwapped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateOutcome {
    Installed(Release),
    AlreadyCurrent(Release),
}

pub struct UpdateManager<'a> {
    plan: &'a InstallPlan,
    service: &'a dyn LocalService,
    verifier: &'a dyn SignatureVerifier,
}

impl<'a> UpdateManager<'a> {
    pub fn new(
        plan: &'a InstallPlan,
        service: &'a dyn LocalService,
        verifier: &'a dyn SignatureVerifier,
    ) -> Self {
        Self {
            plan,
            service,
            verifier,
        }
    }

    pub fn check(&self, manifest: &[u8], signature: &[u8]) -> Result<UpdateCheck> {
        let store = Store::open_existing(&self.plan.state)?
            .ok_or(Error::Invalid("Switcher is not installed"))?;
        store.require_settled()?;
        let release = self.verify(manifest, signature)?;
        let (_, installed) = self.installation()?;
        owned(&self.plan.binary(), &installed)?;
        let sha256 = installed
            .sha256(&self.plan.binary())
            .ok_or(Error::Invalid("missing installed binary record"))?;
        Ok(if sha256 == release.sha256 {
            UpdateCheck::Current(release)
        } else {
            UpdateCheck::Available(release)
        })
    }

    pub fn install(
        &self,
        manifest: &[u8],
        signature: &[u8],
        artifact: &[u8],
        keep_awake: Option<KeepAwakeIntent>,
        mut progress: impl FnMut(UpdateProgress),
    ) -> Result<UpdateOutcome> {
        let store = Store::ready(&self.plan.state, self.service)?;
        self.plan.require_managed()?;
        let release = self.verify(manifest, signature)?;
        if artifact.is_empty() || files::digest(artifact) != release.sha256 {
            return Err(Error::Checksum);
        }
        let (before, mut installed) = self.installation()?;
        let binary = self.plan.binary();
        let current = owned(&binary, &installed)?;
        if installed.sha256(&binary) == Some(release.sha256.as_str()) {
            return Ok(UpdateOutcome::AlreadyCurrent(release));
        }
        let backup = self.plan.previous_binary();
        let existing_backup = owned_or_absent(&backup, &installed)?;
        let replacement = Node::file(artifact, 0o755);
        installed
            .files
            .insert(backup.clone(), current.fingerprint());
        installed
            .files
            .insert(binary.clone(), replacement.fingerprint());
        installed.update = json!({
            "version": release.version,
            "previous_version": installed.update["version"],
            "keep_awake": keep_awake.map(KeepAwakeIntent::to_json),
        });
        store.apply(
            vec![
                Change::new(backup.clone(), existing_backup, current_copy(&current)?),
                Change::new(binary.clone(), current, replacement),
                self.plan.save_manifest(before, &installed),
            ],
            self.service,
            Activity::None,
            |path| {
                if path == backup {
                    progress(UpdateProgress::BackupReady);
                } else if path == binary {
                    progress(UpdateProgress::BinarySwapped);
                }
            },
        )?;
        Ok(UpdateOutcome::Installed(release))
    }

    /// Restore the previous binary if both current and backup still match.
    pub fn rollback(&self) -> Result<bool> {
        let store = Store::ready(&self.plan.state, self.service)?;
        self.plan.require_managed()?;
        let (before, mut installed) = self.installation()?;
        let backup = self.plan.previous_binary();
        if !installed.files.contains_key(&backup) {
            return Ok(false);
        }
        let binary = self.plan.binary();
        let current = owned(&binary, &installed)?;
        let previous = owned(&backup, &installed)?;
        installed.files.remove(&backup);
        installed
            .files
            .insert(binary.clone(), previous.fingerprint());
        installed.update = json!({
            "version": installed.update["previous_version"],
            "keep_awake": installed.update["keep_awake"],
        });
        store.apply(
            vec![
                Change::new(binary, current, current_copy(&previous)?),
                Change::new(backup, previous, Node::Absent),
                self.plan.save_manifest(before, &installed),
            ],
            self.service,
            Activity::None,
            |_| {},
        )?;
        Ok(true)
    }

    /// Return the intent and binary digest for the process restoring it.
    pub fn pending_keep_awake(&self) -> Result<Option<(String, KeepAwakeIntent)>> {
        let store = Store::open_existing(&self.plan.state)?
            .ok_or(Error::Invalid("Switcher is not installed"))?;
        store.require_settled()?;
        let (_, installed) = self.installation()?;
        let Some(intent) = KeepAwakeIntent::parse(&installed.update["keep_awake"])? else {
            return Ok(None);
        };
        let binary = self.plan.binary();
        owned(&binary, &installed)?;
        let sha256 = installed
            .sha256(&binary)
            .ok_or(Error::Invalid("missing installed binary record"))?;
        Ok(Some((sha256.into(), intent)))
    }

    pub fn acknowledge_keep_awake(&self, digest: &str, intent: KeepAwakeIntent) -> Result<bool> {
        let store = Store::ready(&self.plan.state, self.service)?;
        let (before, mut installed) = self.installation()?;
        let binary = self.plan.binary();
        if installed.sha256(&binary) != Some(digest)
            || KeepAwakeIntent::parse(&installed.update["keep_awake"])? != Some(intent)
        {
            return Ok(false);
        }
        owned(&binary, &installed)?;
        installed.update["keep_awake"] = Value::Null;
        store.apply(
            vec![self.plan.save_manifest(before, &installed)],
            self.service,
            Activity::None,
            |_| {},
        )?;
        Ok(true)
    }

    fn installation(&self) -> Result<(Node, InstallManifest)> {
        let (before, installed) = self.plan.load_manifest()?;
        Ok((
            before,
            installed.ok_or(Error::Invalid("Switcher is not installed"))?,
        ))
    }

    fn verify(&self, manifest: &[u8], signature: &[u8]) -> Result<Release> {
        if signature.is_empty() || !self.verifier.verify(manifest, signature) {
            return Err(Error::Signature);
        }
        let parsed: Value = serde_json::from_slice(manifest)
            .map_err(|_| Error::Invalid("invalid release manifest"))?;
        if parsed["schema"].as_u64() != Some(1)
            || parsed["os"].as_str() != Some("linux")
            || parsed["arch"].as_str() != Some(std::env::consts::ARCH)
            || !matches!(std::env::consts::ARCH, "x86_64" | "aarch64")
        {
            return Err(Error::Invalid(
                "release target does not match this installation",
            ));
        }
        let version = parsed["version"]
            .as_str()
            .filter(|v| valid_version(v))
            .ok_or(Error::Invalid("invalid release version"))?;
        let sha256 = parsed["sha256"]
            .as_str()
            .filter(|s| files::valid_digest(s))
            .ok_or(Error::Invalid("invalid release digest"))?;
        Ok(Release {
            version: version.into(),
            sha256: sha256.into(),
        })
    }
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

fn owned(path: &Path, manifest: &InstallManifest) -> Result<Node> {
    let current = Node::read(path)?;
    if !matches!(current, Node::File { .. })
        || manifest.files.get(path) != Some(&current.fingerprint())
    {
        return Err(Error::Conflict(path.into()));
    }
    Ok(current)
}

fn owned_or_absent(path: &Path, manifest: &InstallManifest) -> Result<Node> {
    if manifest.files.contains_key(path) {
        return owned(path, manifest);
    }
    match Node::read(path)? {
        Node::Absent => Ok(Node::Absent),
        _ => Err(Error::Conflict(path.into())),
    }
}

fn current_copy(node: &Node) -> Result<Node> {
    match node {
        Node::File { bytes, mode } => Ok(Node::file(bytes.clone(), *mode)),
        _ => Err(Error::Invalid("invalid installed binary")),
    }
}
