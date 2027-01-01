use serde_json::{json, Value};
use switcher_desktop::*;
use switcher_domain::AccountId;

#[test]
fn routes_match_all_twelve_inventory_entries() {
    let mut count = 0;
    for line in include_str!("../../../docs/inventory.tsv")
        .lines()
        .filter(|l| l.starts_with("desktop\t"))
    {
        let route = line
            .split('\t')
            .nth(1)
            .unwrap()
            .replace("{scope}", "work")
            .replace("{session}", "session")
            .replace("{conversation}", "chat");
        let (method, path) = route.split_once(' ').unwrap();
        Route::parse(method, path).unwrap();
        assert!(Route::parse("PATCH", path).is_err());
        count += 1;
    }
    assert_eq!(count, 12);
    for path in [
        "/api/desktop-relay/scopes//sessions/s/account",
        "/api/desktop-relay/scopes/../conversations/c/account",
        "/api/desktop-relay/start/",
    ] {
        assert_eq!(Route::parse("POST", path), Err(DesktopError::UnknownRoute));
    }
}

#[derive(Default)]
struct Fixture {
    settings: Value,
    backup: Option<Value>,
    restarts: u32,
    mismatch: bool,
}
impl DesktopAdapter for Fixture {
    fn set_running(&mut self, _enabled: bool) -> Result<()> {
        Ok(())
    }
    fn configure(&mut self) -> Result<()> {
        self.backup = Some(self.settings.clone());
        self.settings["routing"] = json!("local");
        Ok(())
    }
    fn restore(&mut self) -> Result<()> {
        self.settings = self.backup.take().unwrap();
        Ok(())
    }
    fn restart(&mut self) -> Result<()> {
        self.restarts += 1;
        Ok(())
    }
    fn select_before_request(
        &mut self,
        _: &Conversation<'_>,
        account: &AccountId,
    ) -> Result<AccountId> {
        Ok(if self.mismatch {
            AccountId::new("other").unwrap()
        } else {
            account.clone()
        })
    }
}

fn post(d: &mut Desktop<Fixture>, path: &str, body: Value) -> Result<Value> {
    d.handle("POST", &format!("/api/desktop-relay/{path}"), &body)
}
fn setup(d: &mut Desktop<Fixture>) {
    post(d, "configure", json!({"confirmed":true})).unwrap();
    post(d, "start", json!({})).unwrap();
    for scope in ["one", "two"] {
        post(d, "scopes", json!({"scope":scope})).unwrap();
    }
    post(
        d,
        "scopes/one/sessions/s/account",
        json!({"account_id":"default"}),
    )
    .unwrap();
    for name in ["a", "b"] {
        post(
            d,
            &format!("scopes/one/conversations/{name}/account"),
            json!({"account_id":name}),
        )
        .unwrap();
    }
}

#[test]
fn conversation_pins_override_session_only_in_their_scope_and_survive_disconnect() {
    let mut d = Desktop::new(Fixture::default());
    setup(&mut d);
    let a = Conversation {
        scope: "one",
        session: "s",
        conversation: "a",
    };
    let b = Conversation {
        conversation: "b",
        ..a
    };
    let other = Conversation { scope: "two", ..a };
    for chat in [&a, &b, &a] {
        assert_eq!(
            d.prepare(chat).unwrap().unwrap().as_str(),
            chat.conversation
        );
    }
    assert_eq!(d.prepare(&other).unwrap(), None);
    post(&mut d, "stop", json!({})).unwrap();
    assert_eq!(d.prepare(&a), Err(DesktopError::Offline));
    post(&mut d, "start", json!({})).unwrap();
    d.handle(
        "DELETE",
        "/api/desktop-relay/scopes/one/conversations/a/account",
        &Value::Null,
    )
    .unwrap();
    assert_eq!(d.prepare(&a).unwrap().unwrap().as_str(), "default");
    assert_eq!(d.prepare(&b).unwrap().unwrap().as_str(), "b");
    d.handle(
        "DELETE",
        "/api/desktop-relay/scopes/one/sessions/s/account",
        &Value::Null,
    )
    .unwrap();
    assert_eq!(d.prepare(&a).unwrap(), None);
    d.handle("DELETE", "/api/desktop-relay/scopes/one", &Value::Null)
        .unwrap();
    assert_eq!(d.prepare(&b), Err(DesktopError::UnknownScope));
    assert_eq!(d.prepare(&other).unwrap(), None);
}

#[test]
fn cancelled_changes_preserve_settings_and_restart_requires_its_own_confirmation() {
    let original = json!({"theme":"dark","routing":"original"});
    let mut d = Desktop::new(Fixture {
        settings: original.clone(),
        ..Fixture::default()
    });
    assert_eq!(
        post(&mut d, "configure", json!({})),
        Err(DesktopError::Cancelled)
    );
    assert_eq!(d.adapter().settings, original);
    setup(&mut d);
    let configured = d.adapter().settings.clone();
    for route in ["restore", "restart-desktop"] {
        assert_eq!(
            post(&mut d, route, json!({"confirmed":false})),
            Err(DesktopError::Cancelled)
        );
    }
    assert_eq!(d.adapter().settings, configured);
    assert_eq!(d.adapter().restarts, 0);
    post(&mut d, "restart-desktop", json!({"confirmed":true})).unwrap();
    assert_eq!(d.adapter().restarts, 1);
    post(&mut d, "restore", json!({"confirmed":true})).unwrap();
    assert_eq!(d.adapter().settings, original);
    assert_eq!(d.adapter().restarts, 1);
}

#[test]
fn unsupported_linux_integration_and_identity_mismatch_are_explicit() {
    let mut d = Desktop::new(LinuxDesktop);
    assert_eq!(
        d.handle("POST", "/api/desktop-relay/start", &Value::Null),
        Err(DesktopError::LinuxDesktopUnavailable)
    );
    let chat = Conversation {
        scope: "one",
        session: "s",
        conversation: "a",
    };
    assert_eq!(
        LinuxDesktop.select_before_request(&chat, &AccountId::new("a").unwrap()),
        Err(DesktopError::CredentialSubstitutionForbidden)
    );
    let mut d = Desktop::new(Fixture {
        mismatch: true,
        ..Fixture::default()
    });
    setup(&mut d);
    assert_eq!(d.prepare(&chat), Err(DesktopError::IdentityMismatch));
}

#[test]
fn sync_rollback_and_reopening_the_registry_preserve_pins_without_restarting() {
    let path = std::env::temp_dir().join(format!("desktop-registry-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let mut d = Desktop::open(Fixture::default(), &path).unwrap();
    setup(&mut d);
    let discovery = sync::Index::from([("s".into(), "source".into())]);
    d.session_sync().unwrap().prepare(&discovery, true).unwrap();
    d.session_sync().unwrap().apply().unwrap();
    post(
        &mut d,
        "scopes/one/conversations/b/account",
        json!({"account_id":"new"}),
    )
    .unwrap();
    drop(d);
    let mut d = Desktop::open(Fixture::default(), &path).unwrap();
    d.session_sync().unwrap().restore(true).unwrap();
    let chat = Conversation {
        scope: "one",
        session: "s",
        conversation: "b",
    };
    assert_eq!(d.intended_account(&chat).unwrap().unwrap().as_str(), "new");
    assert_eq!(d.prepare(&chat), Err(DesktopError::Offline));
    assert_eq!(d.adapter().restarts, 0);
    drop(d);
    std::fs::remove_dir_all(path).unwrap();
}
