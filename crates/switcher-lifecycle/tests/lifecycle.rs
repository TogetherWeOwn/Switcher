use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_domain::AccountId;
use switcher_harness_codex::setup::{self, AuthStore, ConfigStatus};
use switcher_lifecycle::{
    AutostartStatus, CodexSelection, Confirmation, Error, FilesystemOnly, HandBackManager,
    InstallPlan, KeepAwakeIntent, LocalService, LoginOutcome, Result, UpdateCheck, UpdateManager,
    UpdateOutcome, UpdateProgress, SHIM_NAMES,
};

const ORIGINAL: &[u8] = b"#!/bin/sh\nprintf '%s\\n' \"$0\"\n";
const UPGRADE: &[u8] = b"#!/bin/sh\nprintf 'upgraded\\n'\n";
const NEXT: &[u8] = b"#!/bin/sh\nprintf 'another release\\n'\n";
const LOGIN: &[u8] = b"synthetic-local-login-fixture";
const CRASH: i32 = 77;

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "switcher-lifecycle-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
                Err(error) => panic!("create test home: {error}"),
            }
        }
    }

    fn install(&self, service: &dyn LocalService) -> InstallPlan {
        let path = self.0.join("fixture-artifact");
        fs::write(&path, ORIGINAL).unwrap();
        let plan = plan(&self.0);
        plan.install(&path, service).unwrap();
        fs::remove_file(path).unwrap();
        plan
    }

    fn seed_codex(&self, config: &str) -> PathBuf {
        let native = self.0.join(".codex");
        fs::create_dir_all(&native).unwrap();
        fs::write(native.join("config.toml"), config).unwrap();
        setup::install_config(&native).unwrap();
        native
    }

    fn selection(&self) -> CodexSelection {
        let root = self.0.join("profiles");
        let account = root.join("fixture");
        fs::create_dir_all(&account).unwrap();
        fs::write(account.join("auth.json"), LOGIN).unwrap();
        CodexSelection::new(AccountId::new("fixture").unwrap(), root).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn plan(home: &Path) -> InstallPlan {
    InstallPlan::new(home, None).unwrap()
}

fn release(version: &str, artifact: &[u8]) -> Vec<u8> {
    json!({
        "schema": 1, "os": "linux", "arch": std::env::consts::ARCH,
        "version": version, "sha256": format!("{:x}", Sha256::digest(artifact)),
    })
    .to_string()
    .into_bytes()
}

// Deterministic authenticity fixture. The production hook is responsible for a trusted signature.
fn signature_for(manifest: &[u8]) -> Vec<u8> {
    Sha256::digest(manifest).to_vec()
}

fn signature_fixture(manifest: &[u8], signature: &[u8]) -> bool {
    signature_for(manifest) == signature
}

#[test]
fn install_shims_and_uninstall_only_owned_files() {
    let home = Home::new();
    let plan = home.install(&FilesystemOnly);
    let source = home.0.join("fixture-artifact");
    fs::write(&source, ORIGINAL).unwrap();
    let manifest = plan.install(&source, &FilesystemOnly).unwrap();
    fs::remove_file(source).unwrap();
    assert_eq!(manifest.paths().count(), 10);
    assert_eq!(
        manifest.sha256(&plan.binary()).unwrap(),
        format!("{:x}", Sha256::digest(ORIGINAL))
    );
    for shim in SHIM_NAMES {
        let path = plan.shim_dir().join(shim);
        assert_eq!(path.read_link().unwrap(), plan.binary());
        let output = Command::new(&path).output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            path.to_str().unwrap()
        );
    }
    let edited = plan.user_unit();
    fs::write(&edited, b"# local changes\n").unwrap();
    let report = plan.uninstall(&FilesystemOnly).unwrap();
    assert_eq!(report.preserved.as_slice(), std::slice::from_ref(&edited));
    assert_eq!(fs::read(&edited).unwrap(), b"# local changes\n");
    assert!(!plan.binary().exists());
    assert!(!plan.binary().with_file_name("switcher.prev").exists());
    assert_eq!(fs::read_dir(plan.shim_dir()).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(plan.binary().parent().unwrap())
            .unwrap()
            .count(),
        0
    );
    assert!(plan.manifest().unwrap().is_none());
    assert!(plan
        .uninstall(&FilesystemOnly)
        .unwrap()
        .preserved
        .is_empty());
}

