//! Linux installation, systemd autostart, Codex setup/hand-back, and signed updates.
use super::*;
use crate::codex::{self as setup, ConfigStatus, HandBack};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{env, io};
use switcher_core::fs_util::{random_hex, FileLock, StagedFile};

const UNIT: &str = include_str!("../../../packaging/systemd/switcher.service");

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn path_text(path: &Path) -> Result<&str> {
    if !path.is_absolute() {
        return Err(Error::new(409, "expected absolute lifecycle path"));
    }
    path.to_str()
        .filter(|s| !s.is_empty() && !s.contains(['\0', '\n', '\r']))
        .ok_or_else(|| Error::new(409, "invalid lifecycle path"))
}

fn fingerprint(path: &Path) -> Result<Value> {
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)?
            .to_str()
            .ok_or_else(|| Error::new(409, "invalid symlink target"))?
            .to_owned();
        Ok(json!({"link": target, "sha256": sha256_hex(target.as_bytes())}))
    } else if meta.is_file() {
        Ok(json!({"file": sha256_hex(&fs::read(path)?), "mode": meta.permissions().mode() & 0o777}))
    } else {
        Ok(json!({"other": true}))
    }
}

fn check_conflict(path: &Path, expected: Option<&Value>) -> Result<()> {
    let current = fingerprint(path)?;
    if !current.is_null() && expected.is_none_or(|e| *e != current) {
        return Err(Error::new(
            409,
            format!("conflicting file exists at {}", path.display()),
        ));
    }
    Ok(())
}

fn ensure_dir(path: &Path, mode: u32) -> Result<()> {
    DirBuilder::new().recursive(true).mode(mode).create(path)?;
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::new(409, "missing parent"))?;
    ensure_dir(dir, 0o755)?;
    StagedFile::write(dir, bytes, mode)?.replace(path)?;
    Ok(())
}

fn atomic_symlink(path: &Path, target: &str) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::new(409, "missing parent"))?;
    ensure_dir(dir, 0o755)?;
    let tmp = dir.join(format!(".switcher-link-{}.tmp", random_hex::<8>()?));
    symlink(target, &tmp)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let mut cmd = Command::new("systemctl");
    cmd.arg("--user").args(args);
    let ok = harness::run_bounded_status(cmd, Duration::from_secs(10))
        .map_err(|e| Error::new(409, format!("systemctl failed: {}", e.message)))?;
    if !ok {
        return Err(Error::new(409, "systemctl --user command failed"));
    }
    Ok(())
}

