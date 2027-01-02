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
use std::process::{Command, Stdio};
use std::{env, io};

const UNIT: &str = include_str!("../../../packaging/systemd/switcher.service");
const SHIM_NAMES: [&str; 8] = [
    "codex",
    "claude",
    "agy",
    "antigravity",
    "grok",
    "opencode",
    "gemini",
    "copilot",
];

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
    local_file::StagedFile::write(dir, bytes, mode)?.replace(path)?;
    Ok(())
}

fn atomic_symlink(path: &Path, target: &str) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::new(409, "missing parent"))?;
    ensure_dir(dir, 0o755)?;
    let tmp = dir.join(format!(
        ".switcher-link-{}.tmp",
        local_file::random_hex::<8>()?
    ));
    symlink(target, &tmp)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    let ok = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| Error::new(409, format!("systemctl failed: {e}")))?
        .success();
    if !ok {
        return Err(Error::new(409, "systemctl --user command failed"));
    }
    Ok(())
}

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

    fn recover_pending(&self) -> Result<()> {
        let pending_path = self.state.join("install.pending");
        let bytes = match fs::read(&pending_path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let owned: BTreeMap<PathBuf, Value> = fs::read(self.state.join("install.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["files"].as_object().cloned())
            .map(|o| o.into_iter().map(|(k, v)| (PathBuf::from(k), v)).collect())
            .unwrap_or_default();
        if let Ok(paths) = serde_json::from_slice::<Vec<String>>(&bytes) {
            for p in paths {
                let path = PathBuf::from(p);
                if !owned.contains_key(&path) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        let _ = fs::remove_file(pending_path);
        Ok(())
    }

    fn load_manifest(&self) -> Result<Option<BTreeMap<PathBuf, Value>>> {
        self.recover_pending()?;
        let bytes = match fs::read(self.state.join("install.json")) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let v: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::new(409, "invalid install manifest"))?;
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
            &serde_json::to_vec(&json!({"schema": 1, "files": map}))?,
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
        let all_paths: Vec<PathBuf> = std::iter::once(binary.clone())
            .chain(SHIM_NAMES.into_iter().map(|n| self.shim_dir().join(n)))
            .chain(std::iter::once(unit.clone()))
            .collect();
        for path in &all_paths {
            check_conflict(path, files.get(path))?;
        }
        let pending: Vec<String> = all_paths
            .iter()
            .filter(|p| !files.contains_key(*p))
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let target = path_text(&binary)?.to_owned();
        let unit_bytes = self.render_unit()?;
        ensure_dir(&self.state, 0o700)?;
        atomic_write(
            &self.state.join("install.pending"),
            &serde_json::to_vec(&pending)?,
            0o600,
        )?;
        atomic_write(&binary, &bytes, 0o755)?;
        files.insert(binary, bin_fp);

        let link_fp = json!({"link": target, "sha256": sha256_hex(target.as_bytes())});
        for name in SHIM_NAMES {
            let p = self.shim_dir().join(name);
            atomic_symlink(&p, &target)?;
            files.insert(p, link_fp.clone());
        }

        atomic_write(&unit, &unit_bytes, 0o644)?;
        files.insert(
            unit,
            json!({"file": sha256_hex(&unit_bytes), "mode": 0o644}),
        );
        self.save_manifest(&files)?;
        let _ = fs::remove_file(self.state.join("install.pending"));
        if use_systemd {
            systemctl(&["daemon-reload"])?;
        }
        Ok(())
    }

    pub fn uninstall(&self, use_systemd: bool) -> Result<Vec<PathBuf>> {
        let Some(files) = self.load_manifest()? else {
            return Ok(Vec::new());
        };
        let mut preserved = Vec::new();
        for (path, expected) in &files {
            let current = fingerprint(path)?;
            if &current == expected {
                let _ = fs::remove_file(path);
            } else if !current.is_null() {
                preserved.push(path.clone());
            }
        }
        let _ = fs::remove_file(self.state.join("hand-back.json"));
        let _ = fs::remove_file(self.state.join("install.json"));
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
        let marker = self.state.join("hand-back.json");
        if self.handed_back() {
            let v: Value = serde_json::from_slice(&fs::read(&marker)?)?;
            return Ok(v["codex_login"].as_str().unwrap_or("preserved").into());
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        // Validate and clean Codex config BEFORE removing any shims or autostart links.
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
        let clean_cfg_fp = fingerprint(&config_path)?;
        let config_backup = match orig_cfg {
            Some((bytes, mode, fp)) if fp != clean_cfg_fp => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|_| Error::new(409, "invalid Codex config encoding"))?;
                json!({"text": text, "mode": mode, "fingerprint": fp})
            }
            _ => Value::Null,
        };
        let hb_plan = setup::hand_back(codex_home, selected.map(|(id, _)| id))?;
        let mut suspended = BTreeMap::new();
        for path in SHIM_NAMES
            .into_iter()
            .map(|n| self.shim_dir().join(n))
            .chain(std::iter::once(
                self.units.join("default.target.wants/switcher.service"),
            ))
        {
            if let Some(expected) = files.get(&path) {
                if &fingerprint(&path)? == expected {
                    let _ = fs::remove_file(&path);
                    suspended.insert(path.to_string_lossy().into_owned(), expected.clone());
                    files.remove(&path);
                }
            }
        }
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
                    let mut f = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(codex_home.join("auth.json"))?;
                    f.write_all(&bytes)?;
                    f.sync_all()?;
                    "Transferred"
                } else {
                    "NoFileLogin"
                }
            }
        };
        ensure_dir(&self.state, 0o700)?;
        atomic_write(
            &marker,
            &serde_json::to_vec(&json!({
                "schema": 1,
                "codex_home": codex_home,
                "suspended": suspended,
                "codex_config": clean_cfg_fp,
                "config_backup": config_backup,
                "codex_login": outcome,
            }))?,
            0o600,
        )?;
        self.save_manifest(&files)?;
        Ok(outcome.into())
    }

    fn reenable(&self, codex_home: &Path) -> Result<()> {
        if !self.handed_back() {
            return Ok(());
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let marker = self.state.join("hand-back.json");
        let record: Value = serde_json::from_slice(&fs::read(&marker)?)?;
        if let Some(backup) = record.get("config_backup").filter(|v| v.is_object()) {
            let config_path = codex_home.join("config.toml");
            if fingerprint(&config_path)? == record["codex_config"] {
                let text = backup["text"]
                    .as_str()
                    .ok_or_else(|| Error::new(409, "invalid Codex config backup"))?;
                let mode = backup["mode"].as_u64().unwrap_or(0o600) as u32 & 0o777;
                atomic_write(&config_path, text.as_bytes(), mode)?;
            }
        }
        for (path_s, entry) in record["suspended"].as_object().into_iter().flatten() {
            let path = PathBuf::from(path_s);
            if let Some(target) = entry["link"].as_str() {
                if fingerprint(&path)?.is_null() {
                    atomic_symlink(&path, target)?;
                    files.insert(path, entry.clone());
                }
            }
        }
        let _ = fs::remove_file(marker);
        self.save_manifest(&files)
    }

    fn update(&self, dir: &Path, key_path: &Path, install: bool) -> Result<Value> {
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
            atomic_write(&backup, &fs::read(&binary)?, 0o755)?;
            atomic_write(&binary, &artifact, 0o755)?;
            files.insert(backup, current_fp);
            files.insert(binary, json!({"file": digest, "mode": 0o755}));
            self.save_manifest(&files)?;
            installed = true;
        }
        Ok(
            json!({"version": version, "available": available && !installed, "restart_required": installed, "installed": installed}),
        )
    }
}

