use argon2::PasswordHash;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use switcher_control::{request, serve, LocalToken, Service};
use switcher_core::StateStore;
use switcher_core::*;

const EXPECTED_BOOLEAN_SETTINGS: [&str; 7] = [
    "merge_accounts",
    "compact_accounts",
    "menu_usage_bars",
    "antigravity_other_models",
    "reset_notifications",
    "auto_use_reset",
    "auto_switch_claude",
];

fn provider_entry<'a>(state: &'a Value, id: &str) -> &'a Value {
    state["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap_or_else(|| panic!("missing provider {id}"))
}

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

fn start_server(f: &Fixture) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let token = LocalToken::load_or_create(&f.db()).unwrap();
    let service = Service::new(f.store());
    (
        addr,
        thread::spawn(move || serve(listener, service, token).unwrap()),
    )
}

#[test]
fn loopback_host_origin_and_framing() {
    let fixture = Fixture::new("loopback");
    let db = fixture.db();
    let (addr, thread) = start_server(&fixture);
    let auth = fs::read_to_string(db.with_added_extension("token")).unwrap();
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
            let hdr = format!("{host}\r\nOrigin: {origin}\r\nContent-Type: application/json");
            assert_eq!(raw(addr, method, "/api/quit", &hdr), 403);
        }
    }
    let te = format!("{host}\r\nOrigin: http://{addr}\r\nTransfer-Encoding: chunked");
    assert_eq!(raw(addr, "POST", "/api/quit", &te), 400);
    let ok = format!("{host}\r\nOrigin: http://{addr}");
    assert_eq!(raw(addr, "POST", "/api/providers/codex/hide", &ok), 200);
    let status = request(addr, &db, "GET", "/api/state", &Value::Null).unwrap();
    assert_eq!(provider_entry(&status, "codex")["hidden"], true);
    request(addr, &db, "POST", "/api/quit", &json!({})).unwrap();
    thread.join().unwrap();
}

