//! Empirical counterexample replays from Switcher's formal verification models.
//!
//! Each test drives the real `switcher-control` code along a TLC counterexample
//! path and asserts the invariant that the model says is broken. Tests are
//! marked `#[ignore]` so `cargo test --workspace --locked` remains green while
//! `cargo test -p switcher-control --test formal_counterexamples --locked -- --ignored`
//! deterministically reproduces every finding.

use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;
use switcher_control::{request, serve, InstallPlan, LocalToken, Service};
use switcher_core::{
    AccountId, AccountRecord, Observation, Percent, Provider, StateStore, Timestamp, UsageWindow,
    WindowKind,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-fv-ctrl-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        Self(root)
    }

    fn db(&self) -> PathBuf {
        self.0.join("state.db")
    }

    fn private_profile(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir.canonicalize().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_isolated(test_name: &str, envs: &[(&str, &str)]) -> bool {
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_some() {
        return false;
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    for override_var in [
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "GROK_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "GEMINI_CLI_HOME",
        "COPILOT_HOME",
    ] {
        cmd.env_remove(override_var);
    }
    cmd.env("SWITCHER_FV_ISOLATED", "1")
        .args(["--exact", test_name, "--ignored", "--nocapture"]);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "isolated replay failed (proving counterexample):\nstdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[ignore = "confirmed formal-verification finding (AccountSelection / EventuallySwitchesWhenEligible): commit_observation discards Decision::RetryAt when standby is in cooldown"]
fn s1_f6_retry_at_discarded_leaves_exhausted_primary_active() {
    let f = Fixture::new("s1-f6-retry");
    let stub = f.0.join("mock-codex-reserve");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        write_exec(
            &stub,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"mock"}}}'
      ;;
    *'"method":"account/read"'*)
      echo '{"jsonrpc":"2.0","id":2,"result":{"account":{"id":"nat-a1","email":"a1@example.invalid","planType":"plus"}}}'
      ;;
    *'"method":"account/rateLimits/read"'*)
      echo '{"jsonrpc":"2.0","id":3,"result":{"rateLimits":{"primary":{"usedPercent":95,"resetsAt":9999999999},"secondary":{"usedPercent":95,"resetsAt":9999999999}}}}'
      ;;
  esac
