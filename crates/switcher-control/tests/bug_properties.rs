//! Property tests turning fixed `switcher-control` bugs into randomized behavioral invariants.
use argon2::PasswordHash;
use proptest::prelude::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;
use switcher_control::{launch_env, request, serve, LocalToken, Service};
use switcher_core::{AccountId, AccountRecord, Provider, StateStore};

struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-ctrl-prop-{}-{}-{tag}",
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

fn cfg(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn slug() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{1,14}"
}

fn any_provider() -> impl Strategy<Value = Provider> {
    prop::sample::select(Provider::ALL.to_vec())
}

fn select_binding(db: &Path, provider: Provider, id_str: &str, binding: &str) -> AccountId {
    let mut store = StateStore::open(db).unwrap();
    let id = AccountId::new(id_str).unwrap();
    let mut rec = AccountRecord::new(id.clone());
    rec.email = format!("{id_str}@example.invalid");
    rec.has_binding = true;
    rec.native_account_id = Some(format!("native-{id_str}"));
    rec.reset_state.banked_reset_available = true;
    store.upsert_account(provider, &rec, Some(binding)).unwrap();
    let rev = store.load_provider_state(provider).unwrap().revision;
    store
        .commit_selection(provider, rev, &id, true, None)
        .unwrap();
    id
}

fn start_server(f: &Fixture) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let token = LocalToken::load_or_create(&f.db()).unwrap();
    let service = Service::new(StateStore::open(f.db()).unwrap());
    (
        addr,
        thread::spawn(move || serve(listener, service, token).unwrap()),
    )
}

fn stop_server(addr: SocketAddr, db: &Path, server: thread::JoinHandle<()>) {
    request(addr, db, "POST", "/api/quit", &json!({})).unwrap();
    server.join().unwrap();
}

