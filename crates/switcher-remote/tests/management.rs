use serde_json::{json, Value};
use std::collections::HashMap;
use switcher_control::Service;
use switcher_domain::*;
use switcher_remote::{hub::*, phone::*, AccessError};
use switcher_state::StateStore;

struct Fixture(std::path::PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "remote-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn store(&self) -> StateStore {
        StateStore::open(self.0.join("state.db")).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn exact_inventory_including_negative_management_routes() {
    let mut count = 0;
    for line in include_str!("../../../docs/inventory.tsv").lines() {
        let mut row = line.split('\t');
        let kind = row.next().unwrap();
        if !matches!(kind, "phone" | "desktop" | "route") {
            continue;
        }
        let route = row.next().unwrap().replace("{id}", "abc");
        let (method, path) = route.split_once(' ').unwrap();
        let allowed = PhoneAction::parse(method, path).is_ok();
        if kind == "phone" {
            count += 1;
            assert!(allowed, "{line}");
        } else if allowed {
            assert!(
                include_str!("../../../docs/inventory.tsv")
                    .contains(&format!("phone\t{}\t", route.replace("abc", "{id}"))),
                "{line}"
            );
        }
    }
    assert_eq!(count, 13);
    for (method, path) in [
        ("POST", "/api/cli-setup/codex/install"),
        ("POST", "/api/login"),
        ("GET", "/api/settings"),
        ("POST", "/api/auth/password"),
        ("POST", "/api/remote/host"),
        ("DELETE", "/api/accounts/test"),
        ("POST", "/api/accounts/../activate"),
        ("PATCH", "/api/accounts/%2fsettings"),
        ("GET", "/api/state/"),
        ("POST", "/api/accounts//activate"),
        ("GET", "/api/state?x=1"),
        ("POST", "/api/state"),
        ("POST", "/api/accounts/test/activate/extra"),
    ] {
        assert_eq!(
            PhoneAction::parse(method, path),
            Err(AccessError::Forbidden)
        );
    }
}

#[test]
fn phone_approval_denial_revocation_and_delayed_commands() {
    let fixture = Fixture::new();
    let mut service = Service::new(fixture.store());
    let account = service
        .handle("POST", "/api/login/import", &json!({"provider":"claude"}))
        .unwrap();
    let mut phone = PhoneHandler::default();
    assert!(phone.request_access().is_err());
    phone.set_tailnet_access(true);
    let (a, t1) = phone.request_access().unwrap();
    let (b, t2) = phone.request_access().unwrap();
    let (c, t3) = phone.request_access().unwrap();
    let state = |handler: &PhoneHandler, token: &switcher_remote::DeviceToken| {
        handler.queue(token, "GET", "/api/state", Value::Null)
    };
    assert!(matches!(state(&phone, &t1), Err(AccessError::Pending)));
    phone.decide(&a, SessionState::Approved).unwrap();
    phone.decide(&b, SessionState::Denied).unwrap();
    phone.decide(&c, SessionState::Approved).unwrap();
    assert!(matches!(state(&phone, &t2), Err(AccessError::Denied)));
    assert!(phone.decide(&b, SessionState::Approved).is_err());
    let path = format!("/api/accounts/{}/activate", account["id"].as_str().unwrap());
    let partial = format!(
        "/api/accounts/{}/activate",
        &account["id"].as_str().unwrap()[..6]
    );
    let invalid = phone.queue(&t1, "POST", &partial, json!({})).unwrap();
    assert_eq!(
        phone.execute(invalid, &mut service, |_, _| panic!()),
        Err(AccessError::Stale)
    );
    let cmd = phone.queue(&t1, "POST", &path, json!({})).unwrap();
    let response = phone.execute(cmd, &mut service, |_, _| panic!()).unwrap();
    assert_eq!(response["active"], true);
    let queued = phone
        .queue(&t1, "POST", "/api/usage/refresh", json!({}))
        .unwrap();
    phone.decide(&a, SessionState::Revoked).unwrap();
    assert_eq!(
        phone.execute(queued, &mut service, |_, _| panic!()),
        Err(AccessError::Revoked)
    );
    assert!(matches!(state(&phone, &t1), Err(AccessError::Revoked)));
    let view = phone
        .execute(state(&phone, &t3).unwrap(), &mut service, |_, _| panic!())
        .unwrap();
    assert!(view.get("settings").is_none());
    assert_eq!(view["accounts"][0]["active"], true);
    let command = phone.queue(&t3, "GET", "/api/tokens", Value::Null).unwrap();
    let tokens = phone
        .execute(command, &mut service, |action, _| {
            assert_eq!(action, PhoneAction::Tokens);
            Ok(json!({"total":23}))
        })
        .unwrap();
    assert_eq!(tokens["total"], 23);
    phone.set_tailnet_access(false);
    phone.set_tailnet_access(true);
    assert!(matches!(state(&phone, &t3), Err(AccessError::Revoked)));
}

#[derive(Default)]
struct Harness(Vec<AccountId>);
impl OfficialHarness for Harness {
    fn quota(&mut self, p: Provider, id: &AccountId) -> Result<Vec<UsageWindow>, HubError> {
        assert_eq!(p, Provider::Codex);
        self.0.push(id.clone());
        Ok(vec![UsageWindow {
            kind: WindowKind::Weekly,
            used_percent: Percent::new(73).unwrap(),
            resets_at: None,
        }])
    }
}

#[test]
fn hub_local_clear_preserves_binding_and_credit_and_only_typed_quota_reaches_harness() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    let mut h = Harness::default();
    let id = AccountId::new("one").unwrap();
    let mut account = AccountRecord::new(id.clone());
    account.has_binding = true;
    account.reset_state.banked_reset_available = true;
    account.exhausted_until = Some(Timestamp(200));
    let binding = "private-local-reference";
    store
        .upsert_account(Provider::Codex, &account, Some(binding))
        .unwrap();
    let bindings = HashMap::from([(id.clone(), binding.into())]);
    let mut hub = ManagementHub {
        store: &mut store,
        harness: &mut h,
        bindings: &bindings,
    };
    let files = hub
        .handle("GET", "/v0/management/auth-files", &Value::Null)
        .unwrap();
    assert_eq!(files["files"][0]["id"], "one");
    assert!(!files.to_string().contains(binding));
    let query = "/v0/management/api-call";
    for body in [
        json!({"account_id":"one","url":"https://example.invalid","headers":{"Authorization":"forbidden"}}),
        json!({"account_id":"one","operation":"quota","token":"forbidden"}),
        json!({"account_id":"one","operation":"use-reset"}),
        json!({"account_id":"unknown","operation":"quota"}),
    ] {
        assert!(matches!(
            hub.handle("POST", query, &body),
            Err(HubError::Forbidden)
        ));
    }
    let clear = "/v0/management/reset-quota";
    assert!(hub
        .handle(
            "POST",
            clear,
            &json!({"account_id":"one","credit_id":"credit"})
        )
        .is_err());
    hub.handle("POST", clear, &json!({"account_id":"one"}))
        .unwrap();
    let state = hub.store.load_provider_state(Provider::Codex).unwrap();
    let updated = state.account(&id).unwrap();
    assert_eq!(updated.exhausted_until, None);
    assert_eq!(updated.reset_state, account.reset_state);
    assert_eq!(
        hub.store
            .account_for_binding(Provider::Codex, binding)
            .unwrap(),
        Some(id.clone())
    );
    let response = hub
        .handle(
            "POST",
            query,
            &json!({"account_id":"one","operation":"quota"}),
        )
        .unwrap();
    assert_eq!(response["windows"][0]["used_percent"], 73);
    assert_eq!(h.0, [id]);
}

