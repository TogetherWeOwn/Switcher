//! Linux installation, systemd autostart, Codex setup/hand-back, and signed updates.
use super::*;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, io};
use switcher_harness_codex::setup::{self, ConfigStatus, HandBack};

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

#[derive(Clone, Debug, PartialEq, Eq)]
enum Fingerprint {
    Absent,
    File { sha256: String, mode: u32 },
    Link { target: String },
    Other,
}

impl Fingerprint {
    fn of_path(path: &Path) -> Result<Self> {
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::Absent),
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            let target = fs::read_link(path)?
                .to_str()
                .ok_or_else(|| Error::new(409, "invalid symlink target"))?
                .to_owned();
            return Ok(Self::Link { target });
        }
        if meta.is_file() {
            return Ok(Self::File {
                sha256: sha256_hex(&fs::read(path)?),
                mode: meta.permissions().mode() & 0o777,
            });
        }
        Ok(Self::Other)
    }

    fn to_json(&self) -> Value {
        match self {
            Self::File { sha256, mode } => json!({"kind":"file","sha256":sha256,"mode":mode}),
            Self::Link { target } => json!({"kind":"link","target":target}),
            Self::Absent => json!({"kind":"absent"}),
            Self::Other => json!({"kind":"other"}),
        }
    }

    fn from_json(v: &Value) -> Result<Self> {
        match v["kind"].as_str() {
            Some("file") => Ok(Self::File {
                sha256: v["sha256"]
                    .as_str()
                    .ok_or_else(|| Error::new(409, "invalid manifest entry"))?
                    .into(),
                mode: v["mode"]
                    .as_u64()
                    .and_then(|m| u32::try_from(m).ok())
                    .ok_or_else(|| Error::new(409, "invalid manifest mode"))?,
            }),
            Some("link") => Ok(Self::Link {
                target: v["target"]
                    .as_str()
                    .ok_or_else(|| Error::new(409, "invalid link target"))?
                    .into(),
            }),
            Some("absent") => Ok(Self::Absent),
            _ => Err(Error::new(409, "invalid manifest fingerprint")),
        }
    }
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
    let staged = local_file::StagedFile::write(dir, bytes, mode)?;
    staged.replace(path)?;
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
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| Error::new(409, format!("systemctl failed: {e}")))?;
    if !status.success() {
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

    fn user_unit(&self) -> PathBuf {
        self.units.join("switcher.service")
    }

    fn autostart_link(&self) -> PathBuf {
        self.units.join("default.target.wants/switcher.service")
    }

    fn manifest_path(&self) -> PathBuf {
        self.state.join("install.json")
    }

    fn hand_back_path(&self) -> PathBuf {
        self.state.join("hand-back.json")
    }

    fn previous_binary(&self) -> PathBuf {
        self.binary().with_file_name("switcher.prev")
    }

    fn handed_back(&self) -> bool {
        self.hand_back_path().symlink_metadata().is_ok()
    }

    fn load_manifest(&self) -> Result<Option<BTreeMap<PathBuf, Fingerprint>>> {
        let path = self.manifest_path();
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let v: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::new(409, "invalid install manifest"))?;
        let obj = v["files"]
            .as_object()
            .ok_or_else(|| Error::new(409, "invalid install manifest"))?;
        let mut files = BTreeMap::new();
        for (p, fp) in obj {
            files.insert(PathBuf::from(p), Fingerprint::from_json(fp)?);
        }
        Ok(Some(files))
    }

    fn save_manifest(&self, files: &BTreeMap<PathBuf, Fingerprint>) -> Result<()> {
        ensure_dir(&self.state, 0o700)?;
        let map: BTreeMap<_, _> = files
            .iter()
            .map(|(p, fp)| (p.to_string_lossy().into_owned(), fp.to_json()))
            .collect();
        let data = serde_json::to_vec(&json!({"schema": 1, "files": map}))?;
        atomic_write(&self.manifest_path(), &data, 0o600)
    }

    fn render_unit(&self) -> Result<Vec<u8>> {
        let bin = path_text(&self.binary())?
            .replace('%', "%%")
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let marker = path_text(&self.hand_back_path())?.replace('%', "%%");
        let mut out = String::new();
        for line in UNIT.lines() {
            if line.starts_with("ExecStart=") {
                out.push_str(&line.replace("%h/.local/bin/switcher", &bin));
            } else if line.starts_with("ConditionPathExists=") {
                out.push_str(
                    &line.replace("%h/.local/state/switcher/lifecycle/hand-back.json", &marker),
                );
            } else {
                out.push_str(line);
            }
            out.push('\n');
        }
        Ok(out.into_bytes())
    }

    pub fn install(&self, artifact: &Path, use_systemd: bool) -> Result<()> {
        if self.handed_back() {
            return Err(Error::new(409, "Switcher is handed back"));
        }
        let mut files = self.load_manifest()?.unwrap_or_default();
        let bytes = fs::read(artifact)?;
        let bin_fp = Fingerprint::File {
            sha256: sha256_hex(&bytes),
            mode: 0o755,
        };
        let binary = self.binary();
        if files.get(&binary).is_some_and(|e| e != &bin_fp) {
            return Err(Error::new(
                409,
                "use a signed update to replace the installed binary",
            ));
        }
        check_conflict(&binary, files.get(&binary))?;
        atomic_write(&binary, &bytes, 0o755)?;
        files.insert(binary.clone(), bin_fp);

        let target = path_text(&binary)?.to_owned();
        let link_fp = Fingerprint::Link {
            target: target.clone(),
        };
        for name in SHIM_NAMES {
            let p = self.shim_dir().join(name);
            check_conflict(&p, files.get(&p))?;
            atomic_symlink(&p, &target)?;
            files.insert(p, link_fp.clone());
        }

        let unit_bytes = self.render_unit()?;
        let unit = self.user_unit();
        check_conflict(&unit, files.get(&unit))?;
        atomic_write(&unit, &unit_bytes, 0o644)?;
        files.insert(
            unit,
            Fingerprint::File {
                sha256: sha256_hex(&unit_bytes),
                mode: 0o644,
            },
        );
        self.save_manifest(&files)?;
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
            let current = Fingerprint::of_path(path)?;
            if &current == expected {
                let _ = fs::remove_file(path);
            } else if current != Fingerprint::Absent {
                preserved.push(path.clone());
            }
        }
        let _ = fs::remove_file(self.hand_back_path());
        let _ = fs::remove_file(self.manifest_path());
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
        let unit = self.user_unit();
        if files.get(&unit) != Some(&Fingerprint::of_path(&unit)?) {
            return Ok("Modified");
        }
        let link = self.autostart_link();
        let current = Fingerprint::of_path(&link)?;
        Ok(match files.get(&link) {
            Some(expected) if *expected == current => "Enabled",
            None if current == Fingerprint::Absent => "Disabled",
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
        let link = self.autostart_link();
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
                Fingerprint::Link {
                    target: target.into(),
                },
            );
        } else {
            let current = Fingerprint::of_path(&link)?;
            if let Some(expected) = files.get(&link) {
                if &current == expected {
                    let _ = fs::remove_file(&link);
                    files.remove(&link);
                } else if current == Fingerprint::Absent {
                    files.remove(&link);
                } else {
                    return Err(Error::new(409, "autostart link modified externally"));
                }
            }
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
        if self.handed_back() {
            let v: Value = serde_json::from_slice(&fs::read(self.hand_back_path())?)?;
            return Ok(v["codex_login"].as_str().unwrap_or("preserved").into());
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let mut suspended = Vec::new();
        for path in SHIM_NAMES
            .into_iter()
            .map(|n| self.shim_dir().join(n))
            .chain(std::iter::once(self.autostart_link()))
        {
            if let Some(expected) = files.get(&path) {
                if &Fingerprint::of_path(&path)? == expected {
                    let _ = fs::remove_file(&path);
                    suspended.push(json!({"path": path, "entry": expected.to_json()}));
                    files.remove(&path);
                }
            }
        }
        if codex_home.join("config.toml").exists() {
            if setup::inspect_config(codex_home)? == ConfigStatus::LegacySwitcherPresent {
                setup::remove_legacy(codex_home)?;
            } else {
                setup::restore_config(codex_home)?;
            }
        }
        let outcome = match setup::hand_back(codex_home, selected.map(|(id, _)| id))? {
            HandBack::PreserveExisting => "Preserved",
            HandBack::NoInstallation => "NoInstallation",
            HandBack::NoSelection => "NoSelection",
            HandBack::Ineligible(_) => "Ineligible",
            HandBack::Eligible(_) => {
                let src = selected.unwrap().1.join("auth.json");
                if let Some(bytes) = fs::read(&src).ok().filter(|b| !b.is_empty()) {
                    let dst = codex_home.join("auth.json");
                    let mut f = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&dst)?;
                    f.write_all(&bytes)?;
                    f.sync_all()?;
                    "Transferred"
                } else {
                    "NoFileLogin"
                }
            }
        };
        ensure_dir(&self.state, 0o700)?;
        let record = json!({
            "schema": 1,
            "suspended": suspended,
            "codex_login": outcome,
        });
        atomic_write(&self.hand_back_path(), &serde_json::to_vec(&record)?, 0o600)?;
        self.save_manifest(&files)?;
        Ok(outcome.into())
    }

    fn reenable(&self) -> Result<()> {
        if !self.handed_back() {
            return Ok(());
        }
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let record: Value = serde_json::from_slice(&fs::read(self.hand_back_path())?)?;
        if let Some(items) = record["suspended"].as_array() {
            for item in items {
                let Some(path) = item["path"].as_str().map(PathBuf::from) else {
                    continue;
                };
                if let Ok(Fingerprint::Link { target }) = Fingerprint::from_json(&item["entry"]) {
                    if Fingerprint::of_path(&path)? == Fingerprint::Absent {
                        atomic_symlink(&path, &target)?;
                        files.insert(path, Fingerprint::Link { target });
                    }
                }
            }
        }
        let _ = fs::remove_file(self.hand_back_path());
        self.save_manifest(&files)
    }

    fn update(&self, dir: &Path, key_path: &Path, install: bool) -> Result<Value> {
        let Some(mut files) = self.load_manifest()? else {
            return Err(Error::new(409, "Switcher is not installed"));
        };
        let key_bytes = fs::read(key_path)?;
        let key = VerifyingKey::from_bytes(
            key_bytes
                .as_slice()
                .try_into()
                .map_err(|_| Error::new(409, "invalid release signing key"))?,
        )
        .map_err(|_| Error::new(409, "invalid release signing key"))?;
        let manifest = fs::read(dir.join("manifest.json"))?;
        let sig_bytes = fs::read(dir.join("manifest.sig"))?;
        let sig = Signature::from_slice(&sig_bytes)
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
        let current_fp = Fingerprint::of_path(&binary)?;
        let expected_fp = files
            .get(&binary)
            .ok_or_else(|| Error::new(409, "missing installed binary record"))?;
        if &current_fp != expected_fp {
            return Err(Error::new(409, "installed binary was modified externally"));
        }
        let current_sha = match expected_fp {
            Fingerprint::File { sha256, .. } => sha256.as_str(),
            _ => return Err(Error::new(409, "invalid installed binary record")),
        };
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
            let backup = self.previous_binary();
            atomic_write(&backup, &fs::read(&binary)?, 0o755)?;
            atomic_write(&binary, &artifact, 0o755)?;
            files.insert(backup, current_fp);
            files.insert(
                binary,
                Fingerprint::File {
                    sha256: digest.into(),
                    mode: 0o755,
                },
            );
            self.save_manifest(&files)?;
            installed = true;
        }
        Ok(json!({
            "version": version,
            "available": available && !installed,
            "restart_required": installed,
            "installed": installed,
        }))
    }
}

