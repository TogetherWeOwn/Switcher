//! Expect tests for stable `switcher-control` contracts: management vs restricted phone
//! state projections and Antigravity status-line formatting.
use expect_test::expect;
use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use switcher_control::{antigravity_statusline, Service};
use switcher_core::{AccountId, AccountRecord, Provider, StateStore, Timestamp};

struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-ctrl-expect-{}-{}-{tag}",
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
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn expect_management_vs_phone_state_projection() {
    let f = Fixture::new("projections");
    let profile = f.0.join("codex-prof");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&profile)
        .unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();

    let mut store = StateStore::open(f.db()).unwrap();
    let id = AccountId::new("acc-codex-1").unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = "alice@example.invalid".into();
    rec.has_binding = true;
    rec.native_account_id = Some("nat-1".into());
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
    store
        .set_setting("auth.password_hash", "$argon2id$never-exposed")
        .unwrap();

    let mut service = Service::new(store);
    let mgmt = service.handle("GET", "/api/state", &Value::Null).unwrap();
    let phone = service
        .handle("GET", "/phone/api/state", &Value::Null)
        .unwrap();

    let snapshot = format!(
        "=== /api/state ===\n{}\n\n=== /phone/api/state ===\n{}\n",
        serde_json::to_string_pretty(&mgmt).unwrap(),
        serde_json::to_string_pretty(&phone).unwrap()
    );
    expect![[r#"
        === /api/state ===
        {
          "accounts": [
            {
              "account_revision": 2,
              "active": true,
              "auto_use_fable": false,
              "auto_use_override": null,
              "banked_reset_available": false,
              "credit_id": null,
              "email": "alice@example.invalid",
              "end_date": "",
              "hand_picked": true,
              "id": "acc-codex-1",
              "inactive": false,
              "manual_hold_until": null,
              "needs_relogin": false,
              "plan": null,
              "profile_ready": true,
              "provider": "codex",
              "provider_revision": 2,
              "quota_revision": 0,
              "reserve": 0,
              "reserve_limit": 0,
              "usage": null
            }
          ],
          "providers": [
            {
              "hidden": false,
              "id": "claude",
              "revision": 0,
              "sort_order": 0
            },
            {
              "hidden": false,
              "id": "codex",
              "revision": 2,
              "sort_order": 1
            },
            {
              "hidden": false,
              "id": "antigravity",
              "revision": 0,
              "sort_order": 2
            },
            {
              "hidden": false,
              "id": "grok",
              "revision": 0,
              "sort_order": 3
            },
            {
              "hidden": false,
              "id": "opencode",
              "revision": 0,
              "sort_order": 4
            },
            {
              "hidden": false,
              "id": "gemini",
              "revision": 0,
              "sort_order": 5
            },
            {
              "hidden": false,
              "id": "copilot",
              "revision": 0,
              "sort_order": 6
            }
          ],
          "revision": 5,
          "settings": {
            "antigravity_other_models": false,
            "auto_switch_claude": false,
            "auto_use_reset": false,
            "compact_accounts": false,
            "menu_usage_bars": false,
            "merge_accounts": false,
            "reset_notifications": false
          }
        }

        === /phone/api/state ===
        {
          "accounts": [
            {
              "account_revision": 2,
              "active": true,
              "auto_use_fable": false,
              "auto_use_override": null,
              "banked_reset_available": false,
              "credit_id": null,
              "email": "alice@example.invalid",
              "end_date": "",
              "hand_picked": true,
              "id": "acc-codex-1",
              "inactive": false,
              "manual_hold_until": null,
              "needs_relogin": false,
              "plan": null,
              "profile_ready": true,
              "provider": "codex",
              "provider_revision": 2,
              "quota_revision": 0,
              "reserve": 0,
              "reserve_limit": 0,
              "usage": null
            }
          ],
          "providers": [
            {
              "hidden": false,
              "id": "claude",
              "revision": 0,
              "sort_order": 0
            },
            {
              "hidden": false,
              "id": "codex",
              "revision": 2,
              "sort_order": 1
            },
            {
              "hidden": false,
              "id": "antigravity",
              "revision": 0,
              "sort_order": 2
            },
            {
              "hidden": false,
              "id": "grok",
              "revision": 0,
              "sort_order": 3
            },
            {
              "hidden": false,
              "id": "opencode",
              "revision": 0,
              "sort_order": 4
            },
            {
              "hidden": false,
              "id": "gemini",
              "revision": 0,
              "sort_order": 5
            },
            {
              "hidden": false,
              "id": "copilot",
              "revision": 0,
              "sort_order": 6
            }
          ],
          "revision": 5
        }
    "#]]
    .assert_eq(&snapshot);
}

#[test]
fn expect_antigravity_statusline_formats() {
    let at = Timestamp(1_700_000_000);
    let cases = [
        ("empty", false, json!({})),
        (
            "core-models",
            false,
            json!({
                "quota": {
                    "gemini-5h": {"used_percent": 42},
                    "claude-weekly": {"used_percent": 15}
                }
            }),
        ),
        (
            "with-other-models-off",
            false,
            json!({
                "quota": {
                    "gemini-5h": {"used_percent": 20},
                    "gpt-oss": {"used_percent": 75}
                }
            }),
        ),
        (
            "with-other-models-on",
            true,
            json!({
                "quota": {
                    "gemini-5h": {"used_percent": 20},
                    "gpt-oss": {"used_percent": 75}
                }
            }),
        ),
    ];
    let mut lines = Vec::new();
    for (name, other_models, input) in cases {
        let bytes = serde_json::to_vec(&input).unwrap();
        let line = antigravity_statusline(&bytes, at, other_models).unwrap();
        lines.push(format!("{name}: {line}"));
    }
    let actual = format!("{}\n", lines.join("\n"));
    expect![[r#"
        empty: Remaining | Gemini 5h Unknown weekly Unknown | Claude/GPT 5h Unknown weekly Unknown
        core-models: Remaining | Gemini 5h 58% weekly Unknown | Claude/GPT 5h Unknown weekly 85%
        with-other-models-off: Remaining | Gemini 5h 80% weekly Unknown | Claude/GPT 5h Unknown weekly Unknown
        with-other-models-on: Remaining | Gemini 5h 80% weekly Unknown | Claude/GPT 5h Unknown weekly Unknown | gpt-oss 25%
    "#]].assert_eq(&actual);
}
