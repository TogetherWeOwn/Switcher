//! Behavioral regression tests pinned to real historical Switcher mistakes.
use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_control::{launch_env, Service};
use switcher_core::{AccountId, AccountRecord, Provider, StateStore};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-reg-{}-{}-{name}",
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

fn select_profile(db: &Path, provider: Provider, profile: &Path) -> AccountId {
    let mut store = StateStore::open(db).unwrap();
    let id = AccountId::new(format!("acc-{}", provider.as_str())).unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = format!("{}@example.invalid", provider.as_str());
    rec.has_binding = true;
    rec.native_account_id = Some(format!("native-{}", provider.as_str()));
    rec.reset_state.banked_reset_available = true;
    let binding = format!("profile:{}", profile.display());
    store
        .upsert_account(provider, &rec, Some(&binding))
        .unwrap();
    let rev = store.load_provider_state(provider).unwrap().revision;
    store
        .commit_selection(provider, rev, &id, true, None)
        .unwrap();
    id
}

#[test]
fn managed_launch_strips_ambient_auth_overrides_across_all_providers() {
    // Replays PR #11 (Gemini ambient auth), PR #12/#21 (Claude auth overrides), and Codex key leaks.
    // Re-exec in a clean environment so ambient CODEX_HOME or CLAUDE_CONFIG_DIR on the host
    // cannot conflict with the synthetic managed profile paths.
    if std::env::var_os("SWITCHER_REG_ISOLATED").is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_REG_ISOLATED", "1")
            .args([
                "--exact",
                "managed_launch_strips_ambient_auth_overrides_across_all_providers",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated env-strip regression failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let expected_overrides: &[(Provider, &[&str])] = &[
        (
            Provider::Claude,
            &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            ],
        ),
        (Provider::Codex, &["OPENAI_API_KEY", "CODEX_API_KEY"]),
        (Provider::Grok, &["GROK_API_KEY", "XAI_API_KEY"]),
        (
            Provider::OpenCode,
            &[
                "OPENCODE_AUTH_CONTENT",
                "OPENCODE_GO_API_KEY",
                "OPENCODE_CONFIG",
                "OPENCODE_CONFIG_DIR",
                "OPENCODE_CONFIG_CONTENT",
                "OPENCODE_TEST_HOME",
            ],
        ),
        (
            Provider::Gemini,
            &[
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_APPLICATION_CREDENTIALS",
            ],
        ),
        (
            Provider::Copilot,
            &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"],
        ),
    ];

    let f = Fixture::new("env-strip");
    for &(provider, keys) in expected_overrides {
        let profile = f.private_profile(provider.as_str());
        select_profile(&f.db(), provider, &profile);
        let patch = launch_env(&f.db(), provider, &[])
            .unwrap()
            .expect("launch env patch");
        let mut cmd = Command::new("/usr/bin/env");
        cmd.env_clear();
        cmd.env("SWITCHER_SENTINEL", "preserve-me");
        for key in keys {
            cmd.env(key, "synthetic-ambient-override");
        }
        patch.apply(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "/usr/bin/env failed: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.lines().any(|l| l == "SWITCHER_SENTINEL=preserve-me"),
            "{} launch lost sentinel env var:\n{stdout}",
            provider.as_str()
        );
        for key in keys {
            assert!(
                !stdout.lines().any(|l| l.starts_with(&format!("{key}="))),
                "{} launch failed to strip ambient {key}:\n{stdout}",
                provider.as_str()
            );
        }
    }
}

#[test]
fn antigravity_requires_explicit_multi_mode_before_switching() {
    // Replays PR #16 (acb4fca -> dd55ca5): absent agy.mode must never apply a multi-account switch.
    let f = Fixture::new("agy-opt-in");
    let profile = f.private_profile("agy-profile");
    select_profile(&f.db(), Provider::Antigravity, &profile);
    assert!(
        launch_env(&f.db(), Provider::Antigravity, &[])
            .unwrap()
            .is_none(),
        "unprompted Antigravity mode must not apply managed profile"
    );
    for blocked in ["local", "disabled", "dismissed"] {
        let mut store = StateStore::open(f.db()).unwrap();
        store.set_setting("agy.mode", blocked).unwrap();
        drop(store);
        assert!(
            launch_env(&f.db(), Provider::Antigravity, &[])
                .unwrap()
                .is_none(),
            "Antigravity mode={blocked} must not apply managed profile"
        );
    }
    let mut store = StateStore::open(f.db()).unwrap();
    store.set_setting("agy.mode", "multi").unwrap();
    drop(store);
    let patch = launch_env(&f.db(), Provider::Antigravity, &[])
        .unwrap()
        .expect("Antigravity mode=multi must apply managed profile");
    let mut cmd = Command::new("/usr/bin/env");
    cmd.env_clear();
    patch.apply(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let expected_home = format!("HOME={}", profile.display());
    assert!(
        stdout.lines().any(|l| l == expected_home),
        "Antigravity mode=multi did not bind HOME to profile:\n{stdout}"
    );
}

#[test]
fn reset_confirmation_requires_credit_and_revisions_and_rejects_corrupt_journal() {
    // Replays PR #16 (acb4fca -> dd55ca5) and strict ResetReceipt parsing against a corrupt journal.
    // Re-exec with isolated SWITCHER_CODEX_BIN pointing to a minimal synthetic app-server stub so
    // the reset path actually executes reserve_reset and validates the persisted receipt.
    if std::env::var_os("SWITCHER_REG_RESET_ISOLATED").is_none() {
        let f = Fixture::new("reset-stub");
        let stub = f.0.join("mock-codex");
        let calls = f.0.join("rpc-calls");
        fs::write(
            &stub,
            format!(
                "#!/usr/bin/python3 -I\nimport json, sys\nfor line in sys.stdin:\n    msg = json.loads(line)\n    if msg.get('method') == 'initialized': continue\n    m = msg.get('method')\n    if m == 'account/rateLimitResetCredit/consume':\n        with open({:?}, 'a') as fh: fh.write(m + '\\n')\n    if m == 'initialize': res = {{}}\n    elif m == 'account/read': res = {{'account': {{'accountId': 'native-codex'}}}}\n    elif m == 'account/rateLimits/read': res = {{'accountId': 'native-codex', 'rateLimitResetCredits': {{'availableCount': 1, 'credits': [{{'id': 'cred-1', 'resetType': 'codexRateLimits', 'status': 'available'}}]}}}}\n    elif m == 'account/rateLimitResetCredit/consume': res = {{'outcome': 'reset'}}\n    else: res = {{'ok': True}}\n    print(json.dumps({{'jsonrpc': '2.0', 'id': msg['id'], 'result': res}}), flush=True)\n",
                calls
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env("SWITCHER_REG_RESET_ISOLATED", "1")
            .env("SWITCHER_CODEX_BIN", &stub)
            .env("SWITCHER_RESET_CALLS", &calls)
            .args([
                "--exact",
                "reset_confirmation_requires_credit_and_revisions_and_rejects_corrupt_journal",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated reset regression failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let calls_path = PathBuf::from(std::env::var_os("SWITCHER_RESET_CALLS").unwrap());
    let f = Fixture::new("reset-confirm");
    let profile = f.private_profile("codex-reset");
    let id = select_profile(&f.db(), Provider::Codex, &profile);
    let mut store = StateStore::open(f.db()).unwrap();
    store
        .set_setting(&format!("credit.{}", id.as_str()), "cred-1")
        .unwrap();
    let state = store.load_provider_state(Provider::Codex).unwrap();
    let account = state.account(&id).unwrap().clone();
    let mut service = Service::new(store);
    let route = format!("/api/accounts/{}/use-reset", id.as_str());

    // Omitting confirmed, credit_id, quota_revision, or account_revision must be rejected with 400.
    for payload in [
        json!({"credit_id": "cred-1", "quota_revision": account.quota_revision.0, "account_revision": account.account_revision.0}),
        json!({"confirmed": true, "quota_revision": account.quota_revision.0, "account_revision": account.account_revision.0}),
        json!({"confirmed": true, "credit_id": "cred-1", "account_revision": account.account_revision.0}),
        json!({"confirmed": true, "credit_id": "cred-1", "quota_revision": account.quota_revision.0}),
    ] {
        let err = service.handle("POST", &route, &payload).unwrap_err();
        assert_eq!(err.status, 400, "payload={payload}");
    }
    // Stale quota_revision or account_revision must fail with 409 without invoking the harness.
    for payload in [
        json!({
            "confirmed": true,
            "credit_id": "cred-1",
            "quota_revision": account.quota_revision.0 + 1,
            "account_revision": account.account_revision.0,
        }),
        json!({
            "confirmed": true,
            "credit_id": "cred-1",
            "quota_revision": account.quota_revision.0,
            "account_revision": account.account_revision.0 + 1,
        }),
    ] {
        let err = service.handle("POST", &route, &payload).unwrap_err();
        assert_eq!(err.status, 409, "payload={payload}");
    }
    assert!(
        !calls_path.exists(),
        "rejected requests must not invoke codex"
    );

    // Separate fixture with a corrupt persisted receipt must fail with 409 without invoking codex.
    let corrupt_fixture = Fixture::new("reset-corrupt");
    let corrupt_profile = corrupt_fixture.private_profile("codex-corrupt");
    let cid = select_profile(&corrupt_fixture.db(), Provider::Codex, &corrupt_profile);
    let mut cstore = StateStore::open(corrupt_fixture.db()).unwrap();
    cstore
        .set_setting(&format!("credit.{}", cid.as_str()), "cred-1")
        .unwrap();
    let caccount = cstore
        .load_provider_state(Provider::Codex)
        .unwrap()
        .account(&cid)
        .unwrap()
        .clone();
    let key = format!("codex:{}:cred-1", cid.as_str());
    let corrupt_journal = json!([{
        "binding": {
            "attempt": key,
            "key": key,
            "provider": "codex",
            "account": cid.as_str(),
            "credit": "cred-1",
            "kind": "weekly",
            "account_revision": caccount.account_revision.0,
            "quota_revision": caccount.quota_revision.0,
            "automatic": false,
        },
        "receipt": "corrupt_unknown_receipt",
        "at": 1000,
    }]);
    cstore
        .set_setting("continuity.reset_attempts.v1", corrupt_journal.to_string())
        .unwrap();
    let mut cservice = Service::new(cstore);
    let err = cservice
        .handle(
            "POST",
            &format!("/api/accounts/{}/use-reset", cid.as_str()),
            &json!({
                "confirmed": true,
                "credit_id": "cred-1",
                "quota_revision": caccount.quota_revision.0,
                "account_revision": caccount.account_revision.0,
            }),
        )
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert!(
        !calls_path.exists(),
        "corrupt journal must fail before invoking codex"
    );

    // Valid confirmation on the clean fixture succeeds and invokes codex.
    let ok = service
        .handle(
            "POST",
            &route,
            &json!({
                "confirmed": true,
                "credit_id": "cred-1",
                "quota_revision": account.quota_revision.0,
                "account_revision": account.account_revision.0,
            }),
        )
        .unwrap();
    assert_eq!(ok["receipt"], "Redeemed");
    assert_eq!(
        fs::read_to_string(&calls_path).unwrap(),
        "account/rateLimitResetCredit/consume\n"
    );
}

#[test]
fn phone_state_uses_positive_projection_and_excludes_settings() {
    let f = Fixture::new("phone-proj");
    let profile = f.private_profile("codex-phone");
    let id = select_profile(&f.db(), Provider::Codex, &profile);
    let mut store = StateStore::open(f.db()).unwrap();
    store
        .set_setting("auth.password_hash", "$argon2id$synthetic-secret")
        .unwrap();
    let mut service = Service::new(store);
    let state = service
        .handle("GET", "/phone/api/state", &Value::Null)
        .unwrap();
    let mut keys: Vec<_> = state
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["accounts", "providers", "revision"]);
    assert!(state["revision"].as_u64().is_some());
    assert_eq!(state["providers"].as_array().unwrap().len(), 7);
    let accounts = state["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0]["id"], id.as_str());
    assert_eq!(accounts[0]["active"], true);
    assert!(state.get("settings").is_none());
    assert!(!state.to_string().contains("synthetic-secret"));
}

#[test]
fn managed_reauth_rejects_simulated_and_marks_harness_login() {
    // Replays PR #21 (73b238a -> c441434) and web dashboard managed reauthentication contract.
    if std::env::var_os("SWITCHER_REG_REAUTH_ISOLATED").is_none() {
        let f = Fixture::new("reauth-stub");
        let stub = f.0.join("mock-claude");
        fs::write(&stub, "#!/bin/sh\nsleep 5\n").unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_REG_REAUTH_ISOLATED", "1")
            .env("SWITCHER_CLAUDE_BIN", &stub)
            .args([
                "--exact",
                "managed_reauth_rejects_simulated_and_marks_harness_login",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated reauth regression failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let f = Fixture::new("reauth");
    let profile = f.private_profile("claude-reauth");
    let id = select_profile(&f.db(), Provider::Claude, &profile);
    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);

    // Simulated reauth on a profile-backed account must be rejected with 409.
    let err = service
        .handle(
            "POST",
            "/api/login",
            &json!({"provider": "claude", "account_id": id.as_str()}),
        )
        .unwrap_err();
    assert_eq!(err.status, 409);

    // Managed reauth on the same profile-backed account starts a harness login.
    let managed = service
        .handle(
            "POST",
            "/api/login",
            &json!({"provider": "claude", "account_id": id.as_str(), "harness": true}),
        )
        .unwrap();
    assert_eq!(managed["status"], "pending");
    assert_eq!(managed["harness"], true);
    let state_id = managed["state"].as_str().unwrap();
    assert_eq!(
        service
            .handle("DELETE", &format!("/api/login/{state_id}"), &Value::Null)
            .unwrap()["status"],
        "cancelled"
    );

    // Simulated new login exposes harness: false cleanly.
    let sim = service
        .handle("POST", "/api/login", &json!({"provider": "claude"}))
        .unwrap();
    assert_eq!(sim["status"], "pending");
    assert_eq!(sim["harness"], false);
}
