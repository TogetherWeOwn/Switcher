mod support;

use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use support::Fixture;
use switcher_domain::*;
use switcher_harness_claude::{
    observe::{auth_status, Windows},
    profile::{Mode, NativeStore, Profile, CONFIG_DIR},
};
use switcher_launch::TargetResolver;
use switcher_state::StateStore;

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn isolated_terminal_print_sdk_and_resume_keep_caller_data() {
    if support::isolated_test() {
        return;
    }
    let mock = Fixture::new();
    let shared = mock.0.join(".claude");
    for dir in ["projects", "plugins"] {
        fs::create_dir_all(shared.join(dir)).unwrap();
    }
    fs::write(shared.join("projects/ticket"), "conversation").unwrap();
    fs::write(shared.join("history.jsonl"), "ticket").unwrap();
    fs::write(shared.join("plugins/enabled"), "tool").unwrap();
    fs::write(shared.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
    fs::write(shared.join("id"), "native").unwrap();
    let target = TargetResolver::for_current_process()
        .unwrap()
        .resolve_target("claude".as_ref(), Some(&mock.binary()), None)
        .unwrap();
    assert_eq!(mock.shim().output().unwrap().stdout, b"native|");
    for id in ["A", "B"] {
        let dir = mock.0.join(id);
        let profile = Profile::isolate(&shared, &dir).unwrap();
        fs::write(dir.join("id"), id).unwrap();
        fs::write(dir.join("auth.json"), json!({"loggedIn":true,"email":format!("{id}@example.invalid"),"accountId":id,"subscriptionType":"pro","configDirectory":dir}).to_string()).unwrap();
        let status = auth_status(&target, &profile).unwrap();
        assert_eq!(status.account_id.as_deref(), Some(id));
        assert_eq!(status.email.unwrap(), format!("{id}@example.invalid"));
        assert_eq!(status.plan.as_deref(), Some("pro"));
        assert_eq!(status.config_directory.as_ref(), Some(&dir));
        assert_eq!(read(&dir.join("settings.json"))["theme"], "dark");
        assert_eq!(fs::read(dir.join("plugins/enabled")).unwrap(), b"tool");
        for (mode, flags) in [
            (Mode::Terminal, vec![]),
            (Mode::Print, vec!["-p", "a prompt"]),
            (
                Mode::Sdk,
                vec![
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                ],
            ),
        ] {
            assert_eq!(
                Mode::from_args(&flags.iter().map(Into::into).collect::<Vec<_>>()),
                mode
            );
            assert!(profile.env_patch(mode, Some(shared.as_os_str())).is_err());
            let mut child = mock
                .shim()
                .env("SWITCHER_CLAUDE_PROFILE", &dir)
                .args(&flags)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"{\"turn\":1}\n")
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            assert_eq!(
                out.stdout,
                format!("{id}|{}{{\"turn\":1}}\n", flags.join("|")).as_bytes()
            );
        }
        for (args, expected) in [
            (vec!["--resume", "ticket"], "conversation"),
            (vec!["--list"], "ticket"),
        ] {
            let out = mock
                .shim()
                .env("SWITCHER_CLAUDE_PROFILE", &dir)
                .env(CONFIG_DIR, &dir)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(out.stdout, expected.as_bytes());
        }
        let conflict = mock
            .shim()
            .env("SWITCHER_CLAUDE_PROFILE", &dir)
            .env(CONFIG_DIR, &shared)
            .output()
            .unwrap();
        assert!(!conflict.status.success());
        assert!(String::from_utf8_lossy(&conflict.stderr).contains(CONFIG_DIR));
        let stripped = profile.env_patch(Mode::Terminal, None).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.env("ANTHROPIC_API_KEY", "caller-key")
            .env("ANTHROPIC_AUTH_TOKEN", "caller-token")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "caller-oauth")
            .env("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9")
            .args([
                "-c",
                "printf '%s|%s|%s|%s' \"${ANTHROPIC_API_KEY:-}\" \"${ANTHROPIC_AUTH_TOKEN:-}\" \"${CLAUDE_CODE_OAUTH_TOKEN:-}\" \"${CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR:-}\"",
            ]);
        stripped.apply(&mut cmd);
        let stripped_out = cmd.output().unwrap();
        assert!(stripped_out.status.success());
        assert_eq!(stripped_out.stdout, b"|||");
        fs::write(dir.join("auth.json"), r#"{"loggedIn":false}"#).unwrap();
        fs::write(dir.join("signed-out"), "").unwrap();
        assert_eq!(
            auth_status(&target, &profile).unwrap().logged_in,
            Some(false)
        );
        fs::write(dir.join("auth.json"), "malformed").unwrap();
        assert!(auth_status(&target, &profile).is_err());
    }
}