fn check_conflict(path: &Path, expected: Option<&Fingerprint>) -> Result<()> {
    let current = Fingerprint::of_path(path)?;
    let expected = expected.unwrap_or(&Fingerprint::Absent);
    if &current != expected && current != Fingerprint::Absent {
        return Err(Error::new(
            409,
            format!("conflicting file exists at {}", path.display()),
        ));
    }
    Ok(())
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
                        return Err(Error::new(
                            409,
                            "restore or remove legacy Codex routing before enabling managed profiles",
                        ));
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
            return Ok(json!({
                "codex": format!("{:?}", setup::inspect_config(&native)?),
                "managed_profiles": managed,
                "model_relay_available": false,
            }));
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
            ("GET", ["handback"]) => Ok(json!({
                "handed_back": plan.handed_back(),
                "installed": plan.load_manifest()?.is_some(),
            })),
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
                    plan.reenable()?;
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
                "status": if env::var_os("SWITCHER_UPDATE_DIR").is_some()
                    && env::var_os("SWITCHER_UPDATE_KEY").is_some()
                {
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
                let dir = configured("SWITCHER_UPDATE_DIR")?;
                let key = configured("SWITCHER_UPDATE_KEY")?;
                plan.update(&dir, &key, path.len() == 1)
            }
            _ => Err(missing()),
        }
    }
}