done
"#,
        );
        run_isolated(
            "s1_f6_retry_at_discarded_leaves_exhausted_primary_active",
            &[("SWITCHER_CODEX_BIN", stub.to_str().unwrap())],
        );
        return;
    }

    let p1 = f.private_profile("codex-a1");
    let p2 = f.private_profile("codex-a2");
    let mut store = StateStore::open(f.db()).unwrap();
    let a1 = AccountId::new("a1").unwrap();
    let a2 = AccountId::new("a2").unwrap();

    let mut r1 = AccountRecord::new(a1.clone());
    r1.email = "a1@example.invalid".into();
    r1.has_binding = true;
    r1.native_account_id = Some("nat-a1".into());
    r1.reserve = Some(switcher_core::ReserveLimit::new(20).unwrap());

    let mut r2 = AccountRecord::new(a2.clone());
    r2.email = "a2@example.invalid".into();
    r2.has_binding = true;
    r2.native_account_id = Some("nat-a2".into());
    // Put a2 in a 1-second cooldown so decide_on_observation returns Decision::RetryAt.
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    r2.auto_switch_cooldown_until = Some(Timestamp(now_s + 1));
    r2.health.last_success = Some(Timestamp(now_s));
    r2.usage = Observation::Current {
        value: vec![UsageWindow {
            kind: WindowKind::Weekly,
            used_percent: Percent::new(10).unwrap(),
            resets_at: Some(Timestamp(now_s + 86_400)),
        }],
        observed_at: Timestamp(now_s),
    };

    store
        .upsert_account(
            Provider::Codex,
            &r1,
            Some(&format!("profile:{}", p1.display())),
        )
        .unwrap();
    store
        .upsert_account(
            Provider::Codex,
            &r2,
            Some(&format!("profile:{}", p2.display())),
        )
        .unwrap();
    let rev = store.load_provider_state(Provider::Codex).unwrap().revision;
    store
        .commit_selection(Provider::Codex, rev, &a1, false, None)
        .unwrap();

    let mut service = Service::new(store);
    // Step 1: refresh a1 at 95% (past 20% reserve -> remaining 5% < 20%) while a2 is in 1s cooldown.
    let view = service
        .handle("POST", "/api/accounts/a1/refresh", &json!({}))
        .unwrap();
    assert_eq!(view["usage_refreshed"], true);

    // Step 2: wait past a2's 1s cooldown. Policy now says Switch(a2), yet commit_observation discarded RetryAt.
    thread::sleep(Duration::from_millis(1200));
    let active = switcher_core::SnapshotReader::open(f.db())
        .unwrap()
        .read_selection(Provider::Codex)
        .unwrap()
        .active;
    assert_eq!(
        active,
        Some(a2),
        "exhausted primary a1 stayed active after standby cooldown expired because RetryAt was discarded"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (ResetJournal / PendingReservationEventuallyResolves): preflight/RPC failure leaves Pending receipt blocking future resets forever"]
fn s2_pending_reset_after_rpc_error_permanently_blocks_account() {
    let f = Fixture::new("s2-pending");
    let stub = f.0.join("mock-codex-fail");
    let mode = f.0.join("mode");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        fs::write(&mode, "fail").unwrap();
        // First attempt fails account/read before consume; second attempt succeeds cleanly.
        write_exec(
            &stub,
            &format!(
                "#!/usr/bin/python3 -I\nimport json, pathlib, sys\nmode = pathlib.Path({:?}).read_text().strip()\nfor line in sys.stdin:\n    msg = json.loads(line)\n    if msg.get('method') == 'initialized': continue\n    m = msg.get('method')\n    if m == 'initialize': out = {{'jsonrpc': '2.0', 'id': msg['id'], 'result': {{'serverInfo': {{'name': 'mock'}}}}}}\n    elif m == 'account/read' and mode == 'fail': out = {{'jsonrpc': '2.0', 'id': msg['id'], 'error': {{'code': -32000, 'message': 'transient preflight disconnect'}}}}\n    elif m == 'account/read': out = {{'jsonrpc': '2.0', 'id': msg['id'], 'result': {{'account': {{'accountId': 'nat-1'}}}}}}\n    elif m == 'account/rateLimits/read': out = {{'jsonrpc': '2.0', 'id': msg['id'], 'result': {{'accountId': 'nat-1', 'rateLimitResetCredits': {{'availableCount': 1, 'credits': [{{'id': 'cred-1', 'resetType': 'codexRateLimits', 'status': 'available'}}]}}}}}}\n    elif m == 'account/rateLimitResetCredit/consume': out = {{'jsonrpc': '2.0', 'id': msg['id'], 'result': {{'outcome': 'reset'}}}}\n    else: out = {{'jsonrpc': '2.0', 'id': msg['id'], 'result': {{'ok': True}}}}\n    print(json.dumps(out), flush=True)\n",
                mode
            ),
        );
        run_isolated(
            "s2_pending_reset_after_rpc_error_permanently_blocks_account",
            &[
                ("SWITCHER_CODEX_BIN", stub.to_str().unwrap()),
                ("SWITCHER_FV_MODE", mode.to_str().unwrap()),
            ],
        );
        return;
    }

    let profile = f.private_profile("codex-p1");
    let mut store = StateStore::open(f.db()).unwrap();
    let id = AccountId::new("acc-codex-1").unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = "a@example.invalid".into();
    rec.has_binding = true;
    rec.native_account_id = Some("nat-1".into());
    rec.reset_state.banked_reset_available = true;
    let binding = format!("profile:{}", profile.display());
    store
        .upsert_account(Provider::Codex, &rec, Some(&binding))
        .unwrap();
    store
        .set_setting(&format!("credit.{}", id.as_str()), "cred-1")
        .unwrap();
    let loaded = store
        .load_provider_state(Provider::Codex)
        .unwrap()
        .account(&id)
        .unwrap()
        .clone();
    let mut service = Service::new(store);
    let route = format!("/api/accounts/{}/use-reset", id.as_str());

    // Step 1: first reset reserves Pending, then fails preflight account/read (consume never sent!).
    let first = service.handle(
        "POST",
        &route,
        &json!({
            "confirmed": true,
            "credit_id": "cred-1",
            "account_revision": loaded.account_revision.0,
            "quota_revision": loaded.quota_revision.0,
            "idempotency_key": "attempt-1"
        }),
    );
    let first_err = first.unwrap_err();
    assert_eq!(first_err.status, 409, "expected pending block");

    // Step 2: stub becomes healthy; retrying with a fresh idempotency key must succeed.
    fs::write(std::env::var_os("SWITCHER_FV_MODE").unwrap(), "ok").unwrap();
    let second = service.handle(
        "POST",
        &route,
        &json!({
            "confirmed": true,
            "credit_id": "cred-1",
            "account_revision": loaded.account_revision.0,
            "quota_revision": loaded.quota_revision.0,
            "idempotency_key": "attempt-2"
        }),
    );
    let ok = second.expect(
        "account is permanently wedged by unresolved Pending reset journal entry after preflight error",
    );
    assert_eq!(ok["receipt"], "Redeemed");
}