#[test]
fn paired_enrollment_runs_in_the_host_service_and_revocation_blocks_completion() {
    use std::time::Duration;
    use switcher_remote::sharing::{HostAction, Network, SharingManager};
    let fixture = Fixture::new();
    let mut service = Service::new(fixture.store());
    let mut host = SharingManager::default();
    host.set_enabled(true);
    let code = host.issue_code(Duration::ZERO).unwrap();
    let token = host
        .pair(Network::Local, &code, "workstation", Duration::ZERO)
        .unwrap();
    let mut enroll = |host: &SharingManager, body: Value| {
        host.execute(Network::Local, &token, HostAction::Enroll, |_| {
            service.handle("POST", "/api/login", &body).unwrap()
        })
    };
    let pending = enroll(&host, json!({"provider":"codex"})).unwrap();
    let complete = enroll(&host, json!({"state":pending["state"],"action":"finish"})).unwrap();
    let delayed = enroll(&host, json!({"provider":"claude"})).unwrap();
    let device = host.devices().next().unwrap().id.clone();
    host.revoke(&device).unwrap();
    assert_eq!(
        enroll(&host, json!({"state":delayed["state"],"action":"finish"})),
        Err(AccessError::Revoked)
    );
    let view = service.handle("GET", "/api/state", &Value::Null).unwrap();
    assert_eq!(view["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(view["accounts"][0]["id"], complete["account_id"]);
    assert!(!view.to_string().contains("local:login:"));
}

#[test]
fn phone_snapshot_preserves_decisions_and_only_stores_digests() {
    use SessionState::*;
    let mut handler = PhoneHandler::default();
    handler.set_tailnet_access(true);
    let mut cases = Vec::new();
    for (state, result) in [
        (Pending, Err(AccessError::Pending)),
        (Approved, Ok(())),
        (Denied, Err(AccessError::Denied)),
        (Revoked, Err(AccessError::Revoked)),
    ] {
        let (id, token) = handler.request_access().unwrap();
        if state != Pending {
            handler.decide(&id, state).unwrap();
        }
        cases.push((token, result));
    }
    let snapshot = handler.snapshot();
    let encoded = snapshot.to_json().to_string();
    let value = serde_json::from_str(&encoded).unwrap();
    let mut decoded = PhoneSnapshot::from_json(&value).unwrap();
    assert_eq!(decoded, snapshot);
    let restored = PhoneHandler::restore(decoded.clone()).unwrap();
    for (token, result) in cases {
        assert!(!encoded.contains(token.as_str()));
        assert_eq!(restored.check_device(&token), result);
    }
    for bad in ["00".repeat(31), "ø".repeat(32), "xx".repeat(32)] {
        decoded.sessions[0].token_sha256_hex = bad;
        assert!(matches!(
            PhoneHandler::restore(decoded.clone()),
            Err(AccessError::InvalidSnapshot)
        ));
    }
    let mut bad_state = snapshot.to_json();
    bad_state["sessions"][0]["state"] = json!("invalid");
    assert!(PhoneSnapshot::from_json(&bad_state).is_err());
}
