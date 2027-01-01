use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use switcher_control::{request, serve, LocalToken, Service};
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
        StateStore::open(self.db()).unwrap()
    }

    fn db(&self) -> PathBuf {
        self.0.join("state.db")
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
    let fixture = Fixture::new("loopback");
    let db = fixture.db();
    let token = LocalToken::load_or_create(&db).unwrap();
    let auth = fs::read_to_string(db.with_added_extension("token")).unwrap();
    let server_db = db.clone();
    let thread = thread::spawn(move || {
        serve(
            listener,
            Service::new(StateStore::open(server_db).unwrap()),
            token,
        )
        .unwrap();
    });
    let host = format!("Host: {addr}\r\nAuthorization: Bearer {auth}");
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
    let status = request(addr, &db, "GET", "/api/state", &Value::Null).unwrap();
    assert_eq!(status["providers"][1]["hidden"], true);
    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    thread.join().unwrap();
}

#[test]
fn local_auth_protects_reads_mutations_and_shutdown() {
    let fixture = Fixture::new("auth");
    let db = fixture.db();
    let token_path = db.with_added_extension("token");
    let token = LocalToken::load_or_create(&db).unwrap();
    let value = fs::read(&token_path).unwrap();
    assert_eq!(value.len(), 64);
    assert_eq!(
        fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(LocalToken::load_or_create(&db).is_ok());
    assert!(fs::read(&token_path).unwrap() == value);
    let second_db = fixture.0.join("other.db");
    assert!(LocalToken::load_or_create(&second_db).is_ok());
    let other = fs::read_to_string(second_db.with_added_extension("token")).unwrap();
    assert!(other.as_bytes() != value);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_db = db.clone();
    let server = thread::spawn(move || {
        serve(
            listener,
            Service::new(StateStore::open(server_db).unwrap()),
            token,
        )
        .unwrap();
    });
    let host = format!("Host: {addr}\r\nContent-Type: application/json");
    for (method, path) in [
        ("GET", "/api/state"),
        ("GET", "/api/agent-skill"),
        ("PATCH", "/api/settings"),
        ("POST", "/api/agent-skill"),
        ("POST", "/api/providers/codex/hide"),
        ("POST", "/api/quit"),
    ] {
        assert_eq!(raw(addr, method, path, &host), 401);
        assert_eq!(
            raw(
                addr,
                method,
                path,
                &format!("{host}\r\nAuthorization: Bearer {other}")
            ),
            401
        );
    }
    let state = request(addr, &db, "GET", "/api/state", &Value::Null).unwrap();
    assert_eq!(state["providers"][1]["hidden"], false);
    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    server.join().unwrap();
}

#[test]
fn local_auth_refuses_public_files_and_symlinks() {
    let fixture = Fixture::new("auth-files");
    let db = fixture.db();
    let token_path = db.with_added_extension("token");
    assert!(LocalToken::load_or_create(&db).is_ok());
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(LocalToken::load_or_create(&db).is_err());
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();
    let renamed = fixture.0.join("original");
    fs::rename(&token_path, &renamed).unwrap();
    symlink(renamed, &token_path).unwrap();
    assert!(LocalToken::load_or_create(&db).is_err());
}

#[test]
fn nonblocking_accept_can_retry_until_a_client_connects() {
    let fixture = Fixture::new("retry-accept");
    let db = fixture.db();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let token = LocalToken::load_or_create(&db).unwrap();
    let server_db = db.clone();
    let (done, ended) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let service = Service::new(StateStore::open(server_db).unwrap());
        done.send(serve(listener, service, token)).unwrap();
    });
    assert!(matches!(
        ended.recv_timeout(Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    request(addr, &db, "GET", "/api/state", &Value::Null).unwrap();
    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    ended.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
    server.join().unwrap();
}

#[test]
fn post_connect_io_failures_report_unavailable() {
    enum End {
        Reply(&'static [u8]),
        Reset,
        Timeout,
    }
    let fixture = Fixture::new("client-io");
    let db = fixture.db();
    assert!(LocalToken::load_or_create(&db).is_ok());
    for response in [
        End::Reply(b""),
        End::Reply(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{"),
        End::Reset,
        End::Timeout,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            match response {
                End::Reply(bytes) => socket.write_all(bytes).unwrap(),
                End::Reset => {
                    let linger = libc::linger {
                        l_onoff: 1,
                        l_linger: 0,
                    };
                    // SAFETY: socket is open and linger is the required SO_LINGER value.
                    let result = unsafe {
                        libc::setsockopt(
                            socket.as_raw_fd(),
                            libc::SOL_SOCKET,
                            libc::SO_LINGER,
                            (&linger as *const libc::linger).cast(),
                            std::mem::size_of::<libc::linger>() as libc::socklen_t,
                        )
                    };
                    assert_eq!(result, 0);
                }
                End::Timeout => {
                    // The socket stays open until the client times out and drops it.
                    socket
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
                }
            }
        });
        let error = request(addr, &db, "GET", "/api/state", &Value::Null).unwrap_err();
        assert_eq!(error.status, 503);
        server.join().unwrap();
    }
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
fn manual_activation_rejects_accounts_that_need_relogin() {
    let fixture = Fixture::new("activate-health");
    let mut store = fixture.store();
    let mut a = AccountRecord::new(AccountId::new("expired").unwrap());
    a.has_binding = true;
    a.health.needs_relogin = true;
    store
        .upsert_account(Provider::Codex, &a, Some("local:expired"))
        .unwrap();
    let mut a = AccountRecord::new(AccountId::new("healthy").unwrap());
    a.has_binding = true;
    store
        .upsert_account(Provider::Codex, &a, Some("local:healthy"))
        .unwrap();
    let mut service = Service::new(store);
    service
        .handle("POST", "/api/accounts/healthy/activate", &json!({}))
        .unwrap();
    let before = service.handle("GET", "/api/state", &Value::Null).unwrap();
    let error = service
        .handle("POST", "/api/accounts/expired/activate", &json!({}))
        .unwrap_err();
    assert_eq!(error.status, 409);
    assert_eq!(
        service.handle("GET", "/api/state", &Value::Null).unwrap(),
        before
    );
}

#[test]
fn login_start_key_reuses_state_and_finish_has_no_duplicate_effects() {
    let fixture = Fixture::new("login-retry");
    let mut service = Service::new(fixture.store());
    let body =
        json!({"provider":"claude","idempotency_key":"client-123","email":"a@example.invalid"});
    let start = service.handle("POST", "/api/login", &body).unwrap();
    assert_eq!(start["status"], "pending");
    assert_eq!(service.handle("POST", "/api/login", &body).unwrap(), start);
    let conflict =
        json!({"provider":"claude","idempotency_key":"client-123","email":"b@example.invalid"});
    assert_eq!(
        service
            .handle("POST", "/api/login", &conflict)
            .unwrap_err()
            .status,
        409
    );
    let state = start["state"].as_str().unwrap();
    let finish_path = format!("/api/login/{state}/finish");
    let result = service.handle("POST", &finish_path, &Value::Null).unwrap();
    assert_eq!(result["status"], "completed");
    let before = service.handle("GET", "/api/state", &Value::Null).unwrap();
    assert_eq!(before["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(
        service.handle("POST", &finish_path, &Value::Null).unwrap(),
        result
    );
    assert_eq!(service.handle("POST", "/api/login", &body).unwrap(), result);
    assert_eq!(
        service.handle("GET", "/api/state", &Value::Null).unwrap(),
        before
    );
}

#[test]
fn login_history_evicts_oldest_closed_sessions_and_keeps_pending_ones() {
    let fixture = Fixture::new("login-history");
    let mut service = Service::new(fixture.store());
    let pending = service
        .handle("POST", "/api/login", &json!({"provider":"codex"}))
        .unwrap();
    let pending_path = format!("/api/login/{}", pending["state"].as_str().unwrap());
    let mut closed = Vec::new();
    for number in 0..66 {
        let start = service
            .handle(
                "POST",
                "/api/login",
                &json!({"provider":"codex","idempotency_key":format!("login-{number}")}),
            )
            .unwrap();
        let path = format!("/api/login/{}", start["state"].as_str().unwrap());
        let action = if number % 2 == 0 { "finish" } else { "cancel" };
        let route = format!("{path}/{action}");
        let result = service.handle("POST", &route, &Value::Null).unwrap();
        assert_eq!(
            service.handle("POST", &route, &Value::Null).unwrap(),
            result
        );
        closed.push((path, result));
    }
    let before = service.handle("GET", "/api/state", &Value::Null).unwrap();
    for (number, (path, result)) in closed.into_iter().enumerate() {
        let current = service.handle("GET", &path, &Value::Null);
        if number < 2 {
            assert_eq!(current.unwrap_err().status, 404);
            assert_eq!(
                service
                    .handle("POST", &format!("{path}/finish"), &Value::Null)
                    .unwrap_err()
                    .status,
                404
            );
        } else {
            assert_eq!(current.unwrap(), result);
        }
    }
    assert_eq!(
        service.handle("GET", &pending_path, &Value::Null).unwrap(),
        pending
    );
    assert_eq!(
        service.handle("GET", "/api/state", &Value::Null).unwrap(),
        before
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