#[test]
fn status_line_preserves_command_input_output_exit_and_settings() {
    let mock = Fixture::new();
    let dir = mock.0.join("profile ' A");
    let user = json!({"theme":"light","statusLine":{"type":"command","padding":5,"command":"printf 'user:'; cat; exit 17"}});
    fs::write(mock.0.join("settings.json"), user.to_string()).unwrap();
    let profile = Profile::isolate(&mock.0, &dir).unwrap();
    let filter = Path::new(env!("CARGO_BIN_EXE_switcher-claude-statusline"));
    let snapshot = profile.install_status_line(filter).unwrap();
    Profile::isolate(&mock.0, &dir)
        .unwrap()
        .install_status_line(filter)
        .unwrap();
    let settings = read(&dir.join("settings.json"));
    assert_eq!(settings["theme"], "light");
    assert_eq!(settings["statusLine"]["padding"], 5);
    assert_eq!(read(&mock.0.join("settings.json")), user);
    let command = settings["statusLine"]["command"].as_str().unwrap();
    assert_eq!(command.matches("switcher-claude-statusline").count(), 1);
    let payload = br#"{"private":"discard","rate_limits":{"five_hour":{"used_percentage":0,"resets_at":42},"seven_day":{"used_percentage":100},"seven_day_sonnet":{"used_percentage":100}}}
"#;
    let mut child = support::clean(&mut Command::new("/bin/sh"))
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(payload).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(17));
    assert_eq!(output.stdout, [b"user:".as_slice(), payload].concat());
    let saved = fs::read_to_string(snapshot).unwrap();
    assert!(!saved.contains("discard"));
    let windows = Windows::parse(saved.as_bytes()).unwrap();
    let session = windows.five_hour.unwrap();
    assert_eq!(session.used_percent.get(), 0);
    assert_eq!(session.resets_at, Some(Timestamp(42)));
    assert_eq!(windows.seven_day.unwrap().used_percent.get(), 100);
    assert!(windows.fable.is_none());
    assert_eq!(
        Windows::parse(br#"{"rate_limits":{"five_hour":{"used_percentage":101}}}"#).unwrap(),
        Windows::default()
    );
}

fn native_files(dir: &Path, id: &str, generation: u32) {
    fs::write(dir.join(".credentials.json"), json!({
        "claudeAiOauth":{"accessToken":format!("synthetic-{id}-{generation}"),"generation":generation},
        "mcpOAuth":id,"trustedDeviceToken":id,"custom":{"id":id}
    }).to_string()).unwrap();
    fs::write(dir.join(".claude.json"), json!({
        "oauthAccount":{"accountUuid":id,"emailAddress":format!("{id}@example.invalid"),"other":id},
        "projects":{"/sample":id}
    }).to_string()).unwrap();
}

