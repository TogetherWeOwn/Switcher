use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use switcher_control::{request, serve, Service};
use switcher_domain::*;
use switcher_state::{StateStore, BOOLEAN_SETTINGS};

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("switcher-control-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn store(&self) -> StateStore {
        StateStore::open(self.0.join("state.db")).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn raw(addr: SocketAddr, method: &str, path: &str, headers: &str) -> u16 {
    let mut socket = TcpStream::connect(addr).unwrap();
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\n{headers}\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    response.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn loopback_host_origin_and_framing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let thread = thread::spawn(move || {
        let fixture = Fixture::new("loopback");
        serve(listener, Service::new(fixture.store())).unwrap();
    });
    let host = format!("Host: {addr}");
    assert_eq!(
        raw(addr, "GET", "/api/state", "Host: attacker.invalid"),
        403
    );
    assert_eq!(
        raw(
            addr,
            "GET",
            "/api/state",
            &format!("{host}\r\nhost: attacker.invalid")
        ),
        400
    );
    assert_eq!(raw(addr, "POST", "/api/quit", &host), 403);
    for method in ["POST", "PATCH", "PUT", "DELETE"] {
        for origin in [
            "null",
            "http://attacker.invalid",
            "http://127.0.0.1:1",
            "https://localhost",
        ] {
            assert_eq!(
                raw(
                    addr,
                    method,
                    "/api/quit",
                    &format!("{host}\r\nOrigin: {origin}\r\nContent-Type: application/json")
                ),
                403
            );
        }
    }
    assert_eq!(
        raw(
            addr,
            "POST",
            "/api/quit",
            &format!("{host}\r\nOrigin: http://{addr}\r\nTransfer-Encoding: chunked")
        ),
        400
    );
    assert_eq!(
        raw(
            addr,
            "POST",
            "/api/providers/codex/hide",
            &format!("{host}\r\nOrigin: http://{addr}")
        ),
        200
    );
    let status = request(addr, "GET", "/api/state", &Value::Null).unwrap();
    assert_eq!(status["providers"][1]["hidden"], true);
    request(addr, "POST", "/api/quit", &json!({})).unwrap();
    thread.join().unwrap();
}

#[test]
fn lookup_and_atomic_patches_preserve_state_on_errors() {
    let f = Fixture::new("lookup");
    let mut s = Service::new(f.store());
    let email = "shared@example.invalid";
    for provider in ["codex", "grok"] {
        let account = s
            .handle(
                "POST",
                "/api/accounts",
                &json!({"provider":provider,"key":"fixture","email":email}),
            )
            .unwrap();
        assert_eq!(account["provider"], provider);
        assert!(account["usage"].is_null());
        assert!(!account.to_string().contains("fixture"));
    }
    for selector in [email, "shared"] {
        assert_eq!(
            s.handle("DELETE", &format!("/api/accounts/{selector}"), &json!({}))
                .unwrap_err()
                .status,
            409
        );
    }
    let path = format!("/api/accounts/codex:{email}");
    let account = s
        .handle(
            "PATCH",
            &path,
            &json!({"reserve_limit":20,"auto_use_fable":true}),
        )
        .unwrap();
    assert_eq!(account["provider"], "codex");
    let before = s.handle("GET", "/api/state", &json!({})).unwrap();
    for patch in [
        json!({"reserve_limit":96}),
        json!({"auto_use_fable":false,"end_date":"2000-01-01"}),
        json!({"auto_use_override":"false"}),
        json!({"end_date":"2029-02-29"}),
        json!({"active":true}),
    ] {
        assert_eq!(s.handle("PATCH", &path, &patch).unwrap_err().status, 400);
    }
    assert!(s
        .handle(
            "PATCH",
            "/api/settings",
            &json!({"merge_accounts":true,"other":true})
        )
        .is_err());
    assert!(s
        .handle(
            "PATCH",
            "/api/providers/order",
            &json!({"order":["codex","codex"]})
        )
        .is_err());
    assert_eq!(s.handle("GET", "/api/state", &json!({})).unwrap(), before);
    let mut settings = json!({});
    for key in BOOLEAN_SETTINGS {
        settings[key] = json!(true);
    }
    assert_eq!(
        s.handle("PATCH", "/api/settings", &settings).unwrap(),
        settings
    );
    let revision = s.handle("GET", "/api/state/changes", &json!({})).unwrap();
    assert!(revision["revision"].as_u64() > before["revision"].as_u64());
    for _ in 0..5 {
        assert_eq!(
            s.handle("GET", "/api/state/changes", &json!({})).unwrap(),
            revision
        );
        assert_eq!(
            s.handle("GET", "/api/settings", &json!({})).unwrap(),
            settings
        );
    }
    s.handle("DELETE", &path, &json!({})).unwrap();
    assert_eq!(
        s.handle("GET", "/api/accounts/shared", &json!({})).unwrap()["provider"],
        "grok"
    );
}

#[test]
fn existing_usage_and_manual_hold_survive_repeated_selection() {
    let f = Fixture::new("hold");
    let mut store = f.store();
    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mut a = AccountRecord::new(AccountId::new("a").unwrap());
    a.has_binding = true;
    a.reserve = Some(ReserveLimit::new(20).unwrap());
    a.usage = Observation::Current {
        observed_at: Timestamp(start),
        value: vec![UsageWindow {
            kind: WindowKind::Weekly,
            used_percent: Percent::new(80).unwrap(),
            resets_at: None,
        }],
    };
    store
        .upsert_account(Provider::Codex, &a, Some("local"))
        .unwrap();
    let mut s = Service::new(store);
    let selected = s
        .handle("POST", "/api/accounts/a/activate", &json!({}))
        .unwrap();
    assert_eq!(selected["usage"]["windows"][0]["used_percent"], 80);
    let hold = selected["manual_hold_until"].as_i64().unwrap();
    let end = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!((start + 3600..=end + 3600).contains(&hold));
    assert_eq!(
        s.handle("POST", "/api/accounts/a/activate", &json!({}))
            .unwrap(),
        selected
    );
}

#[test]
fn reauthentication_retains_policy_and_late_completion_cannot_resurrect() {
    let f = Fixture::new("reauth");
    let mut s = Service::new(f.store());
    let a = s
        .handle("POST", "/api/login/import", &json!({"provider":"claude"}))
        .unwrap();
    let path = format!("/api/accounts/{}", a["id"].as_str().unwrap());
    s.handle("PATCH", &path, &json!({"reserve_limit":40}))
        .unwrap();
    let body = json!({"provider":"claude","account_id":a["id"]});
    let begin = s.handle("POST", "/api/login", &body).unwrap();
    let finish = json!({"action":"finish","state":begin["state"]});
    assert_eq!(
        s.handle("POST", "/api/login", &finish).unwrap()["account_id"],
        a["id"]
    );
    assert_eq!(
        s.handle("GET", &path, &json!({})).unwrap()["reserve_limit"],
        40
    );
    let late = s.handle("POST", "/api/login", &body).unwrap();
    s.handle("DELETE", &path, &json!({})).unwrap();
    assert_eq!(
        s.handle(
            "POST",
            "/api/login",
            &json!({"action":"finish","state":late["state"]})
        )
        .unwrap_err()
        .status,
        409
    );
    assert_eq!(
        s.handle("GET", "/api/state", &json!({})).unwrap()["accounts"],
        json!([])
    );
}