/// Read an optional JSON file without swallowing non-NotFound I/O or parse errors.
fn read_optional_json(path: &Path, invalid_msg: &'static str) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| Error::new(409, invalid_msg)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[derive(Clone)]
pub struct InstallPlan {
    home: PathBuf,
    prefix: PathBuf,
    units: PathBuf,
    state: PathBuf,
}

impl InstallPlan {
    pub fn from_env() -> Result<Self> {
        let home = PathBuf::from(env::var_os("HOME").ok_or_else(|| Error::new(409, "set HOME"))?);
        let xdg = |key, folder: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(folder))
        };
        let plan = Self {
            prefix: env::var_os("SWITCHER_PREFIX")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local")),
            units: xdg("XDG_CONFIG_HOME", ".config").join("systemd/user"),
            state: xdg("XDG_STATE_HOME", ".local/state").join("switcher/lifecycle"),
            home,
        };
        for path in [&plan.home, &plan.prefix, &plan.units, &plan.state] {
            path_text(path)?;
        }
        Ok(plan)
    }

    pub fn binary(&self) -> PathBuf {
        self.prefix.join("bin/switcher")
    }

    pub fn shim_dir(&self) -> PathBuf {
        self.prefix.join("lib/switcher/bin")
    }

    fn handed_back(&self) -> bool {
        self.state.join("hand-back.json").symlink_metadata().is_ok()
    }

    fn layout(&self) -> Value {
        json!({"prefix": self.prefix, "units": self.units, "home": self.home})
    }

    fn check_layout(&self, v: &Value) -> Result<()> {
        if v["schema"].as_u64() != Some(1) {
            return Err(Error::new(409, "invalid lifecycle record"));
        }
        if v.get("layout") != Some(&self.layout()) {
            return Err(Error::new(
                409,
                "lifecycle record belongs to a different installation",
            ));
        }
        Ok(())
    }

    fn lock_and_recover(&self) -> Result<FileLock> {
        ensure_dir(&self.state, 0o700)?;
        let lock = FileLock::lock_exclusive_file(&self.state.join("lifecycle.lock"))?;
        let pending_path = self.state.join("install.pending");
        if let Ok(bytes) = fs::read(&pending_path) {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                match v["kind"].as_str() {
                    Some("install") => {
                        let owned = self.load_manifest()?.unwrap_or_default();
                        for (p, expected) in v["files"].as_object().into_iter().flatten() {
                            let path = PathBuf::from(p);
                            if !owned.contains_key(&path)
                                && fingerprint(&path).ok().as_ref() == Some(expected)
                            {
                                let _ = fs::remove_file(&path);
                            }
                        }
                    }
                    Some("update") => {
                        if let (Some(bin), Some(bak), Some(mut files)) = (
                            v["binary"].as_str().map(PathBuf::from),
                            v["backup"].as_str().map(PathBuf::from),
                            self.load_manifest()?,
                        ) {
                            let (new_fp, old_fp) = (&v["new_fp"], &v["old_fp"]);
                            if fingerprint(&bin).ok().as_ref() == Some(new_fp)
                                && fingerprint(&bak).ok().as_ref() == Some(old_fp)
                            {
                                files.insert(bak, old_fp.clone());
                                files.insert(bin, new_fp.clone());
                                self.save_manifest(&files)?;
                            } else if fingerprint(&bin).ok().as_ref() == Some(old_fp)
                                && fingerprint(&bak).ok().as_ref() == Some(old_fp)
                            {
                                if let Some(slot) = files.get_mut(&bak) {
                                    *slot = old_fp.clone();
                                    self.save_manifest(&files)?;
                                } else {
                                    let _ = fs::remove_file(&bak);
                                }
                            }
                        }
                    }
                    _ => (),
                }
            }
            let _ = fs::remove_file(pending_path);
        }
        Ok(lock)
    }

    fn load_manifest(&self) -> Result<Option<BTreeMap<PathBuf, Value>>> {
        let Some(v) =
            read_optional_json(&self.state.join("install.json"), "invalid install manifest")?
        else {
            return Ok(None);
        };
        self.check_layout(&v)?;
        let obj = v["files"]
            .as_object()
            .ok_or_else(|| Error::new(409, "invalid install manifest"))?;
        Ok(Some(
            obj.iter()
                .map(|(p, fp)| (PathBuf::from(p), fp.clone()))
                .collect(),
        ))
    }

    fn save_manifest(&self, files: &BTreeMap<PathBuf, Value>) -> Result<()> {
        ensure_dir(&self.state, 0o700)?;
        let map: BTreeMap<_, _> = files
            .iter()
            .map(|(p, fp)| (p.to_string_lossy().into_owned(), fp.clone()))
            .collect();
        atomic_write(
            &self.state.join("install.json"),
            &serde_json::to_vec(&json!({"schema": 1, "layout": self.layout(), "files": map}))?,
            0o600,
        )
    }

    fn render_unit(&self) -> Result<Vec<u8>> {
        let bin = path_text(&self.binary())?
            .replace('%', "%%")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let marker = path_text(&self.state.join("hand-back.json"))?.replace('%', "%%");
        let out: String = UNIT
            .lines()
            .map(|line| {
                let s = if line.starts_with("ExecStart=") {
                    line.replace("%h/.local/bin/switcher", &bin)
                } else if line.starts_with("ConditionPathExists=") {
                    line.replace("%h/.local/state/switcher/lifecycle/hand-back.json", &marker)
                } else {
                    line.to_owned()
                };
                format!("{s}\n")
            })
            .collect();
        Ok(out.into_bytes())
    }

    pub fn install(&self, artifact: &Path, use_systemd: bool) -> Result<()> {
        let _lock = self.lock_and_recover()?;
        if self.handed_back() {
            return Err(Error::new(409, "Switcher is handed back"));
        }
        let mut files = self.load_manifest()?.unwrap_or_default();
        let bytes = fs::read(artifact)?;
        let bin_fp = json!({"file": sha256_hex(&bytes), "mode": 0o755});
        let binary = self.binary();
        if files.get(&binary).is_some_and(|e| e != &bin_fp) {
            return Err(Error::new(
                409,
                "use a signed update to replace the installed binary",
            ));
        }
        let unit = self.units.join("switcher.service");
        let target = path_text(&binary)?.to_owned();
        let unit_bytes = self.render_unit()?;
        let link_fp = json!({"link": target, "sha256": sha256_hex(target.as_bytes())});
        let unit_fp = json!({"file": sha256_hex(&unit_bytes), "mode": 0o644});
        let planned: Vec<(PathBuf, Value)> = std::iter::once((binary.clone(), bin_fp.clone()))
            .chain(Provider::all_shim_names().map(|n| (self.shim_dir().join(n), link_fp.clone())))
            .chain(std::iter::once((unit.clone(), unit_fp.clone())))
            .collect();
        for (path, _) in &planned {
            check_conflict(path, files.get(path))?;
        }
        let pending: BTreeMap<String, Value> = planned
            .iter()
            .filter(|(p, _)| !files.contains_key(p))
            .map(|(p, fp)| (p.to_string_lossy().into_owned(), fp.clone()))
            .collect();
        atomic_write(
            &self.state.join("install.pending"),
            &serde_json::to_vec(&json!({"kind": "install", "files": pending}))?,
            0o600,
        )?;
        atomic_write(&binary, &bytes, 0o755)?;
        files.insert(binary, bin_fp);
        for name in Provider::all_shim_names() {
            let p = self.shim_dir().join(name);
            atomic_symlink(&p, &target)?;
            files.insert(p, link_fp.clone());
        }
        atomic_write(&unit, &unit_bytes, 0o644)?;
        files.insert(unit, unit_fp);
        self.save_manifest(&files)?;
        let _ = fs::remove_file(self.state.join("install.pending"));
        if use_systemd {
            systemctl(&["daemon-reload"])?;
        }
        Ok(())
    }

    pub fn uninstall(&self, use_systemd: bool) -> Result<Vec<PathBuf>> {
        let _lock = self.lock_and_recover()?;
        let Some(files) = self.load_manifest()? else {
            return Ok(Vec::new());
        };
        let hb_path = self.state.join("hand-back.json");
        if let Some(v) = read_optional_json(&hb_path, "invalid hand-back record")? {
            self.check_layout(&v)?;
        }
        let mut preserved = Vec::new();
        let mut remaining = BTreeMap::new();
        let mut failed_error = None;
        for (path, expected) in &files {
            let current = fingerprint(path)?;
            if &current == expected {
                match fs::remove_file(path) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => {
                        remaining.insert(path.clone(), expected.clone());
                        failed_error.get_or_insert_with(|| format!("{}: {e}", path.display()));
                    }
                }
            } else if !current.is_null() {
                preserved.push(path.clone());
            }
        }
        if let Some(msg) = failed_error {
            self.save_manifest(&remaining)?;
            return Err(Error::new(
                500,
                format!("failed to remove owned files: {msg}"),
            ));
        }
        match fs::remove_file(&hb_path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        match fs::remove_file(self.state.join("install.json")) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        if use_systemd {
            let _ = systemctl(&["stop", "switcher.service"]);
            let _ = systemctl(&["daemon-reload"]);
        }
        Ok(preserved)
    }

    fn autostart_status(&self) -> Result<&'static str> {
        let Some(files) = self.load_manifest()? else {
            return Ok("NotInstalled");
        };
        let unit = self.units.join("switcher.service");
        if files.get(&unit) != Some(&fingerprint(&unit)?) {
            return Ok("Modified");
        }
        let link = self.units.join("default.target.wants/switcher.service");
        let current = fingerprint(&link)?;
        Ok(match files.get(&link) {
            Some(expected) if *expected == current => "Enabled",
            None if current.is_null() => "Disabled",
            _ => "Modified",
        })
    }

    fn set_autostart(&self, enable: bool, use_systemd: bool) -> Result<&'static str> {
        let _lock = self.lock_and_recover()?;
        if self.handed_back() {
            return Err(Error::new(409, "Switcher is handed back"));
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let link = self.units.join("default.target.wants/switcher.service");
        if enable {
            if self.autostart_status()? == "Modified" {
                return Err(Error::new(
                    409,
                    "autostart unit or link modified externally",
                ));
            }
            let target = "../switcher.service";
            atomic_symlink(&link, target)?;
            files.insert(
                link,
                json!({"link": target, "sha256": sha256_hex(target.as_bytes())}),
            );
        } else if let Some(expected) = files.get(&link) {
            let current = fingerprint(&link)?;
            if &current == expected {
                let _ = fs::remove_file(&link);
            } else if !current.is_null() {
                return Err(Error::new(409, "autostart link modified externally"));
            }
            files.remove(&link);
        }
        self.save_manifest(&files)?;
        if use_systemd {
            systemctl(&["daemon-reload"])?;
        }
        self.autostart_status()
    }

    fn hand_back(
        &self,
        codex_home: &Path,
        selected: Option<(&AccountId, &Path)>,
    ) -> Result<String> {
        let _lock = self.lock_and_recover()?;
        let marker = self.state.join("hand-back.json");
        if self.handed_back() {
            let v: Value = serde_json::from_slice(&fs::read(&marker)?)?;
            self.check_layout(&v)?;
            return Ok(v["codex_login"].as_str().unwrap_or("preserved").into());
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let mut to_remove = Vec::new();
        let mut suspended = BTreeMap::new();
        for path in Provider::all_shim_names()
            .map(|n| self.shim_dir().join(n))
            .chain(std::iter::once(
                self.units.join("default.target.wants/switcher.service"),
            ))
        {
            if let Some(expected) = files.get(&path) {
                if &fingerprint(&path)? == expected {
                    suspended.insert(path.to_string_lossy().into_owned(), expected.clone());
                    to_remove.push(path);
                }
            }
        }
        let config_path = codex_home.join("config.toml");
        let orig_cfg = fs::read(&config_path).ok().and_then(|bytes| {
            let mode = fs::metadata(&config_path).ok()?.permissions().mode() & 0o777;
            let fp = fingerprint(&config_path).ok()?;
            Some((bytes, mode, fp))
        });
        if config_path.exists() {
            if setup::inspect_config(codex_home)? == ConfigStatus::LegacySwitcherPresent {
                setup::remove_legacy(codex_home)?;
            } else {
                setup::restore_config(codex_home)?;
            }
        }
        let rollback_cfg = || {
            if let Some((bytes, mode, _)) = &orig_cfg {
                let _ = atomic_write(&config_path, bytes, *mode);
            }
        };
        let clean_cfg_fp = fingerprint(&config_path)?;
        let config_backup = match &orig_cfg {
            Some((bytes, mode, fp)) if fp != &clean_cfg_fp => {
                let Ok(text) = std::str::from_utf8(bytes) else {
                    rollback_cfg();
                    return Err(Error::new(409, "invalid Codex config encoding"));
                };
                json!({"text": text, "mode": mode, "fingerprint": fp})
            }
            _ => Value::Null,
        };
        let hb_plan = match setup::hand_back(codex_home, selected.map(|(id, _)| id)) {
            Ok(plan) => plan,
            Err(e) => {
                rollback_cfg();
                return Err(e);
            }
        };
        let mut transferred_auth = false;
        let outcome = match hb_plan {
            HandBack::PreserveExisting => "Preserved",
            HandBack::NoInstallation => "NoInstallation",
            HandBack::NoSelection => "NoSelection",
            HandBack::Ineligible => "Ineligible",
            HandBack::Eligible(_) => {
                if let Some(bytes) = fs::read(selected.unwrap().1.join("auth.json"))
                    .ok()
                    .filter(|b| !b.is_empty())
                {
                    let auth_path = codex_home.join("auth.json");
                    let mut f = match OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&auth_path)
                    {
                        Ok(f) => f,
                        Err(e) => {
                            rollback_cfg();
                            return Err(e.into());
                        }
                    };
                    if let Err(e) = f.write_all(&bytes).and_then(|()| f.sync_all()) {
                        let _ = fs::remove_file(&auth_path);
                        rollback_cfg();
                        return Err(e.into());
                    }
                    transferred_auth = true;
                    "Transferred"
                } else {
                    "NoFileLogin"
                }
            }
        };
        let mut removed = Vec::new();
        for path in &to_remove {
            match fs::remove_file(path) {
                Ok(()) => removed.push(path.clone()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => {
                    for p in &removed {
                        if let Some(t) = files.get(p).and_then(|v| v["link"].as_str()) {
                            let _ = atomic_symlink(p, t);
                        }
                    }
                    if transferred_auth {
                        let _ = fs::remove_file(codex_home.join("auth.json"));
                    }
                    rollback_cfg();
                    return Err(e.into());
                }
            }
        }
        let write_marker = atomic_write(
            &marker,
            &serde_json::to_vec(&json!({
                "schema": 1,
                "layout": self.layout(),
                "codex_home": codex_home,
                "suspended": suspended,
                "codex_config": clean_cfg_fp,
                "config_backup": config_backup,
                "codex_login": outcome,
            }))?,
            0o600,
        );
        if let Err(e) = write_marker {
            for p in &removed {
                if let Some(t) = files.get(p).and_then(|v| v["link"].as_str()) {
                    let _ = atomic_symlink(p, t);
                }
            }
            if transferred_auth {
                let _ = fs::remove_file(codex_home.join("auth.json"));
            }
            rollback_cfg();
            return Err(e);
        }
        for path in to_remove {
            files.remove(&path);
        }
        self.save_manifest(&files)?;
        Ok(outcome.into())
    }

    fn reenable(&self, codex_home: &Path) -> Result<()> {
        let _lock = self.lock_and_recover()?;
        if !self.handed_back() {
            return Ok(());
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let marker = self.state.join("hand-back.json");
        let record: Value = serde_json::from_slice(&fs::read(&marker)?)?;
        self.check_layout(&record)?;
        if let Some(recorded_home) = record.get("codex_home").and_then(Value::as_str) {
            if Some(recorded_home) != codex_home.to_str() {
                return Err(Error::new(
                    409,
                    "hand-back belongs to a different Codex home",
                ));
            }
        }
        if let Some(backup) = record.get("config_backup").filter(|v| v.is_object()) {
            let config_path = codex_home.join("config.toml");
            if fingerprint(&config_path)? == record["codex_config"] {
                let text = backup["text"]
                    .as_str()
                    .ok_or_else(|| Error::new(409, "invalid Codex config backup"))?;
                let mode = backup["mode"].as_u64().unwrap_or(0o600) as u32 & 0o777;
                atomic_write(&config_path, text.as_bytes(), mode)?;
            } else {
                setup::install_config(codex_home)?;
            }
        }
        for (path_s, entry) in record["suspended"].as_object().into_iter().flatten() {
            let path = PathBuf::from(path_s);
            if let Some(target) = entry["link"].as_str() {
                let cur = fingerprint(&path)?;
                if cur.is_null() {
                    atomic_symlink(&path, target)?;
                    files.insert(path, entry.clone());
                } else if &cur == entry {
                    files.insert(path, entry.clone());
                }
            }
        }
        self.save_manifest(&files)?;
        fs::remove_file(marker)?;
        Ok(())
    }

    fn update(&self, dir: &Path, key_path: &Path, install: bool) -> Result<Value> {
        let _lock = self.lock_and_recover()?;
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let key_bytes: [u8; 32] = fs::read(key_path)?
            .try_into()
            .map_err(|_| Error::new(409, "invalid release signing key"))?;
        let key = VerifyingKey::from_bytes(&key_bytes)
            .map_err(|_| Error::new(409, "invalid release signing key"))?;
        let manifest = fs::read(dir.join("manifest.json"))?;
        let sig = Signature::from_slice(&fs::read(dir.join("manifest.sig"))?)
            .map_err(|_| Error::new(409, "invalid release signature"))?;
        key.verify_strict(&manifest, &sig)
            .map_err(|_| Error::new(409, "invalid release signature"))?;
        let parsed: Value = serde_json::from_slice(&manifest)
            .map_err(|_| Error::new(409, "invalid release manifest"))?;
        if parsed["schema"].as_u64() != Some(1)
            || parsed["os"].as_str() != Some("linux")
            || parsed["arch"].as_str() != Some(env::consts::ARCH)
        {
            return Err(Error::new(409, "release target mismatch"));
        }
        let version = parsed["version"]
            .as_str()
            .filter(|v| {
                !v.is_empty()
                    && v.len() <= 128
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
            })
            .ok_or_else(|| Error::new(409, "invalid release version"))?;
        let digest = parsed["sha256"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .ok_or_else(|| Error::new(409, "invalid release digest"))?;

        let binary = self.binary();
        let current_fp = fingerprint(&binary)?;
        let expected_fp = files
            .get(&binary)
            .ok_or_else(|| Error::new(409, "missing installed binary record"))?;
        if &current_fp != expected_fp {
            return Err(Error::new(409, "installed binary was modified externally"));
        }
        let current_sha = expected_fp["file"]
            .as_str()
            .ok_or_else(|| Error::new(409, "invalid installed binary record"))?;
        let available = current_sha != digest;
        let mut installed = false;
        if install && available {
            if self.handed_back() {
                return Err(Error::new(409, "Switcher is handed back"));
            }
            let artifact = fs::read(dir.join("switcher"))?;
            if artifact.is_empty() || sha256_hex(&artifact) != digest {
                return Err(Error::new(409, "release checksum mismatch"));
            }
            let backup = binary.with_file_name("switcher.prev");
            check_conflict(&backup, files.get(&backup))?;
            let new_fp = json!({"file": digest, "mode": 0o755});
            atomic_write(
                &self.state.join("install.pending"),
                &serde_json::to_vec(&json!({
                    "kind": "update",
                    "binary": binary,
                    "new_fp": new_fp,
                    "backup": backup,
                    "old_fp": current_fp,
                }))?,
                0o600,
            )?;
            atomic_write(&backup, &fs::read(&binary)?, 0o755)?;
            atomic_write(&binary, &artifact, 0o755)?;
            files.insert(backup, current_fp);
            files.insert(binary, new_fp);
            self.save_manifest(&files)?;
            let _ = fs::remove_file(self.state.join("install.pending"));
            installed = true;
        }
        Ok(
            json!({"version": version, "available": available && !installed, "restart_required": installed, "installed": installed}),
        )
    }
}

impl Service {
    pub(super) fn lifecycle(
        &mut self,
        method: &str,
        path: &[&str],
        body: &Value,
    ) -> Result<DispatchOutcome> {
        if method == "GET" && env::var_os("HOME").is_none() {
            return match path {
                ["cli-setup"] => Ok(DispatchOutcome::Immediate(
                    json!({"codex":"HOME unavailable","model_relay_available":false}),
                )),
                ["update"] => Ok(DispatchOutcome::Immediate(
                    json!({"version":env!("CARGO_PKG_VERSION"),"status":"HOME unavailable"}),
                )),
                ["handback"] => Ok(DispatchOutcome::Immediate(
                    json!({"handed_back":null,"installed":null}),
                )),
                ["autostart"] => Ok(DispatchOutcome::Immediate(
                    json!({"enabled":null,"status":"HOME unavailable"}),
                )),
                _ => Err(missing()),
            };
        }
        if path[0] == "cli-setup" {
            let native = env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or(self.home()?.join(".codex"));
            if !native.is_absolute() {
                return Err("CODEX_HOME must be absolute".into());
            }
            match (method, &path[1..]) {
                ("GET", []) => (),
                ("POST", ["codex", "install" | "reselect"]) => {
                    if matches!(
                        setup::inspect_config(&native)?,
                        ConfigStatus::SwitcherConfigured | ConfigStatus::LegacySwitcherPresent
                    ) {
                        return Err(Error::new(409, "restore or remove legacy Codex routing before enabling managed profiles"));
                    }
                    self.store.set_setting("codex.managed", true)?;
                }
                ("POST", ["codex", "restore"]) => {
                    setup::restore_config(&native)?;
                    self.store.set_setting("codex.managed", false)?;
                }
                ("POST", ["codex", "remove-legacy"]) => setup::remove_legacy(&native)?,
                ("POST", ["codex", "test"]) => return self.test_codex(),
                _ => return Err(missing()),
            }
            let managed = !self
                .store
                .get_settings()?
                .get("codex.managed")
                .is_some_and(|s| s == "false");
            return Ok(DispatchOutcome::Immediate(
                json!({"codex": format!("{:?}", setup::inspect_config(&native)?), "managed_profiles": managed, "model_relay_available": false}),
            ));
        }
        let plan = InstallPlan::from_env()?;
        match (method, path) {
            ("GET" | "POST", ["autostart"]) => {
                let status = if method == "GET" {
                    plan.autostart_status()?
                } else {
                    plan.set_autostart(
                        boolean(&body["enabled"])?,
                        env::var_os("XDG_RUNTIME_DIR").is_some(),
                    )?
                };
                Ok(DispatchOutcome::Immediate(
                    json!({"enabled": status == "Enabled", "status": status}),
                ))
            }
            ("GET", ["handback"]) => Ok(DispatchOutcome::Immediate(
                json!({"handed_back": plan.handed_back(), "installed": plan.load_manifest()?.is_some()}),
            )),
            ("POST", ["handback"]) => {
                let enabled = boolean(&body["enabled"])?;
                let codex_home = env::var_os("CODEX_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| plan.home.join(".codex"));
                let login = if enabled {
                    confirmed(body)?;
                    let state = self.store.load_provider_state(Provider::Codex)?;
                    let selected = state.active.as_ref().and_then(|id| {
                        self.profile_home(Provider::Codex, id).ok().map(|p| (id, p))
                    });
                    Some(plan.hand_back(
                        &codex_home,
                        selected.as_ref().map(|(id, p)| (*id, p.as_path())),
                    )?)
                } else {
                    plan.reenable(&codex_home)?;
                    None
                };
                self.store.set_setting("handed_back", enabled)?;
                if enabled {
                    self.remote = Default::default();
                    self.awake.cancel();
                    self.logins.clear();
                }
                Ok(DispatchOutcome::Immediate(
                    json!({"handed_back": enabled, "login": login}),
                ))
            }
            ("GET", ["update"]) => Ok(DispatchOutcome::Immediate(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "installed": plan.load_manifest()?.is_some(),
                "status": if env::var_os("SWITCHER_UPDATE_DIR").is_some() && env::var_os("SWITCHER_UPDATE_KEY").is_some() {
                    "ready to check"
                } else {
                    "signed update source not configured"
                },
            }))),
            ("POST", ["update"] | ["update", "check"]) => {
                if path.len() == 1 {
                    confirmed(body)?;
                }
                let configured = |key| {
                    env::var_os(key)
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .ok_or_else(|| {
                            Error::new(
                                409,
                                "configure SWITCHER_UPDATE_DIR and SWITCHER_UPDATE_KEY first",
                            )
                        })
                };
                plan.update(
                    &configured("SWITCHER_UPDATE_DIR")?,
                    &configured("SWITCHER_UPDATE_KEY")?,
                    path.len() == 1,
                )
                .map(DispatchOutcome::Immediate)
            }
            _ => Err(missing()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_preflights_conflicts_and_uses_baseline_manifest_schema() {
        let dir =
            std::env::temp_dir().join(format!("switcher-life-reg-{}", random_hex::<8>().unwrap()));
        let plan = InstallPlan {
            home: dir.clone(),
            prefix: dir.join(".local"),
            units: dir.join(".config/systemd/user"),
            state: dir.join(".local/state/switcher/lifecycle"),
        };
        let artifact = dir.join("artifact");
        fs::create_dir_all(plan.shim_dir()).unwrap();
        fs::write(&artifact, b"bin").unwrap();
        // Conflicting shim must prevent writing binary and preserve user shim bytes.
        fs::write(plan.shim_dir().join("codex"), b"user").unwrap();
        assert!(plan.install(&artifact, false).is_err());
        assert!(!plan.binary().exists());
        assert_eq!(fs::read(plan.shim_dir().join("codex")).unwrap(), b"user");
        fs::remove_file(plan.shim_dir().join("codex")).unwrap();
        plan.install(&artifact, false).unwrap();
        let manifest: Value =
            serde_json::from_slice(&fs::read(plan.state.join("install.json")).unwrap()).unwrap();
        assert!(manifest["files"][plan.binary().to_str().unwrap()]["file"].is_string());
        assert!(
            manifest["files"][plan.shim_dir().join("codex").to_str().unwrap()]["link"].is_string()
        );
        // Failed hand-back (modified Codex provider) must leave shims intact.
        let codex_home = dir.join(".codex");
        fs::create_dir_all(&codex_home).unwrap();
        fs::write(
            codex_home.join("config.toml"),
            "# switcher-codex-v1\nmodel_provider = \"switcher\"\n\n[model_providers.switcher]\nbase_url = \"http://127.0.0.1:9999\"\n",
        )
        .unwrap();
        assert!(plan.hand_back(&codex_home, None).is_err());
        assert!(plan.shim_dir().join("codex").is_symlink());
        assert!(!plan.handed_back());
        // Valid Switcher config backup is saved on hand-back and restored on reenable.
        let managed_cfg = "model_provider = \"switcher\"\n\n# switcher-codex-v1 [\"\\\"openai\\\"\",false]\n[model_providers.switcher]\nname = \"Switcher\"\nbase_url = \"http://127.0.0.1:8787/codex/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n";
        fs::write(codex_home.join("config.toml"), managed_cfg).unwrap();
        plan.hand_back(&codex_home, None).unwrap();
        assert!(!plan.shim_dir().join("codex").exists());
        let hb: Value =
            serde_json::from_slice(&fs::read(plan.state.join("hand-back.json")).unwrap()).unwrap();
        assert!(hb["suspended"].is_object());
        assert_eq!(hb["config_backup"]["text"], managed_cfg);
        assert_eq!(
            fs::read_to_string(codex_home.join("config.toml"))
                .unwrap()
                .trim(),
            "model_provider = \"openai\""
        );
        plan.reenable(&codex_home).unwrap();
        assert!(plan.shim_dir().join("codex").is_symlink());
        assert_eq!(
            fs::read_to_string(codex_home.join("config.toml")).unwrap(),
            managed_cfg
        );
        assert!(plan.uninstall(false).unwrap().is_empty());
        // Simulated interrupted install recovers only fingerprint-matched files (never user replacements).
        let partial = b"partial";
        atomic_write(&plan.binary(), partial, 0o755).unwrap();
        let partial_fp = json!({"file": sha256_hex(partial), "mode": 0o755});
        let pending_json = serde_json::to_vec(&json!({"kind": "install", "files": {plan.binary().to_string_lossy().into_owned(): partial_fp}})).unwrap();
        // When the user replaced the partial binary with different content, recovery must preserve it.
        atomic_write(&plan.binary(), b"user-replacement", 0o755).unwrap();
        fs::write(plan.state.join("install.pending"), &pending_json).unwrap();
        assert!(plan.install(&artifact, false).is_err());
        assert_eq!(fs::read(plan.binary()).unwrap(), b"user-replacement");
        // When the partial binary matches the recorded fingerprint, recovery cleans it up and installs.
        atomic_write(&plan.binary(), partial, 0o755).unwrap();
        fs::write(plan.state.join("install.pending"), &pending_json).unwrap();
        plan.install(&artifact, false).unwrap();
        assert_eq!(fs::read(plan.binary()).unwrap(), b"bin");
        // Different prefix must be rejected by layout validation.
        let other = InstallPlan {
            prefix: dir.join(".other"),
            ..plan.clone()
        };
        assert!(other.load_manifest().is_err());
        assert!(plan.uninstall(false).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lifecycle_rejects_missing_layout_unreadable_handback_and_keeps_failed_uninstall_ownership() {
        let dir = std::env::temp_dir().join(format!(
            "switcher-life-fault-{}",
            random_hex::<8>().unwrap()
        ));
        let plan = InstallPlan {
            home: dir.clone(),
            prefix: dir.join(".local"),
            units: dir.join(".config/systemd/user"),
            state: dir.join(".local/state/switcher/lifecycle"),
        };
        let artifact = dir.join("artifact");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&artifact, b"bin").unwrap();
        plan.install(&artifact, false).unwrap();

        // Missing layout field in install.json must be rejected (c78ab13 -> 195b505).
        let orig_manifest = fs::read(plan.state.join("install.json")).unwrap();
        fs::write(
            plan.state.join("install.json"),
            serde_json::to_vec(&json!({"schema": 1, "files": {}})).unwrap(),
        )
        .unwrap();
        assert!(plan.load_manifest().is_err());
        fs::write(plan.state.join("install.json"), &orig_manifest).unwrap();

        // Unreadable hand-back.json (directory at marker path) must fail uninstall instead of skipping (195b505 -> 6839b28).
        let hb_path = plan.state.join("hand-back.json");
        fs::create_dir(&hb_path).unwrap();
        assert!(plan.uninstall(false).is_err());
        assert!(plan.state.join("install.json").is_file());
        fs::remove_dir(&hb_path).unwrap();

        // Failed removal during uninstall retains failed paths in install.json instead of dropping ownership.
        let bin_dir = plan.binary().parent().unwrap().to_path_buf();
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let err = plan.uninstall(false);
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(err.is_err());
        assert!(plan.binary().is_file());
        let remaining = plan.load_manifest().unwrap().expect("manifest retained");
        assert!(remaining.contains_key(&plan.binary()));

        // Retrying uninstall after fixing permissions finishes cleanly.
        assert!(plan.uninstall(false).unwrap().is_empty());
        assert!(!plan.binary().exists());
        assert!(!plan.state.join("install.json").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    fn prop_cfg(cases: u32) -> proptest::prelude::ProptestConfig {
        proptest::prelude::ProptestConfig {
            cases,
            failure_persistence: None,
            ..proptest::prelude::ProptestConfig::default()
        }
    }

    fn temp_plan(tag: &str) -> (PathBuf, InstallPlan) {
        let dir = std::env::temp_dir().join(format!(
            "switcher-life-{tag}-{}",
            random_hex::<8>().unwrap()
        ));
        let plan = InstallPlan {
            home: dir.clone(),
            prefix: dir.join(".local"),
            units: dir.join(".config/systemd/user"),
            state: dir.join(".local/state/switcher/lifecycle"),
        };
        (dir, plan)
    }

    // BUG-26: install() must preflight conflicts on binary, every shim, and systemd unit
    // before writing any file, leaving conflicting user files untouched.
    proptest::proptest! {
        #![proptest_config(prop_cfg(16))]

        #[test]
        fn prop_bug26_install_preflights_all_conflicts_before_mutating(
            target_idx in 0usize..10,
            user_bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 1..=64),
        ) {
            let (dir, plan) = temp_plan("bug26");
            fs::create_dir_all(plan.shim_dir()).unwrap();
            fs::create_dir_all(&plan.units).unwrap();
            fs::create_dir_all(plan.binary().parent().unwrap()).unwrap();
            let artifact = dir.join("artifact");
            fs::write(&artifact, b"switcher-bin").unwrap();

            let shims = ["claude", "codex", "agy", "antigravity", "grok", "opencode", "gemini", "copilot"];
            let conflict_path = match target_idx {
                0 => plan.binary(),
                1..=8 => plan.shim_dir().join(shims[target_idx - 1]),
                _ => plan.units.join("switcher.service"),
            };
            let use_systemd = target_idx == 9;
            fs::write(&conflict_path, &user_bytes).unwrap();

            let res = plan.install(&artifact, use_systemd);
            let preserved = fs::read(&conflict_path).unwrap();
            let bin_written = target_idx != 0 && plan.binary().exists();
            let _ = fs::remove_dir_all(&dir);

            proptest::prop_assert!(res.is_err());
            proptest::prop_assert_eq!(preserved, user_bytes);
            proptest::prop_assert!(!bin_written, "binary was written despite downstream conflict");
        }
    }

    // BUG-27: pending install recovery must verify exact fingerprints (preserving user replacements)
    // and repeat upgrades must reconcile switcher.prev cleanly even after an interrupted 2nd upgrade.
    proptest::proptest! {
        #![proptest_config(prop_cfg(12))]

        #[test]
        fn prop_bug27_pending_recovery_fingerprints_and_repeat_upgrade(
            v1 in proptest::collection::vec(proptest::prelude::any::<u8>(), 4..=48),
            v2 in proptest::collection::vec(proptest::prelude::any::<u8>(), 4..=48),
            v3 in proptest::collection::vec(proptest::prelude::any::<u8>(), 4..=48),
            replacement in proptest::collection::vec(proptest::prelude::any::<u8>(), 4..=48),
        ) {
            proptest::prop_assume!(v1 != v2 && v2 != v3 && v1 != v3 && replacement != v1);
            let (dir, plan) = temp_plan("bug27");
            fs::create_dir_all(&plan.state).unwrap();
            fs::create_dir_all(plan.binary().parent().unwrap()).unwrap();
            let art1 = dir.join("v1");
            let art2 = dir.join("v2");
            let art3 = dir.join("v3");
            fs::write(&art1, &v1).unwrap();
            fs::write(&art2, &v2).unwrap();
            fs::write(&art3, &v3).unwrap();

            // (a) Interrupted install with user-replaced binary must preserve user bytes.
            let pending_fp = json!({"file": sha256_hex(&v1), "mode": 0o755});
            let pending_doc = serde_json::to_vec(&json!({
                "kind": "install",
                "files": {plan.binary().to_string_lossy().into_owned(): pending_fp}
            })).unwrap();
            atomic_write(&plan.binary(), &replacement, 0o755).unwrap();
            fs::write(plan.state.join("install.pending"), &pending_doc).unwrap();
            let blocked = plan.install(&art1, false);
            let kept = fs::read(plan.binary()).unwrap();
            proptest::prop_assert!(blocked.is_err());
            proptest::prop_assert_eq!(kept, replacement);

            // Matching fingerprint cleans up and installs v1.
            atomic_write(&plan.binary(), &v1, 0o755).unwrap();
            fs::write(plan.state.join("install.pending"), &pending_doc).unwrap();
            plan.install(&art1, false).unwrap();
            proptest::prop_assert_eq!(fs::read(plan.binary()).unwrap(), v1);

            // (b) First upgrade v1 -> v2 creates switcher.prev; second interrupted upgrade v2 -> v3
            // leaves pending update record with already-tracked switcher.prev and must recover cleanly.
            let signing_key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
            let key_path = dir.join("release.key");
            fs::write(&key_path, signing_key.verifying_key().as_bytes()).unwrap();
            let write_bundle = |bdir: &Path, ver: &str, bytes: &[u8]| {
                use ed25519_dalek::Signer;
                fs::create_dir_all(bdir).unwrap();
                let manifest = json!({
                    "schema": 1,
                    "version": ver,
                    "os": "linux",
                    "arch": std::env::consts::ARCH,
                    "sha256": sha256_hex(bytes),
                })
                .to_string();
                fs::write(bdir.join("manifest.json"), &manifest).unwrap();
                fs::write(
                    bdir.join("manifest.sig"),
                    signing_key.sign(manifest.as_bytes()).to_bytes(),
                )
                .unwrap();
                fs::write(bdir.join("switcher"), bytes).unwrap();
            };
            let b2 = dir.join("bundle-2");
            let b3 = dir.join("bundle-3");
            write_bundle(&b2, "2.0.0", &v2);
            write_bundle(&b3, "3.0.0", &v3);

            plan.update(&b2, &key_path, true).unwrap();
            proptest::prop_assert_eq!(fs::read(plan.binary()).unwrap(), v2.clone());
            // Simulate crash during 2nd upgrade (v2 -> v3) right after switcher.prev was updated
            // to v2 while binary still holds v2 and install.json still records switcher.prev as v1.
            let prev_path = plan.binary().with_file_name("switcher.prev");
            let v2_fp = json!({"file": sha256_hex(&v2), "mode": 0o755});
            let v3_fp = json!({"file": sha256_hex(&v3), "mode": 0o755});
            atomic_write(&prev_path, &v2, 0o755).unwrap();
            fs::write(
                plan.state.join("install.pending"),
                serde_json::to_vec(&json!({
                    "kind": "update",
                    "binary": plan.binary(),
                    "new_fp": v3_fp,
                    "backup": prev_path,
                    "old_fp": v2_fp,
                }))
                .unwrap(),
            )
            .unwrap();
            // Retry update to v3 must reconcile switcher.prev in install.json and succeed.
            let retry_res = plan.update(&b3, &key_path, true);
            let final_bin = fs::read(plan.binary()).unwrap();
            let _ = fs::remove_dir_all(&dir);
            proptest::prop_assert!(retry_res.is_ok(), "second-upgrade recovery failed: {retry_res:?}");
            proptest::prop_assert_eq!(final_bin, v3);
        }
    }

    // BUG-28: hand_back rollback must never delete pre-existing auth.json or leave partial markers,
    // and reenable must re-adopt any already-restored shims cleanly.
    proptest::proptest! {
        #![proptest_config(prop_cfg(12))]

        #[test]
        fn prop_bug28_handback_rollback_and_reenable_readoption(
            existing_auth in proptest::collection::vec(proptest::prelude::any::<u8>(), 1..=64),
            pre_restore_subset in proptest::sample::subsequence(
                vec!["claude", "codex", "agy", "antigravity", "grok", "opencode", "gemini", "copilot"],
                1..=8,
            ),
        ) {
            let (dir, plan) = temp_plan("bug28");
            fs::create_dir_all(&dir).unwrap();
            let artifact = dir.join("artifact");
            fs::write(&artifact, b"bin").unwrap();
            plan.install(&artifact, false).unwrap();

            let codex_home = dir.join(".codex");
            fs::create_dir_all(&codex_home).unwrap();
            // Pre-existing user auth.json + conflicting Codex config: hand_back must fail AND keep auth.json + shims.
            let auth_path = codex_home.join("auth.json");
            fs::write(&auth_path, &existing_auth).unwrap();
            fs::write(
                codex_home.join("config.toml"),
                "[model_providers.switcher]\nname = \"UserModified\"\n",
            )
            .unwrap();
            let failed = plan.hand_back(&codex_home, None);
            proptest::prop_assert!(failed.is_err());
            proptest::prop_assert_eq!(fs::read(&auth_path).unwrap(), existing_auth.clone());
            proptest::prop_assert!(plan.shim_dir().join("codex").is_symlink());
            proptest::prop_assert!(!plan.handed_back());

            // Valid managed config + transferred auth, then inject a marker-write failure via
            // read-only state dir after config cleanup, auth transfer, and shim removal: rollback
            // must restore config.toml, every shim, and remove the uncommitted auth.json.
            let managed_cfg = "model_provider = \"switcher\"\n\n# switcher-codex-v1 [\"\\\"openai\\\"\",false]\n[model_providers.switcher]\nname = \"Switcher\"\nbase_url = \"http://127.0.0.1:8787/codex/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n";
            fs::write(codex_home.join("config.toml"), managed_cfg).unwrap();
            let profile_dir = dir.join("managed-profile");
            fs::create_dir_all(&profile_dir).unwrap();
            fs::write(profile_dir.join("auth.json"), b"{\"token\":\"managed\"}").unwrap();
            fs::remove_file(&auth_path).unwrap();
            fs::set_permissions(&plan.state, fs::Permissions::from_mode(0o500)).unwrap();
            let acc_id = switcher_core::AccountId::new("acc1").unwrap();
            let mid_fail = plan.hand_back(&codex_home, Some((&acc_id, &profile_dir)));
            fs::set_permissions(&plan.state, fs::Permissions::from_mode(0o700)).unwrap();
            proptest::prop_assert!(mid_fail.is_err());
            proptest::prop_assert_eq!(
                fs::read_to_string(codex_home.join("config.toml")).unwrap(),
                managed_cfg
            );
            proptest::prop_assert!(plan.shim_dir().join("codex").is_symlink());
            proptest::prop_assert!(
                !auth_path.exists(),
                "transferred auth.json must be rolled back when marker write fails"
            );
            proptest::prop_assert!(!plan.handed_back());

            // Restore pre-existing user auth.json -> hand_back succeeds and preserves it.
            fs::write(&auth_path, &existing_auth).unwrap();
            plan.hand_back(&codex_home, None).unwrap();
            proptest::prop_assert!(plan.handed_back());
            proptest::prop_assert_eq!(fs::read(&auth_path).unwrap(), existing_auth);

            // Simulate partial prior reenable: some shims already point back to plan.binary().
            for shim in &pre_restore_subset {
                let p = plan.shim_dir().join(shim);
                if !p.exists() {
                    symlink(plan.binary(), &p).unwrap();
                }
            }
            let reenabled = plan.reenable(&codex_home);
            let cfg_after = fs::read_to_string(codex_home.join("config.toml")).unwrap();
            let still_hb = plan.handed_back();
            let uninstalled = plan.uninstall(false);
            let orphaned_shims: Vec<&str> = pre_restore_subset
                .iter()
                .copied()
                .filter(|shim| plan.shim_dir().join(shim).symlink_metadata().is_ok())
                .collect();
            let _ = fs::remove_dir_all(&dir);

            proptest::prop_assert!(reenabled.is_ok(), "reenable failed with pre-restored shims: {reenabled:?}");
            proptest::prop_assert!(!still_hb);
            proptest::prop_assert_eq!(cfg_after, managed_cfg);
            proptest::prop_assert!(uninstalled.unwrap().is_empty());
            proptest::prop_assert!(
                orphaned_shims.is_empty(),
                "pre-restored shims were not re-adopted into install.json: {:?}",
                orphaned_shims
            );
        }
    }

    // BUG-29: Missing/mismatched layout fields and unreadable hand-back.json must always error,
    // and failed uninstall must keep ownership in install.json until retry succeeds.
    proptest::proptest! {
        #![proptest_config(prop_cfg(12))]

        #[test]
        fn prop_bug29_strict_layout_unreadable_handback_and_uninstall_ownership(
            bad_mode in 0u8..4,
            other_suffix in "[a-z0-9]{2,8}",
        ) {
            let (dir, plan) = temp_plan("bug29");
            fs::create_dir_all(&dir).unwrap();
            let artifact = dir.join("artifact");
            fs::write(&artifact, b"bin").unwrap();
            plan.install(&artifact, false).unwrap();

            let orig = fs::read(plan.state.join("install.json")).unwrap();
            let mut mutated: Value = serde_json::from_slice(&orig).unwrap();
            match bad_mode {
                0 => {
                    mutated.as_object_mut().unwrap().remove("layout");
                }
                1 => {
                    mutated["layout"]["prefix"] = json!(format!("/tmp/wrong-{other_suffix}"));
                }
                2 => {
                    mutated["layout"]["home"] = json!(format!("/tmp/wrong-{other_suffix}"));
                }
                _ => {
                    mutated["schema"] = json!(99);
                }
            }
            fs::write(
                plan.state.join("install.json"),
                serde_json::to_vec(&mutated).unwrap(),
            )
            .unwrap();
            let bad_load = plan.load_manifest();
            fs::write(plan.state.join("install.json"), &orig).unwrap();
            proptest::prop_assert!(bad_load.is_err());

            // Directory at hand-back.json triggers non-NotFound read error that must propagate.
            let hb_path = plan.state.join("hand-back.json");
            fs::create_dir(&hb_path).unwrap();
            let bad_uninst = plan.uninstall(false);
            let manifest_kept = plan.state.join("install.json").is_file();
            fs::remove_dir(&hb_path).unwrap();
            proptest::prop_assert!(bad_uninst.is_err());
            proptest::prop_assert!(manifest_kept);

            // Unwritable bin dir causes partial uninstall failure; manifest must retain binary until retry.
            let bin_dir = plan.binary().parent().unwrap().to_path_buf();
            fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o500)).unwrap();
            let fail_uninst = plan.uninstall(false);
            fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700)).unwrap();
            let retained = plan.load_manifest().unwrap().unwrap();
            let retry_uninst = plan.uninstall(false);
            let manifest_gone = !plan.state.join("install.json").exists();
            let _ = fs::remove_dir_all(&dir);

            proptest::prop_assert!(fail_uninst.is_err());
            proptest::prop_assert!(retained.contains_key(&plan.binary()));
            proptest::prop_assert!(retry_uninst.unwrap().is_empty());
            proptest::prop_assert!(manifest_gone);
        }
    }
}