#[test]
fn native_import_relogin_cancel_and_switch_preserve_live_fields() {
    if support::isolated_test() {
        return;
    }
    let mock = Fixture::new();
    let dir = &mock.0;
    let store = NativeStore::open(&Profile::SameStore(dir.clone())).unwrap();
    let credentials = dir.join(".credentials.json");
    let config = dir.join(".claude.json");
    native_files(dir, "A", 1);
    let first = store.import().unwrap();
    let mut record = AccountRecord::new(AccountId::new("local-A").unwrap());
    record.reserve = Some(ReserveLimit::new(20).unwrap());
    record.reset_state.auto_use_fable = true;
    first.bind(&mut record).unwrap();
    native_files(dir, "A", 2);
    let mut latest = None;
    store
        .sync(&first, |live| {
            latest = Some(live);
            Ok(())
        })
        .unwrap();
    let latest = latest.unwrap();
    assert_eq!(read(&credentials)["claudeAiOauth"]["generation"], 2);
    record.health.needs_relogin = true;
    latest.bind(&mut record).unwrap();
    assert!(!record.health.needs_relogin);
    assert!(record.reset_state.auto_use_fable);
    assert_eq!(record.reserve.unwrap().get(), 20);
    assert_eq!(record.id.as_str(), "local-A");
    native_files(dir, "B", 1);
    let b = store.import().unwrap();
    assert!(b.bind(&mut record).is_err());
    let original = (fs::read(&credentials).unwrap(), fs::read(&config).unwrap());
    let cancelled = store.sync(&latest, |outgoing| {
        assert_eq!(outgoing.account_id(), "B");
        assert_eq!(read(&config)["oauthAccount"]["accountUuid"], "A");
        Err(io::Error::other("cancel"))
    });
    assert!(cancelled.is_err());
    assert_eq!(
        (fs::read(&credentials).unwrap(), fs::read(&config).unwrap()),
        original
    );
    let backup = dir.join(".switcher-native-backup.json");
    assert_eq!(
        fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        read(&backup)["credentials"].as_str().unwrap().as_bytes(),
        original.0
    );
    store.sync(&latest, |_| Ok(())).unwrap();
    let creds = read(&credentials);
    assert_eq!(creds["mcpOAuth"], "B");
    assert_eq!(creds["trustedDeviceToken"], "A");
    assert_eq!(creds["custom"]["id"], "A");
    assert_eq!(creds["claudeAiOauth"]["generation"], 2);
    assert_eq!(read(&config)["projects"]["/sample"], "B");
    assert_eq!(read(&config)["oauthAccount"]["other"], "A");
    store.sync(&b, |_| Ok(())).unwrap();
    assert_eq!(store.import().unwrap().account_id(), "B");
}