impl Service {
    pub(super) fn lifecycle(&mut self, method: &str, path: &[&str], body: &Value) -> Result<Value> {
        if method == "GET" && env::var_os("HOME").is_none() {
            return match path {
                ["cli-setup"] => {
                    Ok(json!({"codex":"HOME unavailable","model_relay_available":false}))
                }
                ["update"] => {
                    Ok(json!({"version":env!("CARGO_PKG_VERSION"),"status":"HOME unavailable"}))
                }
                ["handback"] => Ok(json!({"handed_back":null,"installed":null})),
                ["autostart"] => Ok(json!({"enabled":null,"status":"HOME unavailable"})),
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
            return Ok(
                json!({"codex": format!("{:?}", setup::inspect_config(&native)?), "managed_profiles": managed, "model_relay_available": false}),
            );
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
                Ok(json!({"enabled": status == "Enabled", "status": status}))
            }
            ("GET", ["handback"]) => Ok(
                json!({"handed_back": plan.handed_back(), "installed": plan.load_manifest()?.is_some()}),
            ),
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
                Ok(json!({"handed_back": enabled, "login": login}))
            }
            ("GET", ["update"]) => Ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "installed": plan.load_manifest()?.is_some(),
                "status": if env::var_os("SWITCHER_UPDATE_DIR").is_some() && env::var_os("SWITCHER_UPDATE_KEY").is_some() {
                    "ready to check"
                } else {
                    "signed update source not configured"
                },
            })),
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
        let dir = std::env::temp_dir().join(format!(
            "switcher-life-reg-{}",
            local_file::random_hex::<8>().unwrap()
        ));
        let plan = InstallPlan {
            home: dir.clone(),
            prefix: dir.join(".local"),
            units: dir.join(".config/systemd/user"),
            state: dir.join(".local/state/switcher/lifecycle"),
        };
        let artifact = dir.join("artifact");
        fs::create_dir_all(plan.shim_dir()).unwrap();
        fs::write(&artifact, b"bin").unwrap();
        // Conflicting shim must prevent writing binary.
        fs::write(plan.shim_dir().join("codex"), b"user").unwrap();
        assert!(plan.install(&artifact, false).is_err());
        assert!(!plan.binary().exists());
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
        // Simulated interrupted install recovers cleanly on retry.
        fs::write(plan.binary(), b"partial").unwrap();
        fs::write(
            plan.state.join("install.pending"),
            serde_json::to_vec(&vec![plan.binary().to_string_lossy().into_owned()]).unwrap(),
        )
        .unwrap();
        plan.install(&artifact, false).unwrap();
        assert_eq!(fs::read(plan.binary()).unwrap(), b"bin");
        assert!(plan.uninstall(false).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