#[test]
fn local_auth_protects_reads_mutations_and_shutdown() {
    let fixture = Fixture::new("auth");
    let db = fixture.db();
    let token_path = db.with_added_extension("token");
    let (addr, server) = start_server(&fixture);
    let value = fs::read(&token_path).unwrap();
    assert_eq!(value.len(), 64);
    assert_eq!(
        fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(LocalToken::load_or_create(&db).is_ok());
    assert_eq!(fs::read(&token_path).unwrap(), value);
    let second_db = fixture.0.join("other.db");
    assert!(LocalToken::load_or_create(&second_db).is_ok());
    let other = fs::read_to_string(second_db.with_added_extension("token")).unwrap();
    assert_ne!(other.as_bytes(), value);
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
    assert_eq!(provider_entry(&state, "codex")["hidden"], false);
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
        assert!(account["usage"].is_null() && !account.to_string().contains("fixture"));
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
    let patched = s
        .handle(
            "PATCH",
            &path,
            &json!({"reserve_limit":20,"auto_use_fable":true}),
        )
        .unwrap();
    assert_eq!(patched["provider"], "codex");
    assert_eq!(patched["reserve_limit"], 20);
    assert_eq!(patched["auto_use_fable"], true);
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
    assert_eq!(
        s.handle(
            "PATCH",
            "/api/settings",
            &json!({"merge_accounts":true,"other":true})
        )
        .unwrap_err()
        .status,
        400
    );
    assert_eq!(
        s.handle(
            "PATCH",
            "/api/providers/order",
            &json!({"order":["codex","codex"]})
        )
        .unwrap_err()
        .status,
        400
    );
    assert_eq!(s.handle("GET", "/api/state", &json!({})).unwrap(), before);
    let mut settings = json!({});
    for key in EXPECTED_BOOLEAN_SETTINGS {
        settings[key] = json!(true);
    }
    assert_eq!(
        s.handle("PATCH", "/api/settings", &settings).unwrap(),
        settings
    );
    let revision = s.handle("GET", "/api/state/changes", &json!({})).unwrap();
    assert!(revision["revision"].as_u64().unwrap() > before["revision"].as_u64().unwrap());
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
    let activated = service
        .handle("POST", "/api/accounts/healthy/activate", &json!({}))
        .unwrap();
    assert_eq!(activated["id"], "healthy");
    assert_eq!(activated["active"], true);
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
        let expected_status = if number % 2 == 0 {
            "completed"
        } else {
            "cancelled"
        };
        let route = format!("{path}/{action}");
        let result = service.handle("POST", &route, &Value::Null).unwrap();
        assert_eq!(result["status"], expected_status);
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

fn browser(addr: SocketAddr, endpoint: &str, token: &str, body: Value, status: u16) -> Value {
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let (method, payload) = if body.is_null() {
        ("GET", String::new())
    } else {
        ("POST", body.to_string())
    };
    let auth = if token.is_empty() {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    write!(socket,"{method} /api/{endpoint} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",payload.len()).unwrap();
    let mut data = String::new();
    socket.read_to_string(&mut data).unwrap();
    let (headers, body) = data.split_once("\r\n\r\n").unwrap();
    assert!(
        headers.starts_with(&format!("HTTP/1.1 {status} ")),
        "{endpoint} {}",
        headers.lines().next().unwrap()
    );
    serde_json::from_str(body).unwrap()
}

#[test]
fn password_lifecycle_and_atomic_device_rotation() {
    let f = Fixture::new("password");
    let (addr, server) = start_server(&f);
    let path = f.db().with_added_extension("token");
    let token = fs::read_to_string(&path).unwrap();
    let pw = json!({"new_password":"long passphrase"});
    let b = |a, e, t, body, st| browser(a, e, t, body, st);
    assert_eq!(
        b(addr, "auth/status", "", Value::Null, 200),
        json!({"locked":true,"password_enabled":false})
    );
    b(addr, "auth/password", "", pw.clone(), 401);
    b(
        addr,
        "auth/password",
        &token,
        json!({"new_password":"short"}),
        400,
    );
    assert_eq!(
        b(addr, "auth/password", &token, pw, 200)["password_enabled"],
        true
    );
    b(addr, "quit", &token, json!({}), 200);
    server.join().unwrap();
    let hash = f
        .store()
        .get_settings()
        .unwrap()
        .remove("auth.password_hash")
        .unwrap();
    let parsed = PasswordHash::new(&hash).unwrap();
    assert_eq!(parsed.algorithm.as_str(), "argon2id");
    assert!(parsed.salt.unwrap().as_str().len() >= 22);
    assert!(!hash.contains("long passphrase"));
    let (addr, server) = start_server(&f);
    assert_eq!(
        b(addr, "auth/status", "", Value::Null, 200),
        json!({"locked":true,"password_enabled":true})
    );
    b(addr, "auth/login", "", json!({"password":"bad"}), 403);
    let login = b(
        addr,
        "auth/login",
        "",
        json!({"password":"long passphrase"}),
        200,
    );
    let session = login["session"].as_str().unwrap();
    assert_eq!(session.len(), 64);
    assert_eq!(
        b(addr, "auth/status", session, Value::Null, 200)["locked"],
        false
    );
    assert!(!b(addr, "state", session, Value::Null, 200)
        .to_string()
        .contains(&hash));
    b(
        addr,
        "auth/password",
        session,
        json!({"current_password":"wrong","new_password":"new passphrase"}),
        403,
    );
    b(
        addr,
        "auth/password",
        session,
        json!({"current_password":"long passphrase","new_password":"new passphrase"}),
        200,
    );
    b(
        addr,
        "auth/disable",
        session,
        json!({"current_password":"new passphrase"}),
        400,
    );
    b(
        addr,
        "auth/disable",
        session,
        json!({"current_password":"long passphrase","confirmed":true}),
        403,
    );
    assert_eq!(
        b(
            addr,
            "auth/disable",
            session,
            json!({"current_password":"new passphrase","confirmed":true}),
            200
        )["password_enabled"],
        false
    );
    b(
        addr,
        "auth/login",
        "",
        json!({"password":"new passphrase"}),
        401,
    );
    b(addr, "auth/rotate-device-token", session, json!({}), 400);
    assert_eq!(
        b(
            addr,
            "auth/rotate-device-token",
            session,
            json!({"confirmed":true}),
            200
        )["rotated"],
        true
    );
    let fresh = fs::read_to_string(&path).unwrap();
    assert!(fresh != token && fresh.len() == 64 && fresh.bytes().all(|x| x.is_ascii_hexdigit()));
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    for obsolete in [session, &token] {
        b(addr, "state", obsolete, Value::Null, 401);
    }
    b(addr, "state", &fresh, Value::Null, 200);
    request(addr, &f.db(), "POST", "/api/quit", &json!({})).unwrap();
    server.join().unwrap();
}

#[test]
fn early_errors_allow_large_json_writes_to_finish() {
    let f = Fixture::new("drain");
    let (addr, server) = start_server(&f);
    for (status, host, length) in [
        (401, addr.to_string(), 32768),
        (403, "bad.invalid".into(), 32768),
        (413, addr.to_string(), 65537),
    ] {
        let mut socket = TcpStream::connect(addr).unwrap();
        write!(socket,"POST /api/settings HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n").unwrap();
        thread::sleep(Duration::from_millis(20));
        let body = format!("\"{}\"", "x".repeat(length.min(65536) - 2));
        socket.write_all(body.as_bytes()).unwrap();
        let mut data = String::new();
        socket.read_to_string(&mut data).unwrap();
        assert!(
            data.starts_with(&format!("HTTP/1.1 {status} ")),
            "expected HTTP/1.1 {status}"
        );
        let (_, json_body) = data.split_once("\r\n\r\n").unwrap();
        let err: Value = serde_json::from_str(json_body).unwrap();
        assert!(
            err["error"].is_string(),
            "expected error string for HTTP {status}"
        );
    }
    request(addr, &f.db(), "POST", "/api/quit", &json!({})).unwrap();
    server.join().unwrap();
}

// Invoke this test in an isolated child so that provider paths and HOME
// cannot affect concurrently running tests (or discover real harnesses).
#[test]
fn seven_official_harness_profiles_and_reports() {
    const CHILD: &str = "SWITCHER_TEST_HARNESSES";
    if std::env::var_os(CHILD).is_none() {
        let f = Fixture::new("mock-providers");
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.env_clear()
            .env("HOME", &f.0)
            .env(CHILD, &f.0)
            .args(["--exact", "seven_official_harness_profiles_and_reports"]);
        for p in Provider::ALL {
            let bin = f.0.join(p.as_str());
            fs::write(&bin, MOCK_HARNESS).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
            cmd.env(format!("SWITCHER_{}_BIN", p.as_str().to_uppercase()), bin);
        }
        let out = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated harness test failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let f = Fixture::new("harness-server");
    let (addr, server) = start_server(&f);
    let api = |method: &str, path: &str, data: Value| request(addr, &f.db(), method, path, &data);
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(std::env::var_os(CHILD).unwrap(), home);
    let control = home.join("mode");
    let start = |provider: &str| {
        let pending = api(
            "POST",
            "/api/login",
            json!({"provider":provider,"harness":true}),
        )
        .unwrap();
        assert_eq!(pending["status"], "pending");
        format!("/api/login/{}", pending["state"].as_str().unwrap())
    };
    let poll = |path: &str, wait_for_prompt: bool| {
        for _ in 0..250 {
            let view = api("GET", path, Value::Null).unwrap();
            if view["status"] != "pending" || (wait_for_prompt && view["output"] != "") {
                return view;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("no login result");
    };
    fs::write(&control, "wait").unwrap();
    let path = start("grok");
    let waiting = poll(&path, true);
    assert_eq!(waiting["status"], "pending");
    assert_eq!(waiting["output"], "Device code ABCD-EFGH");
    assert_eq!(
        api("POST", &format!("{path}/finish"), json!({}))
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(
        api("DELETE", &path, json!({})).unwrap()["status"],
        "cancelled"
    );
    for _ in 0..100 {
        if home.join("terminated").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(home.join("terminated").exists());
    fs::write(&control, "fail").unwrap();
    assert_eq!(poll(&start("copilot"), false)["status"], "failed");
    assert_eq!(
        api("GET", "/api/state", Value::Null).unwrap()["accounts"],
        json!([])
    );
    fs::write(&control, "success").unwrap();
    let mut ids = Vec::new();
    for p in Provider::ALL {
        let view = poll(&start(p.as_str()), false);
        assert_eq!(view["status"], "completed", "{p:?} {view}");
        assert_eq!(view["output"], "Device code ABCD-EFGH");
        let id = view["account_id"].as_str().unwrap();
        let dir = f.0.join("profiles").join(p.as_str()).join(id);
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let account = api("GET", &format!("/api/accounts/{id}"), Value::Null).unwrap();
        assert_eq!(account["profile_ready"], true);
        if p == Provider::Claude {
            fs::write(
                dir.join(".switcher-claude-statusline.json"),
                r#"{"rate_limits":{"seven_day":{"used_percentage":42}}}"#,
            )
            .unwrap();
        }
        ids.push((p, id.to_owned()));
    }
    let all = api("POST", "/api/usage/refresh", json!({})).unwrap();
    assert_eq!(all["failures"], json!([]));
    let refreshed_list = all["refreshed"].as_array().unwrap();
    let refreshed_providers: BTreeSet<&str> = refreshed_list
        .iter()
        .map(|a| a["provider"].as_str().unwrap())
        .collect();
    let expected_providers: BTreeSet<&str> = [
        "claude",
        "codex",
        "antigravity",
        "grok",
        "opencode",
        "gemini",
        "copilot",
    ]
    .into_iter()
    .collect();
    assert_eq!(refreshed_providers, expected_providers);
    let refreshed_ids: BTreeSet<&str> = refreshed_list
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    let expected_ids: BTreeSet<&str> = ids.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(refreshed_ids, expected_ids);
    for a in refreshed_list {
        assert_eq!(a["usage"]["windows"][0]["used_percent"], 42, "{a}");
        assert_eq!(a["identity_verified"], true);
        assert_eq!(a["quota_revision"], 1);
    }
    let forecast = api("GET", "/api/insights/limits", Value::Null).unwrap();
    let history = forecast["history"].as_array().unwrap();
    assert_eq!(history.len(), 8);
    let history_ids: BTreeSet<&str> = history
        .iter()
        .map(|h| h["account_id"].as_str().unwrap())
        .collect();
    assert_eq!(history_ids, expected_ids);
    let forecast_providers: BTreeSet<&str> = forecast["forecast"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["provider"].as_str().unwrap())
        .collect();
    assert_eq!(forecast_providers, expected_providers);
    let id_for = |p| {
        ids.iter()
            .find(|(provider, _)| *provider == p)
            .unwrap()
            .1
            .as_str()
    };
    let agy = id_for(Provider::Antigravity);
    api("POST", &format!("/api/accounts/{agy}/activate"), json!({})).unwrap();
    api(
        "POST",
        "/api/antigravity/local/mode",
        json!({"mode":"multi","confirmed":true}),
    )
    .unwrap();
    let sync = api("POST", "/api/antigravity/local/sync", json!({})).unwrap();
    assert_eq!(sync["usage"]["account_id"], "A");
    assert!(sync["usage"]["status_line"]
        .as_str()
        .unwrap()
        .contains("Gemini 5h 58%"));

    // Let the scheduler commit without a login poll. Then use the actual
    // Claude filter snapshot name and check reserve-based handoff.
    let pending = api(
        "POST",
        "/api/login",
        json!({"provider":"claude","mode":"harness"}),
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while api("GET", "/api/state", Value::Null).unwrap()["accounts"]
        .as_array()
        .unwrap()
        .len()
        < 8
    {
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(Duration::from_millis(50));
    }
    let second = poll(
        &format!("/api/login/{}", pending["state"].as_str().unwrap()),
        false,
    );
    let id = second["account_id"].as_str().unwrap();
    let path = format!("/api/accounts/{id}");
    api("PATCH", &path, json!({"reserve":20})).unwrap();
    api("POST", &format!("{path}/activate"), json!({})).unwrap();
    fs::write(
        f.0.join("profiles/claude")
            .join(id)
            .join(".switcher-windows.json"),
        r#"{"rate_limits":{"seven_day":{"used_percentage":90}}}"#,
    )
    .unwrap();
    let refreshed = api("POST", &format!("{path}/refresh"), json!({})).unwrap();
    assert_eq!(refreshed["active"], false);
    let previous = id_for(Provider::Claude);
    assert_eq!(
        api("GET", &format!("/api/accounts/{previous}"), Value::Null).unwrap()["active"],
        true
    );
    for (provider, mode) in [
        (Provider::Gemini, "consumer"),
        (Provider::OpenCode, "product"),
        (Provider::Grok, "identity"),
    ] {
        fs::write(&control, mode).unwrap();
        let (_, id) = ids.iter().find(|(p, _)| *p == provider).unwrap();
        let path = format!("/api/accounts/{id}");
        assert_eq!(
            api("POST", &format!("{path}/recheck"), json!({}))
                .unwrap_err()
                .status,
            409
        );
        assert_eq!(api("GET", &path, Value::Null).unwrap()["quota_revision"], 1);
    }
    for (p, name) in [
        ("claude", ".claude"),
        ("codex", ".codex"),
        ("antigravity", ".config/antigravity"),
        ("grok", ".config/grok"),
        ("opencode", ".local/share/opencode"),
        ("gemini", ".gemini"),
        ("copilot", ".config/github-copilot"),
    ] {
        let import = || {
            api(
                "POST",
                "/api/login/import",
                json!({"provider":p,"native":true}),
            )
        };
        assert_eq!(import().unwrap_err().status, 409);
        let dir = home.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(import().unwrap_err().status, 409);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let account = import().unwrap();
        assert_eq!(account["profile_ready"], true);
        assert_eq!(
            api(
                "POST",
                "/api/login/import",
                json!({"provider":p,"profile":dir})
            )
            .unwrap()["id"],
            account["id"]
        );
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    }
    api("POST", "/api/quit", json!({})).unwrap();
    server.join().unwrap();
    let mut db = f.store();
    for (p, id) in ids {
        let a = AccountId::new(id).unwrap();
        assert_eq!(
            db.binding(&a).unwrap(),
            Some(format!("harness:{}:{}", p.as_str(), a.as_str()))
        );
        let state = db.load_provider_state(p).unwrap();
        assert_eq!(
            state.account(&a).unwrap().native_account_id.as_deref(),
            Some("A")
        );
    }
}

const MOCK_HARNESS: &str = r#"#!/usr/bin/python3 -I
from pathlib import Path
import os, sys, json, time, signal
binary=Path(sys.argv[0])
p=binary.name
mode=(binary.parent/'mode').read_text()
args=sys.argv[1:]
key=dict(codex='CODEX_HOME',claude='CLAUDE_CONFIG_DIR',antigravity='HOME',grok='GROK_HOME',
         opencode='XDG_DATA_HOME',gemini='GEMINI_CLI_HOME',copilot='COPILOT_HOME')[p]
profile=Path(os.environ[key])
if p=='opencode': profile=profile.parent
assert profile.parent.name==p and profile.stat().st_mode & 0o777 == 0o700
login=dict(codex=['login'],claude=['auth','login'],antigravity=['login'],grok=['login','--device-auth'],
           opencode=[],gemini=[],copilot=['login'])[p]
if args==login:
    assert profile==Path.cwd()
    if mode=='wait':
        signal.signal(signal.SIGTERM,lambda *_:(binary.parent/'terminated').touch())
    print('login token: never-show-this',flush=True)
    print('Device code ABCD-EFGH',file=sys.stderr,flush=True)
    if mode=='wait': time.sleep(30)
    sys.exit(1 if mode=='fail' else 0)
if p=='codex':
    assert args==['app-server']
    for line in sys.stdin:
        msg=json.loads(line)
        if msg['method']=='initialized': continue
        result={'initialize':{},'account/read':{'account':{'accountId':'A'}},
                'account/rateLimits/read':{'accountId':'A','rateLimits':{'primary':{'usedPercent':42}}}}[msg['method']]
        print(json.dumps(dict(id=msg['id'],result=result)),flush=True)
    sys.exit()
meter=dict(used_percent=42)
if p=='claude':
    assert args==['auth','status','--json']
    result=dict(loggedIn=True,accountId='A')
elif p=='antigravity' and args==['login','--status']:
    result=dict(loggedIn=True,accountId='A')
else:
    assert args==['usage','--json']
    result=dict(
        antigravity=dict(quota={'gemini-5h':meter,'claude-weekly':meter}),
        grok=dict(account='B' if mode=='identity' else 'A',remaining_percent=58),
        opencode=dict(account='A',product='Other' if mode=='product' else 'OpenCode Go',windows={'Go Weekly':meter}),
        gemini=dict(account='A',entitlement='Google AI Pro' if mode=='consumer' else 'Enterprise',groups={'flash':meter}),
        copilot=dict(account='A',billing_route='subscription',subscription={'Chat':meter})
    )[p]
print(json.dumps(result))
"#;