#[test]
fn busy_invalid_and_linked_stores_fail_without_credential_writes() {
    if support::isolated_test() {
        return;
    }
    let mock = Fixture::new();
    let dir = &mock.0;
    let store = NativeStore::open(&Profile::SameStore(dir.clone())).unwrap();
    native_files(dir, "A", 1);
    let login = store.import().unwrap();
    native_files(dir, "B", 2);
    let lock = dir.join(".claude.json.lock");
    fs::create_dir(&lock).unwrap();
    assert!(store.sync(&login, |_| panic!()).is_err());
    assert!(lock.exists());
    fs::remove_dir(lock).unwrap();
    let path = dir.join(".credentials.json");
    let saved = dir.join("saved");
    fs::rename(&path, &saved).unwrap();
    symlink(&saved, &path).unwrap();
    assert!(store.import().is_err());
    assert_eq!(read(&saved)["claudeAiOauth"]["generation"], 2);
    fs::remove_file(&path).unwrap();
    fs::write(&path, "{}").unwrap();
    assert!(store.sync(&login, |_| panic!()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{}");
}

#[test]
fn observed_exhaustion_and_reserve_use_distinct_switching_rules() {
    let mock = Fixture::new();
    let mut db = StateStore::open(mock.0.join("test.db")).unwrap();
    let provider = Provider::Claude;
    let mut a = AccountRecord::new(AccountId::new("a").unwrap());
    a.has_binding = true;
    let mut b = AccountRecord::new(AccountId::new("b").unwrap());
    b.has_binding = true;
    db.upsert_account(provider, &a, Some("A")).unwrap();
    db.upsert_account(provider, &b, Some("B")).unwrap();
    let rev = db.load_provider_state(provider).unwrap().revision;
    db.commit_selection(provider, rev, &a.id, true, None)
        .unwrap();
    let load = |db: &mut StateStore, id: &AccountId| {
        db.load_provider_state(provider)
            .unwrap()
            .account(id)
            .unwrap()
            .clone()
    };
    let fresh = load(&mut db, &a.id);
    let other = load(&mut db, &b.id);
    let ends = LocalDayEnds::new();
    Windows::parse(br#"{"seven_day":{"used_percentage":10}}"#)
        .unwrap()
        .record(&mut db, &other, Timestamp(1), &ends)
        .unwrap();
    let full = Windows::parse(br#"{"rate_limits":{"fable":{"used_percentage":100}}}"#).unwrap();
    assert_eq!(
        full.record(&mut db, &fresh, Timestamp(2), &ends).unwrap(),
        Some(Decision::Keep)
    );
    db.set_setting("auto_switch_claude", true).unwrap();
    assert!(
        matches!(full.record(&mut db,&fresh,Timestamp(3),&ends).unwrap(),Some(Decision::Switch{next,reason: SwitchReason::Exhaustion,..}) if next==b.id)
    );
    db.set_setting("auto_switch_claude", false).unwrap();
    db.set_reserve_limit(&a.id, Some(ReserveLimit::new(20).unwrap()))
        .unwrap();
    let threshold = Windows::parse(br#"{"seven_day":{"used_percentage":80}}"#).unwrap();
    assert_eq!(
        threshold
            .record(&mut db, &fresh, Timestamp(4), &ends)
            .unwrap(),
        None
    );
    let updated = load(&mut db, &a.id);
    assert!(
        matches!(threshold.record(&mut db,&updated,Timestamp(5),&ends).unwrap(),Some(Decision::Switch{next,reason:SwitchReason::Reserve,..}) if next==b.id)
    );
}

#[test]
fn default_store_and_overrides_are_checked_in_a_private_home() {
    const CHILD: &str = "SWITCHER_CLAUDE_TEST_HOME";
    if let Some(home) = std::env::var_os(CHILD) {
        let home = Path::new(&home);
        assert_eq!(Profile::Native.directory().unwrap(), home.join(".claude"));
        let login = NativeStore::open(&Profile::Native).and_then(|store| store.import());
        if std::env::var_os("EXPECT_BLOCK").is_some() {
            assert!(login.is_err());
        } else {
            assert_eq!(login.unwrap().account_id(), "test-native");
        }
        return;
    }
    let fixture = Fixture::new();
    let dir = fixture.0.join(".claude");
    fs::create_dir(&dir).unwrap();
    native_files(&dir, "test-native", 1);
    fs::rename(dir.join(".claude.json"), fixture.0.join(".claude.json")).unwrap();
    for key in [
        "",
        "CLAUDE_SECURESTORAGE_CONFIG_DIR",
        "ANTHROPIC_AUTH_TOKEN",
        CONFIG_DIR,
    ] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        support::clean(&mut command)
            .env_clear()
            .env("HOME", &fixture.0)
            .env(CHILD, &fixture.0)
            .args([
                "--exact",
                "default_store_and_overrides_are_checked_in_a_private_home",
            ]);
        if !key.is_empty() {
            command.env("EXPECT_BLOCK", "yes").env(key, "synthetic");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

#[test]
fn sync_rejects_another_native_store_before_writing() {
    if support::isolated_test() {
        return;
    }
    let source = Fixture::new();
    let dest = Fixture::new();
    native_files(&source.0, "A", 1);
    native_files(&dest.0, "B", 2);
    let account = NativeStore::open(&Profile::SameStore(source.0.clone()))
        .unwrap()
        .import()
        .unwrap();
    let store = NativeStore::open(&Profile::SameStore(dest.0.clone())).unwrap();
    assert!(store.sync(&account, |_| panic!()).is_err());
    assert_eq!(store.import().unwrap().account_id(), "B");
    assert!(!dest.0.join(".switcher-native-backup.json").exists());
}