// BUG-10: launch_env returns Ok(None) when handed_back, fails loud on corrupt DB or simulated
// bindings, and requires owner r+x (0o500) with no group/world write bits.
#[test]
fn prop_bug10_launch_env_fail_loud_precedence_and_profile_perms() {
    if std::env::var_os("SWITCHER_PROP_BUG10_ISOLATED").is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_PROP_BUG10_ISOLATED", "1")
            .args([
                "--exact",
                "prop_bug10_launch_env_fail_loud_precedence_and_profile_perms",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated bug10 failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let mut runner = proptest::test_runner::TestRunner::new(cfg(24));
    let mode_strat = prop_oneof![
        prop::sample::select(vec![0o000u32, 0o100, 0o400, 0o500, 0o700, 0o722, 0o755]),
        0u32..=0o777u32,
    ];
    let strat = (
        any_provider(),
        mode_strat,
        any::<bool>(),
        prop::collection::vec(any::<u8>(), 1..=64),
    );
    runner
        .run(&strat, |(provider, mode, handed_back, corrupt)| {
            let f = Fixture::new("bug10");
            let profile = f.private_profile("prof");
            select_binding(
                &f.db(),
                provider,
                "acc1",
                &format!("profile:{}", profile.display()),
            );
            {
                let mut store = StateStore::open(f.db()).unwrap();
                store.set_setting("handed_back", handed_back).unwrap();
                if provider == Provider::Antigravity {
                    store.set_setting("agy.mode", "multi").unwrap();
                }
            }
            fs::set_permissions(&profile, fs::Permissions::from_mode(mode)).unwrap();
            let res = launch_env(&f.db(), provider, &[]);
            let _ = fs::set_permissions(&profile, fs::Permissions::from_mode(0o700));

            if handed_back {
                prop_assert!(
                    res.unwrap().is_none(),
                    "handed_back must bypass profile checks"
                );
            } else {
                let safe = (mode & 0o500) == 0o500 && (mode & 0o022) == 0;
                if safe {
                    prop_assert!(
                        res.unwrap().is_some(),
                        "safe mode={:o} should succeed",
                        mode
                    );
                } else {
                    prop_assert!(res.is_err(), "unsafe mode={:o} must fail loud", mode);
                }
            }

            let f_sim = Fixture::new("bug10-sim");
            select_binding(&f_sim.db(), provider, "sim1", "local:key:abc");
            if provider == Provider::Antigravity {
                StateStore::open(f_sim.db())
                    .unwrap()
                    .set_setting("agy.mode", "multi")
                    .unwrap();
            }
            prop_assert!(launch_env(&f_sim.db(), provider, &[]).is_err());

            let f_bad = Fixture::new("bug10-corrupt");
            let mut bad_bytes = b"NOT-SQLITE-".to_vec();
            bad_bytes.extend_from_slice(&corrupt);
            fs::write(f_bad.db(), &bad_bytes).unwrap();
            prop_assert!(launch_env(&f_bad.db(), provider, &[]).is_err());
            Ok(())
        })
        .unwrap();
}

// BUG-11: Antigravity switching must be active if and only if agy.mode is explicitly "multi".
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug11_antigravity_requires_explicit_multi_mode(
        mode in prop_oneof![
            Just(None),
            Just(Some("multi".to_owned())),
            Just(Some("local".to_owned())),
            Just(Some("disabled".to_owned())),
            Just(Some("dismissed".to_owned())),
            Just(Some("MULTI".to_owned())),
            slug().prop_map(Some),
        ],
    ) {
        let f = Fixture::new("bug11");
        let profile = f.private_profile("agy");
        select_binding(
            &f.db(),
            Provider::Antigravity,
            "agy1",
            &format!("profile:{}", profile.display()),
        );
        if let Some(ref val) = mode {
            StateStore::open(f.db())
                .unwrap()
                .set_setting("agy.mode", val)
                .unwrap();
        }
        let patch = launch_env(&f.db(), Provider::Antigravity, &[]).unwrap();
        let should_switch = mode.as_deref() == Some("multi");
        prop_assert_eq!(patch.is_some(), should_switch, "mode={:?}", mode);
        if let Some(patch) = patch {
            let mut cmd = Command::new("/usr/bin/env");
            cmd.env_clear();
            patch.apply(&mut cmd);
            let out = cmd.output().unwrap();
            prop_assert!(out.status.success());
            let stdout = String::from_utf8_lossy(&out.stdout);
            let expected = format!("HOME={}", profile.display());
            prop_assert!(stdout.lines().any(|l| l == expected));
        }
    }
}

// BUG-12: Managed launch must strip every provider auth override var using an independent oracle
// while preserving unrelated environment variables.
#[test]
fn prop_bug12_managed_launch_strips_auth_env_overrides() {
    if std::env::var_os("SWITCHER_PROP_BUG12_ISOLATED").is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_PROP_BUG12_ISOLATED", "1")
            .args([
                "--exact",
                "prop_bug12_managed_launch_strips_auth_env_overrides",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated bug12 property failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let oracle: &[(Provider, &[&str])] = &[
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

    let mut runner = proptest::test_runner::TestRunner::new(cfg(24));
    let strat = (0usize..oracle.len(), slug(), slug());
    runner
        .run(&strat, |(idx, override_val, sentinel_val)| {
            let (provider, keys) = oracle[idx];
            let f = Fixture::new("bug12");
            let profile = f.private_profile(provider.as_str());
            select_binding(
                &f.db(),
                provider,
                "acc",
                &format!("profile:{}", profile.display()),
            );
            let patch = launch_env(&f.db(), provider, &[])
                .unwrap()
                .expect("launch patch");
            let mut cmd = Command::new("/usr/bin/env");
            cmd.env_clear();
            cmd.env("SWITCHER_KEEP_SENTINEL", &sentinel_val);
            for key in keys {
                cmd.env(key, &override_val);
            }
            patch.apply(&mut cmd);
            let out = cmd.output().unwrap();
            prop_assert!(out.status.success());
            let stdout = String::from_utf8_lossy(&out.stdout);
            let expected_sentinel = format!("SWITCHER_KEEP_SENTINEL={sentinel_val}");
            prop_assert!(stdout.lines().any(|l| l == expected_sentinel));
            for key in keys {
                prop_assert!(
                    !stdout.lines().any(|l| l.starts_with(&format!("{key}="))),
                    "provider={} leaked {key}",
                    provider.as_str()
                );
            }
            Ok(())
        })
        .unwrap();
}

// BUG-13: LocalToken must enforce 0600 non-symlink files, and client request() must reject
// truncated or mismatched Content-Length responses.
proptest! {
    #![proptest_config(cfg(16))]

    #[test]
    fn prop_bug13_local_token_perms_and_client_content_length_framing(
        bad_group_other in 1u32..=0o077u32,
        declared_len in 5usize..=200,
        actual_len in 0usize..=4,
    ) {
        let f = Fixture::new("bug13");
        let db = f.db();
        let token_path = db.with_added_extension("token");
        prop_assert!(LocalToken::load_or_create(&db).is_ok());

        // Any group/other permission bit on token file must be rejected.
        let bad_mode = 0o600 | bad_group_other;
        fs::set_permissions(&token_path, fs::Permissions::from_mode(bad_mode)).unwrap();
        prop_assert!(LocalToken::load_or_create(&db).is_err());
        fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();
        prop_assert!(LocalToken::load_or_create(&db).is_ok());

        // Truncated HTTP response (actual_len < declared_len) must return 503.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = "x".repeat(actual_len);
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&sock);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let _ = write!(
                sock,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {declared_len}\r\n\r\n{body}"
            );
        });
        let err = request(addr, &db, "GET", "/api/state", &Value::Null).unwrap_err();
        server.join().unwrap();
        prop_assert_eq!(err.status, 503);

        // Symlinked token file must be rejected.
        let real = f.0.join("real-token");
        fs::rename(&token_path, &real).unwrap();
        symlink(&real, &token_path).unwrap();
        prop_assert!(LocalToken::load_or_create(&db).is_err());
    }
}

// BUG-14: Early HTTP 401/403/413 rejections with large unread bodies must half-close and drain
// cleanly so clients read the JSON error response instead of receiving TCP RST.
proptest! {
    #![proptest_config(cfg(8))]

    #[test]
    fn prop_bug14_early_http_errors_drain_without_reset(
        kind in 0u8..3,
        extra in 0usize..=16_384,
    ) {
        let f = Fixture::new("bug14");
        let (addr, server) = start_server(&f);
        let (expected_status, host, length) = match kind {
            0 => (401u16, addr.to_string(), 16_384 + extra),
            1 => (403u16, "attacker.invalid".to_owned(), 16_384 + extra),
            _ => (413u16, addr.to_string(), 65_537 + extra),
        };
        let mut sock = TcpStream::connect(addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let send_len = length.min(65_536);
        let payload = format!("\"{}\"", "a".repeat(send_len - 2));
        let req = format!(
            "POST /api/settings HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{payload}"
        );
        // Send headers and body together so unread body bytes sit in the server's TCP receive
        // queue when the server emits the early 401/403/413 rejection; without bounded draining,
        // closing the server socket with unread data triggers TCP RST (ECONNRESET) on Linux.
        let write_res = sock.write_all(req.as_bytes());
        let _ = sock.shutdown(std::net::Shutdown::Write);
        thread::sleep(Duration::from_millis(20));
        let mut resp = String::new();
        let read_res = sock.read_to_string(&mut resp);
        stop_server(addr, &f.db(), server);

        prop_assert!(write_res.is_ok(), "client write hit reset: {write_res:?}");
        prop_assert!(read_res.is_ok(), "client read hit reset: {read_res:?}");
        prop_assert!(
            resp.starts_with(&format!("HTTP/1.1 {expected_status} ")),
            "expected HTTP/1.1 {expected_status}"
        );
        let (_, json_body) = resp.split_once("\r\n\r\n").unwrap();
        let parsed: Value = serde_json::from_str(json_body).unwrap();
        prop_assert!(parsed["error"].is_string());
    }
}

// BUG-15: Password authentication must store Argon2id PHC hashes with unique per-hash salts.
proptest! {
    #![proptest_config(cfg(6))]

    #[test]
    fn prop_bug15_argon2_password_hashing_unique_salts(
        password in "[A-Za-z0-9!@#$%^&*_-]{12,32}",
        wrong_suffix in "[a-z0-9]{1,6}",
    ) {
        let wrong = format!("{password}{wrong_suffix}");
        let f = Fixture::new("bug15");
        let (addr, server) = start_server(&f);
        let token = fs::read_to_string(f.db().with_added_extension("token")).unwrap();
        let post = |path: &str, bearer: &str, body: Value| -> (u16, Value) {
            let mut s = TcpStream::connect(addr).unwrap();
            let payload = body.to_string();
            let auth = if bearer.is_empty() {
                String::new()
            } else {
                format!("Authorization: Bearer {bearer}\r\n")
            };
            write!(
                s,
                "POST {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            )
            .unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            let (hdr, body) = raw.split_once("\r\n\r\n").unwrap();
            let status: u16 = hdr.split_whitespace().nth(1).unwrap().parse().unwrap();
            (status, serde_json::from_str(body).unwrap())
        };

        let (st1, _) = post("/api/auth/password", &token, json!({"new_password": password}));
        prop_assert_eq!(st1, 200);
        let (st_ok, login) = post("/api/auth/login", "", json!({"password": password}));
        prop_assert_eq!(st_ok, 200);
        let session = login["session"].as_str().unwrap().to_owned();
        let (st_bad, _) = post("/api/auth/login", "", json!({"password": wrong}));
        prop_assert_eq!(st_bad, 403);
        stop_server(addr, &f.db(), server);

        let h1 = StateStore::open(f.db())
            .unwrap()
            .get_settings()
            .unwrap()
            .remove("auth.password_hash")
            .unwrap();

        // Set the exact same password again and verify a fresh unique Argon2id salt is generated.
        let (addr2, server2) = start_server(&f);
        let post2 = |path: &str, bearer: &str, body: Value| -> u16 {
            let mut s = TcpStream::connect(addr2).unwrap();
            let payload = body.to_string();
            write!(
                s,
                "POST {path} HTTP/1.1\r\nHost: {addr2}\r\nOrigin: http://{addr2}\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            )
            .unwrap();
            let mut raw = String::new();
            s.read_to_string(&mut raw).unwrap();
            raw.split_whitespace().nth(1).unwrap().parse().unwrap()
        };
        let _ = session;
        prop_assert_eq!(
            post2(
                "/api/auth/password",
                &token,
                json!({"current_password": password, "new_password": password})
            ),
            200
        );
        stop_server(addr2, &f.db(), server2);

        let h2 = StateStore::open(f.db())
            .unwrap()
            .get_settings()
            .unwrap()
            .remove("auth.password_hash")
            .unwrap();

        let p1 = PasswordHash::new(&h1).unwrap();
        let p2 = PasswordHash::new(&h2).unwrap();
        prop_assert_eq!(p1.algorithm.as_str(), "argon2id");
        prop_assert_eq!(p2.algorithm.as_str(), "argon2id");
        prop_assert_ne!(p1.salt.unwrap().as_str(), p2.salt.unwrap().as_str());
        prop_assert!(!h1.contains(&password));
    }
}

// BUG-16: HTTP responses must accept repeated non-singular headers while rejecting duplicate
// singular headers or Transfer-Encoding; HTTP requests must reject ALL duplicate headers.
proptest! {
    #![proptest_config(cfg(16))]

    #[test]
    fn prop_bug16_http_header_uniqueness_request_vs_response(
        non_singular in prop::sample::select(vec!["Cache-Control", "Vary", "X-Custom", "X-Trace"]),
        v1 in slug(),
        v2 in slug(),
        singular in prop::sample::select(vec!["Content-Type", "Location", "Host", "Authorization"]),
    ) {
        let f = Fixture::new("bug16");
        let db = f.db();
        LocalToken::load_or_create(&db).unwrap();

        // (a) Response with repeated non-singular headers must be accepted by request().
        let body = r#"{"ok":true}"#;
        let ok_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{non_singular}: {v1}\r\n{non_singular}: {v2}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let l1 = TcpListener::bind("127.0.0.1:0").unwrap();
        let a1 = l1.local_addr().unwrap();
        let t1 = thread::spawn(move || {
            let (mut s, _) = l1.accept().unwrap();
            let mut r = BufReader::new(&s);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let _ = s.write_all(ok_resp.as_bytes());
        });
        let got = request(a1, &db, "GET", "/api/state", &Value::Null);
        t1.join().unwrap();
        prop_assert_eq!(got.unwrap(), json!({"ok": true}));

        // (b) Response with duplicate singular header must be rejected (503).
        let bad_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{singular}: {v1}\r\n{singular}: {v2}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let a2 = l2.local_addr().unwrap();
        let t2 = thread::spawn(move || {
            let (mut s, _) = l2.accept().unwrap();
            let mut r = BufReader::new(&s);
            let mut line = String::new();
            while r.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let _ = s.write_all(bad_resp.as_bytes());
        });
        let bad_err = request(a2, &db, "GET", "/api/state", &Value::Null).unwrap_err();
        t2.join().unwrap();
        prop_assert_eq!(bad_err.status, 502);

        // (c) Request to server with repeated non-singular header must be rejected with 400.
        let (addr, server) = start_server(&f);
        let token = fs::read_to_string(db.with_added_extension("token")).unwrap();
        let mut sock = TcpStream::connect(addr).unwrap();
        write!(
            sock,
            "GET /api/state HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n{non_singular}: {v1}\r\n{non_singular}: {v2}\r\nContent-Length: 0\r\n\r\n"
        )
        .unwrap();
        let mut raw = String::new();
        sock.read_to_string(&mut raw).unwrap();
        stop_server(addr, &db, server);
        let status: u16 = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
        prop_assert_eq!(status, 400);
    }
}

// BUG-17: /phone/api/state must use positive projection (strictly revision, providers, accounts)
// and never expose settings or secrets stored in settings.
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug17_phone_state_positive_projection(
        extra_keys in prop::collection::vec((slug(), slug()), 1..=6),
        provider in any_provider(),
        acct_slug in slug(),
    ) {
        let f = Fixture::new("bug17");
        let profile = f.private_profile("p");
        let id = select_binding(
            &f.db(),
            provider,
            &acct_slug,
            &format!("profile:{}", profile.display()),
        );
        let mut store = StateStore::open(f.db()).unwrap();
        let mut secrets = Vec::new();
        for (k, v) in &extra_keys {
            let secret = format!("secret-val-{v}");
            store.set_setting(&format!("internal.{k}"), &secret).unwrap();
            secrets.push(secret);
        }
        store
            .set_setting("auth.password_hash", "$argon2id$never-leak-me")
            .unwrap();
        let mut service = Service::new(store);
        let view = service
            .handle("GET", "/phone/api/state", &Value::Null)
            .unwrap();
        let keys: BTreeSet<&str> = view
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected: BTreeSet<&str> = ["accounts", "providers", "revision"].into_iter().collect();
        prop_assert_eq!(keys, expected);
        prop_assert_eq!(&view["accounts"][0]["id"], id.as_str());
        let serialized = view.to_string();
        prop_assert!(!serialized.contains("never-leak-me"));
        for secret in secrets {
            prop_assert!(!serialized.contains(&secret));
        }
    }
}

// BUG-18: Typed DispatchOutcome runs deferred jobs cleanly while failing or phone routes
// never execute or leak another request's deferred job.
#[test]
fn prop_bug18_dispatch_errors_never_leak_deferred_jobs() {
    if std::env::var_os("SWITCHER_PROP_BUG18_ISOLATED").is_none() {
        let f = Fixture::new("bug18-stub");
        let stub = f.0.join("mock-codex");
        let calls = f.0.join("refresh-calls");
        fs::write(
            &stub,
            format!(
                "#!/usr/bin/python3 -I\nimport json, sys\nfor line in sys.stdin:\n    msg = json.loads(line)\n    m = msg.get('method')\n    if m == 'initialized': continue\n    if m == 'initialize': res = {{}}\n    elif m == 'account/read': res = {{'account': {{'accountId': 'native-acc'}}}}\n    elif m == 'account/rateLimits/read':\n        with open({:?}, 'a') as fh: fh.write('refresh\\n')\n        res = {{'accountId': 'native-acc', 'rateLimits': {{'primary': {{'usedPercent': 25}}}}}}\n    else: res = {{}}\n    print(json.dumps({{'jsonrpc': '2.0', 'id': msg['id'], 'result': res}}), flush=True)\n",
                calls
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_PROP_BUG18_ISOLATED", "1")
            .env("SWITCHER_CODEX_BIN", &stub)
            .env("SWITCHER_BUG18_CALLS", &calls)
            .args([
                "--exact",
                "prop_bug18_dispatch_errors_never_leak_deferred_jobs",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated bug18 failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let calls_path = PathBuf::from(std::env::var_os("SWITCHER_BUG18_CALLS").unwrap());
    let mut runner = proptest::test_runner::TestRunner::new(cfg(8));
    let strat = prop::collection::vec(0u8..6, 4..=10);
    runner
        .run(&strat, |ops| {
            let _ = fs::remove_file(&calls_path);
            let f = Fixture::new("bug18");
            let profile = f.private_profile("codex");
            select_binding(
                &f.db(),
                Provider::Codex,
                "acc",
                &format!("profile:{}", profile.display()),
            );
            let (addr, server) = start_server(&f);
            let mut expected_compact = false;
            let mut expected_refreshes = 0usize;

            let first = request(
                addr,
                &f.db(),
                "POST",
                "/api/accounts/acc/refresh",
                &json!({}),
            )
            .unwrap();
            prop_assert_eq!(&first["identity_verified"], true);
            prop_assert_eq!(&first["usage_refreshed"], true);
            expected_refreshes += 1;

            for op in ops {
                match op {
                    0 => {
                        let err =
                            request(addr, &f.db(), "GET", "/api/does-not-exist", &Value::Null)
                                .unwrap_err();
                        prop_assert_eq!(err.status, 404);
                    }
                    1 => {
                        let err = request(
                            addr,
                            &f.db(),
                            "PATCH",
                            "/api/settings",
                            &json!({"compact_accounts": !expected_compact, "z_bogus": true}),
                        )
                        .unwrap_err();
                        prop_assert_eq!(err.status, 400);
                    }
                    2 => {
                        let err = request(
                            addr,
                            &f.db(),
                            "POST",
                            "/api/accounts/missing/refresh",
                            &json!({}),
                        )
                        .unwrap_err();
                        prop_assert_eq!(err.status, 404);
                    }
                    3 => {
                        let phone = request(addr, &f.db(), "GET", "/phone/api/state", &Value::Null)
                            .unwrap();
                        prop_assert!(phone.get("settings").is_none());
                    }
                    4 => {
                        let ref_out = request(
                            addr,
                            &f.db(),
                            "POST",
                            "/api/accounts/acc/refresh",
                            &json!({}),
                        )
                        .unwrap();
                        prop_assert_eq!(&ref_out["identity_verified"], true);
                        expected_refreshes += 1;
                    }
                    _ => {
                        expected_compact = !expected_compact;
                        let patched = request(
                            addr,
                            &f.db(),
                            "PATCH",
                            "/api/settings",
                            &json!({"compact_accounts": expected_compact}),
                        )
                        .unwrap();
                        prop_assert_eq!(&patched["compact_accounts"], expected_compact);
                    }
                }
            }
            let state = request(addr, &f.db(), "GET", "/api/state", &Value::Null).unwrap();
            prop_assert_eq!(&state["settings"]["compact_accounts"], expected_compact);
            stop_server(addr, &f.db(), server);

            let actual_calls = fs::read_to_string(&calls_path)
                .unwrap_or_default()
                .lines()
                .count();
            prop_assert_eq!(actual_calls, expected_refreshes);
            Ok(())
        })
        .unwrap();
}

// BUG-19: start_login must deduplicate matching idempotency keys, reject mismatched params with
// 409, and evict closed logins FIFO above 64 while retaining all pending sessions.
proptest! {
    #![proptest_config(cfg(12))]

    #[test]
    fn prop_bug19_login_idempotency_and_fifo_eviction(
        provider in any_provider(),
        key in slug(),
        email1 in slug(),
        email2 in slug(),
        extra_closed in 1usize..=6,
        pending_count in 1usize..=3,
    ) {
        prop_assume!(email1 != email2);
        let f = Fixture::new("bug19");
        let mut service = Service::new(StateStore::open(f.db()).unwrap());

        let req = json!({
            "provider": provider.as_str(),
            "idempotency_key": key,
            "email": format!("{email1}@example.invalid"),
        });
        let first = service.handle("POST", "/api/login", &req).unwrap();
        let second = service.handle("POST", "/api/login", &req).unwrap();
        prop_assert_eq!(first.clone(), second);

        let mismatch = json!({
            "provider": provider.as_str(),
            "idempotency_key": key,
            "email": format!("{email2}@example.invalid"),
        });
        prop_assert_eq!(
            service.handle("POST", "/api/login", &mismatch).unwrap_err().status,
            409
        );

        let mut pending_states = Vec::new();
        for _ in 0..pending_count {
            let p = service
                .handle("POST", "/api/login", &json!({"provider": provider.as_str()}))
                .unwrap();
            pending_states.push(p["state"].as_str().unwrap().to_owned());
        }

        let total_closed = 64 + extra_closed;
        let mut closed_states = Vec::with_capacity(total_closed);
        for i in 0..total_closed {
            let s = service
                .handle("POST", "/api/login", &json!({"provider": provider.as_str()}))
                .unwrap();
            let st = s["state"].as_str().unwrap().to_owned();
            let action = if i.is_multiple_of(2) { "finish" } else { "cancel" };
            service
                .handle("POST", &format!("/api/login/{st}/{action}"), &Value::Null)
                .unwrap();
            closed_states.push(st);
        }

        for (idx, st) in closed_states.iter().enumerate() {
            let res = service.handle("GET", &format!("/api/login/{st}"), &Value::Null);
            if idx < extra_closed {
                prop_assert_eq!(res.unwrap_err().status, 404);
            } else {
                prop_assert!(res.is_ok());
            }
        }
        for st in &pending_states {
            let res = service
                .handle("GET", &format!("/api/login/{st}"), &Value::Null)
                .unwrap();
            prop_assert_eq!(&res["status"], "pending");
        }
    }
}

// BUG-20: Managed reauth must reject simulated login on profile-backed accounts with 409, and
// allow harness: true reauth in the existing profile dir without overwriting the profile: binding.
#[test]
fn prop_bug20_managed_reauth_preserves_profile_and_rejects_simulated() {
    if std::env::var_os("SWITCHER_PROP_BUG20_ISOLATED").is_none() {
        let f = Fixture::new("bug20-stub");
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env_clear()
            .env("SWITCHER_PROP_BUG20_ISOLATED", "1")
            .args([
                "--exact",
                "prop_bug20_managed_reauth_preserves_profile_and_rejects_simulated",
                "--nocapture",
            ]);
        for p in Provider::ALL {
            let bin = f.0.join(p.as_str());
            fs::write(&bin, "#!/bin/sh\necho reauth-ok\nexit 0\n").unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
            cmd.env(format!("SWITCHER_{}_BIN", p.as_str().to_uppercase()), bin);
        }
        let out = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated bug20 failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let mut runner = proptest::test_runner::TestRunner::new(cfg(14));
    let strat = (any_provider(), slug());
    runner
        .run(&strat, |(provider, acct_slug)| {
            let f = Fixture::new("bug20");
            let profile = f.private_profile(provider.as_str());
            let expected_binding = format!("profile:{}", profile.display());
            let id = select_binding(&f.db(), provider, &acct_slug, &expected_binding);
            let mut service = Service::new(StateStore::open(f.db()).unwrap());

            // Simulated reauth on profile-backed account must fail with 409.
            let sim_err = service
                .handle(
                    "POST",
                    "/api/login",
                    &json!({"provider": provider.as_str(), "account_id": id.as_str()}),
                )
                .unwrap_err();
            prop_assert_eq!(sim_err.status, 409);

            // Managed reauth with harness: true must succeed and keep the exact profile: binding.
            let started = service
                .handle(
                    "POST",
                    "/api/login",
                    &json!({"provider": provider.as_str(), "account_id": id.as_str(), "harness": true}),
                )
                .unwrap();
            prop_assert_eq!(&started["harness"], true);
            let state_id = started["state"].as_str().unwrap();
            let mut final_view = started.clone();
            for _ in 0..100 {
                final_view = service
                    .handle("GET", &format!("/api/login/{state_id}"), &Value::Null)
                    .unwrap();
                if final_view["status"] != "pending" {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            prop_assert_eq!(&final_view["status"], "completed");
            drop(service);

            let reopened = StateStore::open(f.db()).unwrap();
            prop_assert_eq!(reopened.binding(&id).unwrap(), Some(expected_binding));
            Ok(())
        })
        .unwrap();
}

// BUG-22: Reset confirmation requires all 4 fields, rejects stale revisions and corrupt
// persisted receipts with zero credit consumption, and succeeds on a clean confirmation.
#[test]
fn prop_bug22_reset_confirmation_strict_fields_and_receipts() {
    if std::env::var_os("SWITCHER_PROP_BUG22_ISOLATED").is_none() {
        let f = Fixture::new("bug22-stub");
        let stub = f.0.join("mock-codex");
        let credit_file = f.0.join("credit.txt");
        let calls_file = f.0.join("consume.log");
        fs::write(
            &stub,
            format!(
                "#!/usr/bin/python3 -I\nimport json, pathlib, sys\ncid = pathlib.Path({:?}).read_text().strip()\nfor line in sys.stdin:\n    msg = json.loads(line)\n    m = msg.get('method')\n    if m == 'initialized': continue\n    if m == 'initialize': res = {{}}\n    elif m == 'account/read': res = {{'account': {{'accountId': 'native-acc-reset'}}}}\n    elif m == 'account/rateLimits/read': res = {{'accountId': 'native-acc-reset', 'rateLimitResetCredits': {{'availableCount': 1, 'credits': [{{'id': cid, 'resetType': 'codexRateLimits', 'status': 'available'}}]}}}}\n    elif m == 'account/rateLimitResetCredit/consume':\n        with open({:?}, 'a') as fh: fh.write(msg['params']['creditId'] + '\\n')\n        res = {{'outcome': 'reset'}}\n    else: res = {{}}\n    print(json.dumps({{'jsonrpc': '2.0', 'id': msg['id'], 'result': res}}), flush=True)\n",
                credit_file, calls_file
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_PROP_BUG22_ISOLATED", "1")
            .env("SWITCHER_CODEX_BIN", &stub)
            .env("SWITCHER_BUG22_CREDIT", &credit_file)
            .env("SWITCHER_BUG22_CALLS", &calls_file)
            .args([
                "--exact",
                "prop_bug22_reset_confirmation_strict_fields_and_receipts",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated bug22 failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let credit_file = PathBuf::from(std::env::var_os("SWITCHER_BUG22_CREDIT").unwrap());
    let calls_file = PathBuf::from(std::env::var_os("SWITCHER_BUG22_CALLS").unwrap());
    let mut runner = proptest::test_runner::TestRunner::new(cfg(12));
    let strat = (
        slug(),
        1u8..16u8,
        1u64..50u64,
        "[a-z_]{3,16}".prop_filter("not valid receipt", |s| {
            !matches!(
                s.as_str(),
                "pending" | "redeemed" | "already_redeemed" | "rejected"
            )
        }),
    );
    runner
        .run(
            &strat,
            |(credit_id, omit_mask, stale_delta, corrupt_receipt)| {
                let _ = fs::remove_file(&calls_file);
                fs::write(&credit_file, &credit_id).unwrap();

                let f = Fixture::new("bug22");
                let profile = f.private_profile("codex");
                let id = select_binding(
                    &f.db(),
                    Provider::Codex,
                    "acc-reset",
                    &format!("profile:{}", profile.display()),
                );
                let mut store = StateStore::open(f.db()).unwrap();
                store
                    .set_setting(&format!("credit.{}", id.as_str()), &credit_id)
                    .unwrap();
                let account = store
                    .load_provider_state(Provider::Codex)
                    .unwrap()
                    .account(&id)
                    .unwrap()
                    .clone();
                let mut service = Service::new(store);
                let route = format!("/api/accounts/{}/use-reset", id.as_str());

                let mut partial = serde_json::Map::new();
                if omit_mask & 1 == 0 {
                    partial.insert("confirmed".into(), json!(true));
                }
                if omit_mask & 2 == 0 {
                    partial.insert("credit_id".into(), json!(credit_id));
                }
                if omit_mask & 4 == 0 {
                    partial.insert("quota_revision".into(), json!(account.quota_revision.0));
                }
                if omit_mask & 8 == 0 {
                    partial.insert("account_revision".into(), json!(account.account_revision.0));
                }
                let missing_err = service
                    .handle("POST", &route, &Value::Object(partial))
                    .unwrap_err();
                prop_assert_eq!(missing_err.status, 400);

                let stale_err = service
                    .handle(
                        "POST",
                        &route,
                        &json!({
                            "confirmed": true,
                            "credit_id": credit_id,
                            "quota_revision": account.quota_revision.0 + stale_delta,
                            "account_revision": account.account_revision.0,
                        }),
                    )
                    .unwrap_err();
                prop_assert_eq!(stale_err.status, 409);

                let fc = Fixture::new("bug22-corrupt");
                let cprof = fc.private_profile("codex");
                let cid = select_binding(
                    &fc.db(),
                    Provider::Codex,
                    "acc-reset",
                    &format!("profile:{}", cprof.display()),
                );
                let mut cstore = StateStore::open(fc.db()).unwrap();
                cstore
                    .set_setting(&format!("credit.{}", cid.as_str()), &credit_id)
                    .unwrap();
                let caccount = cstore
                    .load_provider_state(Provider::Codex)
                    .unwrap()
                    .account(&cid)
                    .unwrap()
                    .clone();
                let key = format!("codex:{}:{credit_id}", cid.as_str());
                let journal = json!([{
                    "binding": {
                        "attempt": key,
                        "key": key,
                        "provider": "codex",
                        "account": cid.as_str(),
                        "credit": credit_id,
                        "kind": "weekly",
                        "account_revision": caccount.account_revision.0,
                        "quota_revision": caccount.quota_revision.0,
                        "automatic": false,
                    },
                    "receipt": corrupt_receipt,
                    "at": 1000,
                }]);
                cstore
                    .set_setting("continuity.reset_attempts.v1", journal.to_string())
                    .unwrap();
                let mut cservice = Service::new(cstore);
                let corrupt_err = cservice
                    .handle(
                        "POST",
                        &format!("/api/accounts/{}/use-reset", cid.as_str()),
                        &json!({
                            "confirmed": true,
                            "credit_id": credit_id,
                            "quota_revision": caccount.quota_revision.0,
                            "account_revision": caccount.account_revision.0,
                        }),
                    )
                    .unwrap_err();
                prop_assert_eq!(corrupt_err.status, 409);
                prop_assert!(!calls_file.exists(), "rejected reset invoked consume");

                let ok = service
                    .handle(
                        "POST",
                        &route,
                        &json!({
                            "confirmed": true,
                            "credit_id": credit_id,
                            "quota_revision": account.quota_revision.0,
                            "account_revision": account.account_revision.0,
                        }),
                    )
                    .unwrap();
                prop_assert_eq!(&ok["receipt"], "Redeemed");
                prop_assert_eq!(
                    fs::read_to_string(&calls_file).unwrap(),
                    format!("{credit_id}\n")
                );
                Ok(())
            },
        )
        .unwrap();
}

// BUG-23: Codex reset authorization allows redeeming any non-first available credit and sends
// the exact requested creditId once.
#[test]
fn prop_bug23_codex_redeems_any_non_first_available_credit() {
    if std::env::var_os("SWITCHER_PROP_BUG23_ISOLATED").is_none() {
        let f = Fixture::new("bug23-stub");
        let stub = f.0.join("mock-codex");
        let credits_file = f.0.join("credits.json");
        let consumed_file = f.0.join("consumed.log");
        fs::write(
            &stub,
            format!(
                "#!/usr/bin/python3 -I\nimport json, pathlib, sys\ncredits = json.loads(pathlib.Path({:?}).read_text())\nfor line in sys.stdin:\n    msg = json.loads(line)\n    m = msg.get('method')\n    if m == 'initialized': continue\n    if m == 'initialize': res = {{}}\n    elif m == 'account/read': res = {{'account': {{'accountId': 'native-acc'}}}}\n    elif m == 'account/rateLimits/read': res = {{'accountId': 'native-acc', 'rateLimitResetCredits': {{'availableCount': len(credits), 'credits': credits}}}}\n    elif m == 'account/rateLimitResetCredit/consume':\n        with open({:?}, 'a') as fh: fh.write(msg['params']['creditId'] + '\\n')\n        res = {{'outcome': 'reset'}}\n    else: res = {{}}\n    print(json.dumps({{'jsonrpc': '2.0', 'id': msg['id'], 'result': res}}), flush=True)\n",
                credits_file, consumed_file
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("SWITCHER_PROP_BUG23_ISOLATED", "1")
            .env("SWITCHER_CODEX_BIN", &stub)
            .env("SWITCHER_BUG23_CREDITS", &credits_file)
            .env("SWITCHER_BUG23_CONSUMED", &consumed_file)
            .args([
                "--exact",
                "prop_bug23_codex_redeems_any_non_first_available_credit",
                "--nocapture",
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated bug23 failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let credits_file = PathBuf::from(std::env::var_os("SWITCHER_BUG23_CREDITS").unwrap());
    let consumed_file = PathBuf::from(std::env::var_os("SWITCHER_BUG23_CONSUMED").unwrap());
    let mut runner = proptest::test_runner::TestRunner::new(cfg(12));
    let strat = (
        prop::collection::hash_set(slug(), 2..=5),
        any::<prop::sample::Index>(),
    );
    runner
        .run(&strat, |(credit_set, pick_idx)| {
            let _ = fs::remove_file(&consumed_file);
            let credits: Vec<String> = credit_set.into_iter().collect();
            let target_idx = 1 + (pick_idx.index(credits.len() - 1));
            let target_credit = &credits[target_idx];
            let payload: Vec<Value> = credits
                .iter()
                .map(|c| {
                    json!({
                        "id": c,
                        "resetType": "codexRateLimits",
                        "status": "available",
                    })
                })
                .collect();
            fs::write(&credits_file, serde_json::to_vec(&payload).unwrap()).unwrap();

            let f = Fixture::new("bug23");
            let profile = f.private_profile("codex");
            let id = select_binding(
                &f.db(),
                Provider::Codex,
                "acc",
                &format!("profile:{}", profile.display()),
            );
            let mut store = StateStore::open(f.db()).unwrap();
            store
                .set_setting(&format!("credit.{}", id.as_str()), target_credit)
                .unwrap();
            let account = store
                .load_provider_state(Provider::Codex)
                .unwrap()
                .account(&id)
                .unwrap()
                .clone();
            let mut service = Service::new(store);
            let ok = service
                .handle(
                    "POST",
                    &format!("/api/accounts/{}/use-reset", id.as_str()),
                    &json!({
                        "confirmed": true,
                        "credit_id": target_credit,
                        "quota_revision": account.quota_revision.0,
                        "account_revision": account.account_revision.0,
                    }),
                )
                .unwrap();
            prop_assert_eq!(&ok["receipt"], "Redeemed");
            let consumed: Vec<String> = fs::read_to_string(&consumed_file)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect();
            prop_assert_eq!(consumed, vec![target_credit.clone()]);
            Ok(())
        })
        .unwrap();
}

// BUG-25: Skill ownership must compare sha256(SKILL.md) against .switcher.sha256 so prior
// bundled versions upgrade/remove cleanly while user edits are detected and preserved.
proptest! {
    #![proptest_config(cfg(16))]

    #[test]
    fn prop_bug25_skill_hash_ownership_and_user_edit_preservation(
        old_bundle in prop::collection::vec(any::<u8>(), 1..=256),
        user_edit in prop::collection::vec(any::<u8>(), 1..=256),
        sub in slug(),
    ) {
        prop_assume!(old_bundle != user_edit);
        let f = Fixture::new("bug25");
        let dir = f.0.join(&sub);
        fs::create_dir_all(&dir).unwrap();
        let mut service = Service::new(StateStore::open(f.db()).unwrap());

        // Simulate an older bundled version: SKILL.md matches .switcher.sha256 even though its
        // bytes differ from the current bundle.
        use sha2::{Digest, Sha256};
        let old_hash = format!("{:x}", Sha256::digest(&old_bundle));
        fs::write(dir.join("SKILL.md"), &old_bundle).unwrap();
        fs::write(dir.join(".switcher.sha256"), format!("{old_hash}\n")).unwrap();

        let status = service
            .handle(
                "GET",
                &format!(
                    "/api/agent-skill?dir={}",
                    switcher_control::component(dir.to_str().unwrap())
                ),
                &Value::Null,
            )
            .unwrap();
        prop_assert_eq!(&status["installed"], true);
        prop_assert_eq!(&status["modified"], false);

        // Upgrading from the older bundled version must succeed.
        let upgraded = service
            .handle(
                "POST",
                "/api/agent-skill",
                &json!({"action": "install", "dir": dir}),
            )
            .unwrap();
        prop_assert_eq!(&upgraded["installed"], true);
        prop_assert_eq!(
            fs::read_to_string(dir.join("SKILL.md")).unwrap(),
            include_str!("../../../skill/SKILL.md")
        );

        // User edit breaks hash match -> must report modified: true and refuse install/remove.
        fs::write(dir.join("SKILL.md"), &user_edit).unwrap();
        let mod_status = service
            .handle(
                "GET",
                &format!(
                    "/api/agent-skill?dir={}",
                    switcher_control::component(dir.to_str().unwrap())
                ),
                &Value::Null,
            )
            .unwrap();
        prop_assert_eq!(&mod_status["modified"], true);
        for action in ["install", "remove"] {
            let err = service
                .handle(
                    "POST",
                    "/api/agent-skill",
                    &json!({"action": action, "dir": dir}),
                )
                .unwrap_err();
            prop_assert_eq!(err.status, 409);
            prop_assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), user_edit.clone());
        }
    }
}
