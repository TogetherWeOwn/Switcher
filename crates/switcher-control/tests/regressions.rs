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
        assert!(
            out.status.success(),
            "isolated env-strip regression failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let f = Fixture::new("env-strip");
    for provider in Provider::ALL {
        if provider.spec().auth_env_overrides.is_empty() {
            continue;
        }
        let profile = f.private_profile(provider.as_str());
        select_profile(&f.db(), provider, &profile);
        let patch = launch_env(&f.db(), provider, &[])
            .unwrap()
            .expect("launch env patch");
        let mut cmd = Command::new("/usr/bin/env");
        cmd.env_clear();
        for key in provider.spec().auth_env_overrides {
            cmd.env(key, "synthetic-ambient-override");
        }
        patch.apply(&mut cmd);
        let out = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        for key in provider.spec().auth_env_overrides {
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
    assert!(
        launch_env(&f.db(), Provider::Antigravity, &[])
            .unwrap()
            .is_some(),
        "Antigravity mode=multi must apply managed profile"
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
        fs::write(
            &stub,
            "#!/bin/sh\nwhile IFS= read -r line; do\n  echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}'\ndone\n",
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env("SWITCHER_REG_RESET_ISOLATED", "1")
            .env("SWITCHER_CODEX_BIN", &stub)
            .args([
                "--exact",
                "reset_confirmation_requires_credit_and_revisions_and_rejects_corrupt_journal",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "isolated reset regression failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let f = Fixture::new("reset-confirm");
    let profile = f.private_profile("codex-reset");
    let id = select_profile(&f.db(), Provider::Codex, &profile);
    let mut store = StateStore::open(f.db()).unwrap();
    store
        .set_setting(&format!("credit.{}", id.as_str()), "cred-1")
        .unwrap();
    let state = store.load_provider_state(Provider::Codex).unwrap();
    let account = state.account(&id).unwrap().clone();
    let key = format!("codex:{}:cred-1", id.as_str());
    let corrupt_journal = json!([{
        "binding": {
            "attempt": key,
            "key": key,
            "provider": "codex",
            "account": id.as_str(),
            "credit": "cred-1",
            "kind": "weekly",
            "account_revision": account.account_revision.0,
            "quota_revision": account.quota_revision.0,
            "automatic": false,
        },
        "receipt": "corrupt_unknown_receipt",
        "at": 1000,
    }]);
    store
        .set_setting("continuity.reset_attempts.v1", corrupt_journal.to_string())
        .unwrap();
    let mut service = Service::new(store);
    let route = format!("/api/accounts/{}/use-reset", id.as_str());

    // Omitting credit_id or revisions must be rejected with 400.
    for payload in [
        json!({"confirmed": true}),
        json!({"confirmed": true, "credit_id": "cred-1"}),
        json!({"confirmed": true, "credit_id": "cred-1", "quota_revision": account.quota_revision.0}),
    ] {
        let err = service.handle("POST", &route, &payload).unwrap_err();
        assert_eq!(err.status, 400, "payload={payload}");
    }
    // Stale revisions must fail with 409.
    let err = service
        .handle(
            "POST",
            &route,
            &json!({
                "confirmed": true,
                "credit_id": "cred-1",
                "quota_revision": account.quota_revision.0 + 1,
                "account_revision": account.account_revision.0,
            }),
        )
        .unwrap_err();
    assert_eq!(err.status, 409);

    // Valid confirmation against a corrupt persisted receipt must fail loudly with 409
    // instead of silently returning AlreadyRedeemed.
    let err = service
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
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert!(
        err.message.contains("invalid reset receipt"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn phone_state_uses_positive_projection_and_excludes_settings() {
    let f = Fixture::new("phone-proj");
    let store = StateStore::open(f.db()).unwrap();
    let mut service = Service::new(store);
    let state = service
        .handle("GET", "/phone/api/state", &Value::Null)
        .unwrap();
    let keys: Vec<_> = state
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys.len(), 3);
    assert!(state.get("revision").is_some());
    assert!(state.get("providers").is_some());
    assert!(state.get("accounts").is_some());
    assert!(state.get("settings").is_none());
}

#[test]
fn managed_reauth_rejects_simulated_and_marks_harness_login() {
    // Replays PR #21 (73b238a -> c441434) and web dashboard managed reauthentication contract.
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

    // Simulated new login exposes harness: false cleanly.
    let sim = service
        .handle("POST", "/api/login", &json!({"provider": "claude"}))
        .unwrap();
    assert_eq!(sim["status"], "pending");
    assert_eq!(sim["harness"], false);
}