#[test]
#[ignore = "confirmed formal-verification finding (EnrollmentProfile / SingleProfileWriter): two concurrent managed reauth sessions spawn against the same profile directory"]
fn s3_concurrent_managed_reauth_spawns_two_writers_on_same_profile() {
    let f = Fixture::new("s3-concurrent");
    let stub = f.0.join("mock-claude-slow");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        write_exec(&stub, "#!/bin/sh\nsleep 2\nexit 0\n");
        run_isolated(
            "s3_concurrent_managed_reauth_spawns_two_writers_on_same_profile",
            &[("SWITCHER_CLAUDE_BIN", stub.to_str().unwrap())],
        );
        return;
    }

    let profile = f.private_profile("claude-shared");
    let mut store = StateStore::open(f.db()).unwrap();
    let id = AccountId::new("acc-claude-1").unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = "c@example.invalid".into();
    rec.has_binding = true;
    store
        .upsert_account(
            Provider::Claude,
            &rec,
            Some(&format!("profile:{}", profile.display())),
        )
        .unwrap();
    let mut service = Service::new(store);

    // Step 1: start managed reauthentication session 1 on acc-claude-1.
    let s1 = service
        .handle(
            "POST",
            "/api/login",
            &json!({
                "provider": "claude",
                "account_id": id.as_str(),
                "harness": true,
                "idempotency_key": "reauth-1"
            }),
        )
        .unwrap();
    assert_eq!(s1["status"], "pending");

    // Step 2: start a second concurrent managed reauthentication session on the SAME profile.
    // Invariant SingleProfileWriter: second concurrent writer on the same profile must be rejected.
    let s2 = service.handle(
        "POST",
        "/api/login",
        &json!({
            "provider": "claude",
            "account_id": id.as_str(),
            "harness": true,
            "idempotency_key": "reauth-2"
        }),
    );
    // Clean up any spawned processes before asserting.
    let _ = service.handle(
        "DELETE",
        &format!("/api/login/{}", s1["state"].as_str().unwrap()),
        &Value::Null,
    );
    if let Ok(ref v) = s2 {
        let _ = service.handle(
            "DELETE",
            &format!("/api/login/{}", v["state"].as_str().unwrap()),
            &Value::Null,
        );
    }
    assert!(
        s2.is_err(),
        "two concurrent managed reauth harnesses were spawned against the same profile"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (EnrollmentProfile / FailedSimulatedConversionRetryable): failed managed conversion of simulated account blocks retry with AlreadyExists"]
fn s3_failed_simulated_conversion_blocks_retry() {
    let f = Fixture::new("s3-sim-retry");
    let stub = f.0.join("mock-claude-fail");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        write_exec(&stub, "#!/bin/sh\nexit 1\n");
        run_isolated(
            "s3_failed_simulated_conversion_blocks_retry",
            &[("SWITCHER_CLAUDE_BIN", stub.to_str().unwrap())],
        );
        return;
    }

    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);

    // Step 1: enroll a simulated account.
    let sim = service
        .handle(
            "POST",
            "/api/login",
            &json!({"provider": "claude", "email": "sim@example.invalid"}),
        )
        .unwrap();
    let finished = service
        .handle(
            "POST",
            &format!("/api/login/{}/finish", sim["state"].as_str().unwrap()),
            &json!({}),
        )
        .unwrap();
    let acc_id = finished["account_id"].as_str().unwrap().to_owned();

    // Step 2: start managed conversion; spawn_login creates the profile directory, then harness exits 1.
    let first = service
        .handle(
            "POST",
            "/api/login",
            &json!({"provider": "claude", "account_id": acc_id, "harness": true, "idempotency_key": "conv-1"}),
        )
        .unwrap();
    for _ in 0..40 {
        let p = service
            .handle(
                "GET",
                &format!("/api/login/{}", first["state"].as_str().unwrap()),
                &Value::Null,
            )
            .unwrap();
        if p["status"] != "pending" {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    // Step 3: retry managed conversion; leftover profile directory triggers AlreadyExists.
    let retry = service.handle(
        "POST",
        "/api/login",
        &json!({"provider": "claude", "account_id": acc_id, "harness": true, "idempotency_key": "conv-2"}),
    );
    assert!(
        retry.is_ok(),
        "retry of failed simulated-to-managed conversion failed permanently"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (LifecycleHandback / HandBackFsSqliteAgreement): handback followed by CLI uninstall+reinstall leaves SQLite handed_back=true"]
fn s4_handback_uninstall_reinstall_leaves_sqlite_split_brain() {
    let f = Fixture::new("s4-split-brain");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        let home = f.0.join("home");
        run_isolated(
            "s4_handback_uninstall_reinstall_leaves_sqlite_split_brain",
            &[
                ("HOME", home.to_str().unwrap()),
                ("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap()),
                (
                    "XDG_STATE_HOME",
                    home.join(".local/state").to_str().unwrap(),
                ),
                ("CODEX_HOME", home.join(".codex").to_str().unwrap()),
            ],
        );
        return;
    }

    let codex_home = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
    fs::create_dir_all(&codex_home).unwrap();
    let artifact = f.0.join("switcher-bin");
    write_exec(&artifact, "#!/bin/sh\nexit 0\n");
    let plan = InstallPlan::from_env().unwrap();
    plan.install(&artifact, false).unwrap();

    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);

    // Step 1: hand back through Service API (writes hand-back.json AND SQLite handed_back=true).
    service
        .handle(
            "POST",
            "/api/handback",
            &json!({"enabled": true, "confirmed": true}),
        )
        .unwrap();

    // Step 2: user runs CLI uninstall then CLI install (removes hand-back.json, never clears SQLite).
    plan.uninstall(false).unwrap();
    plan.install(&artifact, false).unwrap();

    // Step 3: filesystem reports handed_back == false, yet SQLite still blocks mutations with 409!
    let status = service
        .handle("GET", "/api/handback", &Value::Null)
        .unwrap();
    assert_eq!(status["handed_back"], false);
    let mutation = service.handle("POST", "/api/providers/codex/hide", &json!({}));
    assert!(
        mutation.is_ok(),
        "split-brain: GET /api/handback reported false while mutating API rejected with 409"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (LifecycleHandback / CrashRecoveryConverges): crash between autostart symlink and manifest save wedges autostart in Modified"]
fn s4_autostart_crash_between_symlink_and_manifest_wedges_modified() {
    let f = Fixture::new("s4-autostart");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        let home = f.0.join("home");
        run_isolated(
            "s4_autostart_crash_between_symlink_and_manifest_wedges_modified",
            &[
                ("HOME", home.to_str().unwrap()),
                ("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap()),
                (
                    "XDG_STATE_HOME",
                    home.join(".local/state").to_str().unwrap(),
                ),
            ],
        );
        return;
    }

    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let artifact = f.0.join("switcher-bin");
    write_exec(&artifact, "#!/bin/sh\nexit 0\n");
    let plan = InstallPlan::from_env().unwrap();
    plan.install(&artifact, false).unwrap();

    // Simulate crash right after set_autostart(true) creates the wants symlink before save_manifest.
    let wants = home.join(".config/systemd/user/default.target.wants");
    fs::create_dir_all(&wants).unwrap();
    symlink("../switcher.service", wants.join("switcher.service")).unwrap();

    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);
    let before = service
        .handle("GET", "/api/autostart", &Value::Null)
        .unwrap();
    assert_eq!(before["status"], "Modified");

    // Invariant CrashRecoveryConverges: retrying enable must converge to Enabled (or disable to Disabled).
    let retry_enable = service.handle("POST", "/api/autostart", &json!({"enabled": true}));
    let after_enable = service
        .handle("GET", "/api/autostart", &Value::Null)
        .unwrap();
    assert!(
        retry_enable.is_ok() && after_enable["status"] == "Enabled",
        "autostart remained permanently wedged in Modified after crash: {after_enable}"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (ControlRemoteAuth / TailnetDisableBlocksTailnetDevice): tailnet-paired device bypasses disabled tailnet via /phone/api/peer/local/"]
fn s5_tailnet_disable_bypassed_via_local_peer_path() {
    let f = Fixture::new("s5-tailnet");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let db = f.db();
    let token = LocalToken::load_or_create(&db).unwrap();
    let service = Service::new(StateStore::open(&db).unwrap());
    let server_thread = thread::spawn(move || serve(listener, service, token).unwrap());

    // Step 1: enable host sharing and tailnet, then pair a device over tailnet.
    request(
        addr,
        &db,
        "POST",
        "/api/remote/host",
        &json!({"enabled": true}),
    )
    .unwrap();
    request(
        addr,
        &db,
        "POST",
        "/api/remote/host/tailnet",
        &json!({"enabled": true}),
    )
    .unwrap();
    let code = request(addr, &db, "POST", "/api/remote/host/pairing", &json!({})).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let peer_token = request(
        addr,
        &db,
        "POST",
        "/api/remote/host/pair",
        &json!({"code": code, "name": "tailnet-box", "tailnet": true}),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Step 2: admin disables tailnet.
    request(
        addr,
        &db,
        "POST",
        "/api/remote/host/tailnet",
        &json!({"enabled": false}),
    )
    .unwrap();

    // Step 3: tailnet-paired device calls the local peer prefix over HTTP.
    let mut sock = TcpStream::connect(addr).unwrap();
    write!(
        sock,
        "GET /phone/api/peer/local/api/remote HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {peer_token}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).unwrap();

    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    server_thread.join().unwrap();

    let status: u16 = resp.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert_eq!(
        status, 403,
        "tailnet-paired device bypassed disabled tailnet via /phone/api/peer/local/ (status={status})"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (ControlRemoteAuth / UseHostEventuallyReachesHost): use-host on stops at Fallback(1) with no background probe"]
fn s5_use_host_on_stalls_in_fallback_one() {
    let f = Fixture::new("s5-fallback");
    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);

    service
        .handle("POST", "/api/remote/host", &json!({"enabled": true}))
        .unwrap();
    let code = service
        .handle("POST", "/api/remote/host/pairing", &json!({}))
        .unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    service
        .handle(
            "POST",
            "/api/remote/connect",
            &json!({"address": "local", "code": code, "name": "self"}),
        )
        .unwrap();

    // Switch to Local mode, then turn host mode back on.
    service
        .handle("POST", "/api/remote/use-host", &json!({"enabled": false}))
        .unwrap();
    let resumed = service
        .handle("POST", "/api/remote/use-host", &json!({"enabled": true}))
        .unwrap();
    assert_eq!(resumed["mode"], "Fallback { successes: 1 }");

    // Subsequent fleet call fails with 409 because nothing promotes Fallback(1) to Host.
    let fleet = service.handle("GET", "/api/remote/fleet", &Value::Null);
    assert!(
        fleet.is_ok(),
        "use-host on stalled in Fallback(1) and blocked fleet access"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (ControlRemoteAuth / NoOrphanedPeerOnTimeout): self-pair deadlocks Service mutex for 2s and leaves an orphaned active peer"]
fn s5_self_pair_deadlocks_and_persists_orphaned_peer() {
    let f = Fixture::new("s5-self-pair");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let db = f.db();
    let token = LocalToken::load_or_create(&db).unwrap();
    let service = Service::new(StateStore::open(&db).unwrap());
    let server_thread = thread::spawn(move || serve(listener, service, token).unwrap());

    request(
        addr,
        &db,
        "POST",
        "/api/remote/host",
        &json!({"enabled": true}),
    )
    .unwrap();
    let code = request(addr, &db, "POST", "/api/remote/host/pairing", &json!({})).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();

    // Step 1: connect to own loopback address with port -> PeerClient::pair deadlocks on Service mutex for 2s.
    let connect = request(
        addr,
        &db,
        "POST",
        "/api/remote/connect",
        &json!({"address": addr.to_string(), "code": code, "name": "self-loop"}),
    );
    assert!(connect.is_err());

    // Step 2: once mutex releases on timeout, queued self-pair completes and orphans an active device!
    thread::sleep(Duration::from_millis(100));
    let remote = request(addr, &db, "GET", "/api/remote", &Value::Null).unwrap();
    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    server_thread.join().unwrap();

    let devices = remote["devices"].as_array().unwrap();
    assert!(
        devices.is_empty(),
        "timed-out self-pair persisted an orphaned active peer device"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (UsageAccounting / ExactOnceAcrossDeviceRename): renaming tokens.device double-counts all local JSONL usage"]
fn s6_device_rename_double_counts_local_usage() {
    let f = Fixture::new("s6-rename");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        let home = f.0.join("home");
        run_isolated(
            "s6_device_rename_double_counts_local_usage",
            &[("HOME", home.to_str().unwrap())],
        );
        return;
    }

    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let proj = home.join(".claude/projects/demo");
    fs::create_dir_all(&proj).unwrap();
    fs::write(
        proj.join("session.jsonl"),
        concat!(
            r#"{"type":"assistant","timestamp":"2027-01-01T12:00:00Z","requestId":"req-1","costUSD":0.10,"message":{"id":"msg-1","model":"claude-sonnet-4","usage":{"input_tokens":100,"output_tokens":50}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);

    // Step 1: initial refresh under default device "local".
    service
        .handle("POST", "/api/tokens/refresh", &json!({}))
        .unwrap();
    let before = service
        .handle("GET", "/api/tokens?range=all", &Value::Null)
        .unwrap();
    let tokens_before = before["totals"]["tokens"].as_u64().unwrap();
    assert_eq!(tokens_before, 150);

    // Step 2: rename device and refresh again.
    service
        .handle("PUT", "/api/tokens/device", &json!({"name": "laptop"}))
        .unwrap();
    service
        .handle("POST", "/api/tokens/refresh", &json!({}))
        .unwrap();
    let after = service
        .handle("GET", "/api/tokens?range=all", &Value::Null)
        .unwrap();
    let tokens_after = after["totals"]["tokens"].as_u64().unwrap();
    let records_after = after["totals"]["records"].as_u64().unwrap();

    // Invariant ExactOnceAcrossDeviceRename: renaming the local device must not double-count usage.
    assert_eq!(
        tokens_after, tokens_before,
        "device rename double-counted usage: before={tokens_before}, after={tokens_after}"
    );
    assert_eq!(records_after, 1);
}

#[test]
#[ignore = "confirmed formal-verification finding (UsageAccounting / FinalStreamingUsagePreserved): Claude streaming duplicate (message.id, requestId) keeps partial first entry via DO NOTHING"]
fn s6_claude_streaming_duplicate_drops_final_usage_and_cost() {
    let f = Fixture::new("s6-stream");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        let home = f.0.join("home");
        run_isolated(
            "s6_claude_streaming_duplicate_drops_final_usage_and_cost",
            &[("HOME", home.to_str().unwrap())],
        );
        return;
    }

    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let proj = home.join(".claude/projects/demo");
    fs::create_dir_all(&proj).unwrap();
    let log = proj.join("stream.jsonl");
    // Step 1: harness emits partial streaming assistant chunk.
    fs::write(
        &log,
        concat!(
            r#"{"type":"assistant","timestamp":"2027-01-01T12:00:00Z","requestId":"req-s1","message":{"id":"msg-s1","model":"claude-sonnet-4","usage":{"input_tokens":100,"output_tokens":5}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);
    service
        .handle("POST", "/api/tokens/refresh", &json!({}))
        .unwrap();

    // Step 2: harness appends final assistant chunk with same (msg-s1, req-s1) and full usage/cost.
    let mut content = fs::read_to_string(&log).unwrap();
    content.push_str(concat!(
        r#"{"type":"assistant","timestamp":"2027-01-01T12:00:02Z","requestId":"req-s1","costUSD":0.25,"message":{"id":"msg-s1","model":"claude-sonnet-4","usage":{"input_tokens":100,"output_tokens":500}}}"#,
        "\n"
    ));
    fs::write(&log, content).unwrap();
    service
        .handle("POST", "/api/tokens/refresh", &json!({}))
        .unwrap();

    let totals = service
        .handle("GET", "/api/tokens?range=all", &Value::Null)
        .unwrap();
    let total_tokens = totals["totals"]["tokens"].as_u64().unwrap();
    let total_cost = totals["totals"]["cost"].as_f64();
    assert_eq!(
        total_tokens, 600,
        "final Claude streaming usage was dropped by ON CONFLICT DO NOTHING"
    );
    assert!(
        total_cost.is_some_and(|c| (c - 0.25).abs() < 1e-9),
        "final Claude streaming cost was dropped"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (UsageAccounting / PoolForecastRequiresAllActiveObserved): GET /api/insights/limits omits unobserved active bound accounts"]
fn s6_limits_forecast_omits_unobserved_active_account() {
    let f = Fixture::new("s6-pool");
    let mut store = StateStore::open(f.db()).unwrap();

    let mut a1 = AccountRecord::new(AccountId::new("pool-1").unwrap());
    a1.email = "p1@example.invalid".into();
    a1.has_binding = true;
    a1.usage = Observation::Current {
        value: vec![UsageWindow {
            kind: WindowKind::Weekly,
            used_percent: Percent::new(20).unwrap(),
            resets_at: Some(Timestamp(9_999_999_999)),
        }],
        observed_at: Timestamp(1_700_000_000),
    };
    let mut a2 = AccountRecord::new(AccountId::new("pool-2").unwrap());
    a2.email = "p2@example.invalid".into();
    a2.has_binding = true;
    // a2 is active and bound, but usage is Observation::Unknown.

    store
        .upsert_account(Provider::Codex, &a1, Some("binding-1"))
        .unwrap();
    store
        .upsert_account(Provider::Codex, &a2, Some("binding-2"))
        .unwrap();

    let mut service = Service::new(store);
    let limits = service
        .handle("GET", "/api/insights/limits", &Value::Null)
        .unwrap();
    let row = limits["forecast"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["provider"] == "codex" && r["label"] == "codex Weekly")
        .expect("missing codex weekly forecast row");

    // Invariant PoolForecastRequiresAllActiveObserved: pool remaining must be explicitly present and null when an active bound account has Unknown usage.
    assert!(
        row.get("remaining").is_some_and(Value::is_null),
        "pool forecast reported partial remaining as complete while active bound pool-2 has Unknown usage"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (ResetJournal / AtMostOnceConsumePerNativeCredit): importing an existing harness profile directory creates an alias account with an independent reset lock"]
fn s2_aliased_profile_import_creates_duplicate_account() {
    let f = Fixture::new("s2-alias");
    let managed_dir = f.0.join("profiles/codex/acc-managed");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&managed_dir)
        .unwrap();
    fs::set_permissions(&managed_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let canonical = managed_dir.canonicalize().unwrap();

    let mut store = StateStore::open(f.db()).unwrap();
    let id = AccountId::new("acc-managed").unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = "same@example.invalid".into();
    rec.has_binding = true;
    rec.native_account_id = Some("nat-shared".into());
    store
        .upsert_account(Provider::Codex, &rec, Some("harness:codex:acc-managed"))
        .unwrap();

    let mut service = Service::new(store);
    // Import the exact same physical directory using a `profile:` binding.
    let imported = service
        .handle(
            "POST",
            "/api/login/import",
            &json!({
                "provider": "codex",
                "profile": canonical.to_str().unwrap(),
                "email": "same@example.invalid",
                "native_id": "nat-shared"
            }),
        )
        .unwrap();
    let imported_id = imported["id"].as_str().unwrap();

    // Invariant AtMostOnceConsumePerNativeCredit precondition: same profile directory must not create a second distinct account.
    assert_eq!(
        imported_id,
        id.as_str(),
        "importing the same managed profile directory created a duplicate alias account"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (LifecycleHandback / AuthJsonNeverPartialPreserved): 0-byte auth.json left by mid-write crash is preserved on retry instead of transferring credentials"]
fn s4_truncated_auth_json_preserved_on_handback_retry() {
    let f = Fixture::new("s4-partial-auth");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        let home = f.0.join("home");
        run_isolated(
            "s4_truncated_auth_json_preserved_on_handback_retry",
            &[
                ("HOME", home.to_str().unwrap()),
                ("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap()),
                (
                    "XDG_STATE_HOME",
                    home.join(".local/state").to_str().unwrap(),
                ),
                ("CODEX_HOME", home.join(".codex").to_str().unwrap()),
            ],
        );
        return;
    }

    let codex_home = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
    fs::create_dir_all(&codex_home).unwrap();
    let artifact = f.0.join("switcher-bin");
    write_exec(&artifact, "#!/bin/sh\nexit 0\n");
    let plan = InstallPlan::from_env().unwrap();
    plan.install(&artifact, false).unwrap();

    // Prepare a selected Codex profile with real auth.json bytes.
    let profile = f.private_profile("codex-real-login");
    fs::write(profile.join("auth.json"), br#"{"token":"synthetic-valid"}"#).unwrap();
    let mut store = StateStore::open(f.db()).unwrap();
    let id = AccountId::new("acc-hb").unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = "hb@example.invalid".into();
    rec.has_binding = true;
    store
        .upsert_account(
            Provider::Codex,
            &rec,
            Some(&format!("profile:{}", profile.display())),
        )
        .unwrap();
    let rev = store.load_provider_state(Provider::Codex).unwrap().revision;
    store
        .commit_selection(Provider::Codex, rev, &id, true, None)
        .unwrap();

    // Simulate crash right after OpenOptions::create_new(true) created an empty auth.json before write_all.
    fs::write(codex_home.join("auth.json"), b"").unwrap();
    fs::set_permissions(
        codex_home.join("auth.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    let mut service = Service::new(store);
    let reply = service
        .handle(
            "POST",
            "/api/handback",
            &json!({"enabled": true, "confirmed": true}),
        )
        .unwrap();

    // Invariant AuthJsonNeverPartialPreserved: retry must transfer the valid login bytes rather than preserving a 0-byte crashed auth.json.
    assert_eq!(
        reply["login"], "Transferred",
        "hand-back retry classified 0-byte crashed auth.json as Preserved and left empty file"
    );
    assert_eq!(
        fs::read(codex_home.join("auth.json")).unwrap(),
        br#"{"token":"synthetic-valid"}"#
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (ControlRemoteAuth / RevokedSessionNeverCommits): deferred job commits and returns 200 after browser session is revoked"]
fn s5_revoked_session_deferred_job_still_commits() {
    let f = Fixture::new("s5-deferred-revoke");
    let stub = f.0.join("mock-codex-slow-refresh");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        write_exec(
            &stub,
            r#"#!/bin/sh
sleep 1
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"mock"}}}'
      ;;
    *'"method":"account/read"'*)
      echo '{"jsonrpc":"2.0","id":2,"result":{"account":{"id":"nat-def","email":"def@example.invalid","planType":"plus"}}}'
      ;;
    *'"method":"account/rateLimits/read"'*)
      echo '{"jsonrpc":"2.0","id":3,"result":{"rateLimits":{"primary":{"usedPercent":15,"resetsAt":9999999999}}}}'
      ;;
  esac
done
"#,
        );
        run_isolated(
            "s5_revoked_session_deferred_job_still_commits",
            &[("SWITCHER_CODEX_BIN", stub.to_str().unwrap())],
        );
        return;
    }

    let profile = f.private_profile("codex-def");
    let db = f.db();
    {
        let mut store = StateStore::open(&db).unwrap();
        let id = AccountId::new("acc-def").unwrap();
        let mut rec = AccountRecord::new(id.clone());
        rec.email = "def@example.invalid".into();
        rec.has_binding = true;
        rec.native_account_id = Some("nat-def".into());
        store
            .upsert_account(
                Provider::Codex,
                &rec,
                Some(&format!("profile:{}", profile.display())),
            )
            .unwrap();
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let token = LocalToken::load_or_create(&db).unwrap();
    let service = Service::new(StateStore::open(&db).unwrap());
    let server_thread = thread::spawn(move || serve(listener, service, token).unwrap());

    // Step 1: unlock a browser session via POST /api/auth/login using Authorization: Bearer <local_token>.
    let raw_token = fs::read_to_string(db.with_added_extension("token")).unwrap();
    let mut sock = TcpStream::connect(addr).unwrap();
    write!(
        sock,
        "POST /api/auth/login HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nAuthorization: Bearer {raw_token}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )
    .unwrap();
    let mut login_resp = String::new();
    sock.read_to_string(&mut login_resp).unwrap();
    let json_body: Value =
        serde_json::from_str(login_resp.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let session = json_body["session"].as_str().unwrap().to_owned();

    // Step 2: start a slow deferred refresh on that browser session in a background thread.
    let worker = thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(
            s,
            "POST /api/accounts/acc-def/refresh HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nAuthorization: Bearer {session}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    });

    // Step 3: while the deferred job is running outside the mutex, revoke ALL browser sessions.
    thread::sleep(Duration::from_millis(250));
    request(addr, &db, "DELETE", "/api/auth/sessions", &Value::Null).unwrap();

    let deferred_resp = worker.join().unwrap();
    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    server_thread.join().unwrap();

    let status: u16 = deferred_resp
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    // Invariant RevokedSessionNeverCommits: revoked session's deferred job must not commit and return 200.
    assert_ne!(
        status, 200,
        "deferred job for a revoked browser session still committed and returned 200"
    );
}

#[test]
#[ignore = "confirmed formal-verification finding (UsageAccounting / AllWrittenRecordsEventuallyIngested): trailing JSONL line without newline is never ingested across refreshes"]
fn s6_unterminated_eof_jsonl_line_never_ingested() {
    let f = Fixture::new("s6-eof");
    if std::env::var_os("SWITCHER_FV_ISOLATED").is_none() {
        let home = f.0.join("home");
        run_isolated(
            "s6_unterminated_eof_jsonl_line_never_ingested",
            &[("HOME", home.to_str().unwrap())],
        );
        return;
    }

    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let proj = home.join(".claude/projects/demo");
    fs::create_dir_all(&proj).unwrap();
    // Write a complete valid JSON record WITHOUT a trailing newline.
    fs::write(
        proj.join("unterminated.jsonl"),
        r#"{"type":"assistant","timestamp":"2027-01-01T12:00:00Z","requestId":"req-eof","costUSD":0.05,"message":{"id":"msg-eof","model":"claude-sonnet-4","usage":{"input_tokens":40,"output_tokens":10}}}"#,
    )
    .unwrap();

    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);
    // Refresh twice; read_line returns complete=false on EOF without '\n' every time.
    service
        .handle("POST", "/api/tokens/refresh", &json!({}))
        .unwrap();
    service
        .handle("POST", "/api/tokens/refresh", &json!({}))
        .unwrap();
    let totals = service
        .handle("GET", "/api/tokens?range=all", &Value::Null)
        .unwrap();
    let records = totals["totals"]["records"].as_u64().unwrap();
    assert_eq!(
        records, 1,
        "valid JSONL record without trailing newline was skipped across repeated refreshes (records={records})"
    );
    assert_eq!(totals["totals"]["tokens"].as_u64().unwrap(), 50);
    assert!(totals["totals"]["cost"]
        .as_f64()
        .is_some_and(|c| (c - 0.05).abs() < 1e-9));
}