#[test]
fn autostart_in_a_headless_home() {
    let home = Home::new();
    let helper = env!("CARGO_BIN_EXE_switcher-lifecycle");
    let source = home.0.join("fixture-artifact");
    fs::write(&source, ORIGINAL).unwrap();
    let prefix = home.0.join("custom prefix");
    let config = home.0.join("user config");
    let state = home.0.join("user state");
    let command = |args: &[&str]| {
        let output = Command::new(helper)
            .arg("--files-only")
            .args(args)
            .env("HOME", &home.0)
            .env("SWITCHER_PREFIX", &prefix)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", &state)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    command(&["install", source.to_str().unwrap()]);
    let plan = InstallPlan::with_xdg(
        home.0.clone(),
        Some(prefix.clone()),
        config.clone(),
        state.clone(),
    )
    .unwrap();
    let unit = fs::read_to_string(plan.user_unit()).unwrap();
    assert!(unit.contains("WantedBy=default.target"));
    assert!(unit.contains(plan.binary().to_str().unwrap()));
    assert_eq!(command(&["autostart", "status"]).trim(), "Disabled");
    assert_eq!(command(&["autostart", "enable"]).trim(), "Enabled");
    assert_eq!(command(&["autostart", "enable"]).trim(), "Enabled");
    assert_eq!(
        plan.autostart_link().canonicalize().unwrap(),
        plan.user_unit()
    );
    assert_eq!(plan.autostart_status().unwrap(), AutostartStatus::Enabled);
    assert_eq!(command(&["autostart", "disable"]).trim(), "Disabled");
    assert_eq!(command(&["autostart", "disable"]).trim(), "Disabled");
    symlink("external.service", plan.autostart_link()).unwrap();
    assert_eq!(plan.autostart_status().unwrap(), AutostartStatus::Modified);
    assert!(matches!(
        plan.set_autostart(false, &FilesystemOnly),
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        plan.autostart_link().read_link().unwrap(),
        Path::new("external.service")
    );
}

#[test]
fn update_check_signature_and_checksum_duplicate_install_and_rollback() {
    let home = Home::new();
    let plan = home.install(&FilesystemOnly);
    let manager = UpdateManager::new(&plan, &FilesystemOnly, &signature_fixture);
    let manifest = release("2.0.0", UPGRADE);
    let signature = signature_for(&manifest);
    let intent = KeepAwakeIntent::UntilUnixSeconds(1_900_000_000);
    let previous = plan.binary().with_file_name("switcher.prev");

    assert!(matches!(
        manager.check(&manifest, &[]),
        Err(Error::Signature)
    ));
    assert!(matches!(
        manager.check(&manifest, b"wrong"),
        Err(Error::Signature)
    ));
    let mut tampered = manifest.clone();
    tampered.push(b' ');
    assert!(matches!(
        manager.check(&tampered, &signature),
        Err(Error::Signature)
    ));
    assert!(matches!(
        manager.check(&manifest, &signature).unwrap(),
        UpdateCheck::Available(_)
    ));
    assert_eq!(fs::read(plan.binary()).unwrap(), ORIGINAL);
    assert!(!previous.exists());
    assert!(matches!(
        manager.install(&manifest, &signature, NEXT, Some(intent), |_| panic!(
            "unexpected write"
        )),
        Err(Error::Checksum)
    ));
    assert!(!previous.exists());

    let mut events = Vec::new();
    let installed = manager
        .install(&manifest, &signature, UPGRADE, Some(intent), |event| {
            events.push(event);
            let duplicate = manager.install(&manifest, &signature, UPGRADE, None, |_| {});
            assert!(matches!(duplicate, Err(Error::Busy)));
        })
        .unwrap();
    let UpdateOutcome::Installed(installed) = installed else {
        panic!("expected an upgrade")
    };
    assert_eq!(
        events,
        [UpdateProgress::BackupReady, UpdateProgress::BinarySwapped]
    );
    assert_eq!(fs::read(plan.binary()).unwrap(), UPGRADE);
    assert_eq!(fs::read(&previous).unwrap(), ORIGINAL);
    assert_eq!(
        manager.check(&manifest, &signature).unwrap(),
        UpdateCheck::Current(installed.clone())
    );
    assert_eq!(
        manager
            .install(&manifest, &signature, UPGRADE, None, |_| panic!(
                "unexpected write"
            ))
            .unwrap(),
        UpdateOutcome::AlreadyCurrent(installed.clone())
    );
    assert_eq!(
        manager.pending_keep_awake().unwrap(),
        Some((installed.sha256.clone(), intent))
    );
    assert!(!manager.acknowledge_keep_awake("stale", intent).unwrap());
    assert!(manager
        .acknowledge_keep_awake(&installed.sha256, intent)
        .unwrap());
    assert_eq!(manager.pending_keep_awake().unwrap(), None);

    assert!(manager.rollback().unwrap());
    assert!(!manager.rollback().unwrap());
    assert!(!previous.exists());
    assert_eq!(fs::read(plan.binary()).unwrap(), ORIGINAL);
}

#[test]
fn interrupted_upgrade_restores_binary_and_earlier_backup() {
    let home = Home::new();
    let plan = home.install(&FilesystemOnly);
    let manager = UpdateManager::new(&plan, &FilesystemOnly, &signature_fixture);
    let manifest = release("2.0.0", UPGRADE);
    let signature = signature_for(&manifest);
    let intent = KeepAwakeIntent::Indefinite;
    manager
        .install(&manifest, &signature, UPGRADE, Some(intent), |_| {})
        .unwrap();
    crash_worker(&home.0, "update");
    let backup = plan.binary().with_file_name("switcher.prev");
    assert_eq!(fs::read(plan.binary()).unwrap(), NEXT);
    assert_eq!(fs::read(&backup).unwrap(), UPGRADE);
    assert!(manager.check(&manifest, &signature).is_err());
    let recovery = plan.recover(&FilesystemOnly).unwrap();
    assert!(recovery.rolled_back);
    assert!(recovery.preserved.is_empty());
    assert!(!plan.recover(&FilesystemOnly).unwrap().rolled_back);
    assert_eq!(fs::read(plan.binary()).unwrap(), UPGRADE);
    assert_eq!(fs::read(&backup).unwrap(), ORIGINAL);
    assert_eq!(manager.pending_keep_awake().unwrap().unwrap().1, intent);
}

#[test]
fn update_aborts_when_the_installed_binary_changes_after_backup() {
    let home = Home::new();
    let plan = home.install(&FilesystemOnly);
    let manager = UpdateManager::new(&plan, &FilesystemOnly, &signature_fixture);
    let manifest = release("2.0.0", UPGRADE);
    let signature = signature_for(&manifest);
    let binary = plan.binary();
    let result = manager.install(&manifest, &signature, UPGRADE, None, |progress| {
        assert_eq!(progress, UpdateProgress::BackupReady);
        fs::write(&binary, b"user replaced the installed binary").unwrap();
    });
    assert!(matches!(result, Err(Error::Conflict(path)) if path == binary));
    assert!(!binary.with_file_name("switcher.prev").exists());
    assert_eq!(
        fs::read(&binary).unwrap(),
        b"user replaced the installed binary"
    );
    assert!(!plan.recover(&FilesystemOnly).unwrap().rolled_back);
}

struct Service {
    state: PathBuf,
    crash_on_reload: bool,
}

impl Service {
    fn new(home: &Path, crash_on_reload: bool) -> Self {
        Self {
            state: home.join("fixture-service-active"),
            crash_on_reload,
        }
    }
}

impl LocalService for Service {
    fn is_running(&self) -> Result<bool> {
        Ok(self.state.try_exists()?)
    }

    fn stop(&self) -> Result<()> {
        if self.is_running()? {
            fs::remove_file(&self.state)?;
        }
        Ok(())
    }

    fn start(&self) -> Result<()> {
        fs::write(&self.state, [])?;
        Ok(())
    }

    fn reload(&self) -> Result<()> {
        if self.crash_on_reload {
            std::process::exit(CRASH);
        }
        Ok(())
    }
}

#[test]
fn installed_login_and_external_edits_survive_hand_back_and_reenable() {
    let home = Home::new();
    let service = Service::new(&home.0, false);
    let plan = home.install(&service);
    plan.set_autostart(true, &service).unwrap();
    service.start().unwrap();
    let native = home.seed_codex("model_provider = \"native\"\n");
    let config = native.join("config.toml");
    let auth = native.join("auth.json");
    fs::write(&auth, b"existing synthetic fixture").unwrap();
    let remote = home.0.join("remote-host.toml");
    fs::write(&remote, b"paired host fixture\n").unwrap();
    let selection = home.selection();
    let manager = HandBackManager::new(&plan, &service);

    assert!(matches!(
        manager.hand_back(Confirmation::Preview, Some(&selection)),
        Err(Error::ConfirmationRequired)
    ));
    assert!(service.is_running().unwrap());
    let outcome = manager
        .hand_back(Confirmation::Confirmed, Some(&selection))
        .unwrap();
    assert!(outcome.handed_back);
    assert_eq!(outcome.codex_login, LoginOutcome::Preserved);
    assert_eq!(fs::read(&auth).unwrap(), b"existing synthetic fixture");
    assert_eq!(
        setup::inspect_config(&native).unwrap(),
        ConfigStatus::AlternateProviderSelected("native".into())
    );
    assert!(!service.is_running().unwrap());
    assert!(!plan.autostart_link().exists());
    assert_eq!(fs::read_dir(plan.shim_dir()).unwrap().count(), 0);

    fs::write(&config, "model_provider = \"edited\"\n# external comment\n").unwrap();
    fs::write(&auth, b"new official login fixture").unwrap();
    let external_shim = plan.shim_dir().join("grok");
    fs::write(&external_shim, b"user shim").unwrap();
    let repeat = manager
        .hand_back(Confirmation::Confirmed, Some(&selection))
        .unwrap();
    assert!(repeat.external_edits.contains(&config));
    let report = manager.reenable(Confirmation::Confirmed).unwrap().unwrap();
    assert!(!report.handed_back);
    for file in [&config, &auth, &external_shim] {
        assert!(report.external_edits.contains(file));
    }
    assert!(service.is_running().unwrap());
    assert_eq!(plan.autostart_status().unwrap(), AutostartStatus::Enabled);
    assert_eq!(fs::read(&auth).unwrap(), b"new official login fixture");
    assert_eq!(fs::read(&external_shim).unwrap(), b"user shim");
    assert_eq!(fs::read(&remote).unwrap(), b"paired host fixture\n");
    assert_eq!(
        setup::inspect_config(&native).unwrap(),
        ConfigStatus::SwitcherConfigured
    );
    assert!(manager.reenable(Confirmation::Confirmed).unwrap().is_none());

    manager.hand_back(Confirmation::Confirmed, None).unwrap();
    assert_eq!(
        fs::read_to_string(config).unwrap(),
        "model_provider = \"edited\"\n# external comment\n"
    );
    assert_eq!(fs::read(remote).unwrap(), b"paired host fixture\n");
}

#[test]
fn hand_back_copies_only_an_eligible_codex_file_login() {
    for (storage, outcome) in [
        ("file", LoginOutcome::Transferred),
        ("keyring", LoginOutcome::Ineligible(AuthStore::Keyring)),
        ("auto", LoginOutcome::Ineligible(AuthStore::Auto)),
    ] {
        let home = Home::new();
        let plan = home.install(&FilesystemOnly);
        let native = home.seed_codex(&format!("cli_auth_credentials_store = '{storage}'\n"));
        let selected = home.selection();
        let manager = HandBackManager::new(&plan, &FilesystemOnly);
        let report = manager
            .hand_back(Confirmation::Confirmed, Some(&selected))
            .unwrap();
        assert_eq!(report.codex_login, outcome);
        let auth = native.join("auth.json");
        if storage == "file" {
            assert_eq!(fs::read(&auth).unwrap(), LOGIN);
            assert_eq!(
                fs::metadata(&auth).unwrap().permissions().mode() & 0o777,
                0o600
            );
        } else {
            assert!(!auth.exists());
        }
        manager.reenable(Confirmation::Confirmed).unwrap();
        assert_eq!(auth.exists(), storage == "file");
    }
}

#[test]
fn hand_back_cleans_and_can_restore_recognized_legacy_codex_setup() {
    let home = Home::new();
    let plan = home.install(&FilesystemOnly);
    let native = home.0.join(".codex");
    fs::create_dir(&native).unwrap();
    let config = native.join("config.toml");
    let legacy = concat!(
        "model_provider = \"switcher\"\n# retain\n",
        "[model_providers.switcher]\nname = \"Switcher\"\n",
        "base_url = \"http://127.0.0.1:8787/codex/v1\"\n",
        "wire_api = \"responses\"\nrequires_openai_auth = true\n",
    );
    fs::write(&config, legacy).unwrap();
    let manager = HandBackManager::new(&plan, &FilesystemOnly);
    let report = manager.hand_back(Confirmation::Confirmed, None).unwrap();
    assert_eq!(report.codex_login, LoginOutcome::NoSelection);
    assert_eq!(fs::read_to_string(&config).unwrap(), "# retain\n");
    manager.reenable(Confirmation::Confirmed).unwrap();
    assert_eq!(fs::read_to_string(config).unwrap(), legacy);
}

#[test]
fn interrupted_hand_back_recovers_local_service_and_keeps_external_login_change() {
    for external_edit in [false, true] {
        let home = Home::new();
        let service = Service::new(&home.0, false);
        let plan = home.install(&service);
        plan.set_autostart(true, &service).unwrap();
        service.start().unwrap();
        let native = home.seed_codex("cli_auth_credentials_store = 'file'\n");
        let config = native.join("config.toml");
        let managed_config = fs::read(&config).unwrap();
        let login = native.join("auth.json");
        home.selection();
        let remote = home.0.join("sharing-host.json");
        fs::write(&remote, b"remote configuration fixture").unwrap();

        crash_worker(&home.0, "hand-back");
        assert!(!service.is_running().unwrap());
        assert_eq!(fs::read(&login).unwrap(), LOGIN);
        assert!(!plan.autostart_link().exists());
        if external_edit {
            fs::write(&login, b"user edit while interrupted").unwrap();
        }

        let recovery = plan.recover(&service).unwrap();
        assert!(recovery.rolled_back);
        assert_eq!(fs::read(config).unwrap(), managed_config);
        assert_eq!(plan.autostart_status().unwrap(), AutostartStatus::Enabled);
        assert_eq!(fs::read(&remote).unwrap(), b"remote configuration fixture");
        if external_edit {
            assert_eq!(recovery.preserved.as_slice(), std::slice::from_ref(&login));
            assert_eq!(fs::read(&login).unwrap(), b"user edit while interrupted");
        } else {
            assert!(recovery.preserved.is_empty());
            assert!(!login.exists());
        }
        assert!(service.is_running().unwrap());
        assert!(!plan.recover(&service).unwrap().rolled_back);
    }
}

fn crash_worker(home: &Path, operation: &str) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "interruption_worker", "--nocapture"])
        .env("SWITCHER_TEST_INTERRUPTION_HOME", home)
        .env("SWITCHER_TEST_INTERRUPTION_OPERATION", operation)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(CRASH));
}

#[test]
fn interruption_worker() {
    let Some(home) = std::env::var_os("SWITCHER_TEST_INTERRUPTION_HOME").map(PathBuf::from) else {
        return;
    };
    let plan = plan(&home);
    match std::env::var("SWITCHER_TEST_INTERRUPTION_OPERATION")
        .unwrap()
        .as_str()
    {
        "update" => {
            let manager = UpdateManager::new(&plan, &FilesystemOnly, &signature_fixture);
            let manifest = release("3.0.0", NEXT);
            let signature = signature_for(&manifest);
            manager
                .install(&manifest, &signature, NEXT, None, |progress| {
                    if progress == UpdateProgress::BinarySwapped {
                        std::process::exit(CRASH);
                    }
                })
                .unwrap();
        }
        "hand-back" => {
            let service = Service::new(&home, true);
            let selected =
                CodexSelection::new(AccountId::new("fixture").unwrap(), home.join("profiles"))
                    .unwrap();
            HandBackManager::new(&plan, &service)
                .hand_back(Confirmation::Confirmed, Some(&selected))
                .unwrap();
        }
        _ => panic!("unknown interruption fixture"),
    }
    panic!("worker finished without interruption");
}
