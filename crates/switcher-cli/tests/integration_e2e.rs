mod common;
use common::{Instance, BIN};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use switcher_core::StateStore;
use switcher_core::{AccountId, AccountRecord, Provider, Timestamp};

impl Instance {
    fn token(&self) -> String {
        fs::read_to_string(self.dir.join("state.db.token")).unwrap()
    }

    fn http(
        &self,
        method: &str,
        path: &str,
        token: &str,
        extra: &str,
        body: &Value,
        status: u16,
    ) -> String {
        let mut socket = TcpStream::connect(&self.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let auth = if token.is_empty() {
            String::new()
        } else {
            format!("Authorization: Bearer {token}\r\n")
        };
        let payload = if method == "GET" {
            String::new()
        } else {
            body.to_string()
        };
        write!(socket,"{method} {path} HTTP/1.1\r\nHost: {}\r\n{auth}{extra}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",self.addr,payload.len()).unwrap();
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        let (headers, data) = raw.split_once("\r\n\r\n").unwrap();
        let mut header_lines = headers.lines();
        let status_line = header_lines.next().unwrap();
        assert!(
            status_line.starts_with(&format!("HTTP/1.1 {status} ")),
            "{method} {path} {status_line} {data}"
        );
        let parsed_headers: BTreeMap<String, String> = header_lines
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        let csp = parsed_headers
            .get("content-security-policy")
            .unwrap_or_else(|| panic!("missing CSP header in {headers}"));
        let directives: BTreeSet<&str> = csp
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        for required in [
            "default-src 'self'",
            "script-src 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(directives.contains(required), "missing {required} in {csp}");
        }
        assert!(
            !csp.contains("unsafe-"),
            "CSP allows unsafe directive: {csp}"
        );
        assert!(!data.contains(&self.token()));
        data.to_string()
    }
    fn api(&self, method: &str, path: &str, body: Value, status: u16) -> Value {
        serde_json::from_str(&self.http(method, path, &self.token(), "", &body, status)).unwrap()
    }
    fn get(&self, path: &str, status: u16) -> Value {
        self.api("GET", path, Value::Null, status)
    }
    fn post(&self, path: &str, body: Value, status: u16) -> Value {
        self.api("POST", path, body, status)
    }

    fn seed(&self, accounts: &[(Provider, &str)]) {
        let mut db = StateStore::open(self.dir.join("state.db")).unwrap();
        for &(p, id) in accounts {
            let dir = self.dir.join(id);
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            let mut account = AccountRecord::new(AccountId::new(id).unwrap());
            account.has_binding = true;
            account.native_account_id = Some("A".into());
            account.exhausted_until = Some(Timestamp(4_000_000_000));
            db.upsert_account(p, &account, Some(&format!("profile:{}", dir.display())))
                .unwrap();
        }
    }
}

#[test]
fn unified_service_browser_phone_hub_and_stopped_shim() {
    let mut s = Instance::empty("unified");
    s.seed(&[(Provider::Codex, "alpha")]);
    s.start();
    for path in [
        "/",
        "/compact",
        "/login",
        "/assets/app.js",
        "/assets/compact.js",
        "/assets/app.css",
        "/assets/themes.css",
    ] {
        assert!(!s.http("GET", path, "", "", &Value::Null, 200).is_empty());
    }
    let origin = format!(
        "Origin: http://{}\r\nSec-Fetch-Site: same-origin\r\n",
        s.addr
    );
    s.http("GET", "/api/state", "", &origin, &Value::Null, 401);
    s.http("POST", "/api/auth/login", "", &origin, &json!({}), 401);
    s.http(
        "POST",
        "/api/auth/login",
        &s.token(),
        "Origin: http://other.invalid\r\n",
        &json!({}),
        403,
    );
    s.http(
        "GET",
        "/",
        &s.token(),
        "Sec-Fetch-Site: cross-site\r\n",
        &Value::Null,
        403,
    );
    let raw = s.http(
        "POST",
        "/api/auth/login",
        &s.token(),
        &origin,
        &json!({}),
        200,
    );
    let session = serde_json::from_str::<Value>(&raw).unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();
    let state_json: Value =
        serde_json::from_str(&s.http("GET", "/api/state", &session, "", &Value::Null, 200))
            .unwrap();
    assert_eq!(state_json["accounts"][0]["id"], "alpha");
    s.http(
        "PATCH",
        "/api/settings",
        &session,
        &origin,
        &json!({"compact_accounts":true}),
        200,
    );
    assert_eq!(s.ok(&["settings"])["compact_accounts"], true);
    s.http(
        "POST",
        "/api/auth/logout",
        &session,
        &origin,
        &json!({}),
        200,
    );
    s.http("GET", "/api/state", &session, "", &Value::Null, 401);
    for (name, key) in [
        ("load", "memory"),
        ("insights", "totals"),
        ("forecast", "forecast"),
        ("awake", "enabled"),
        ("autostart", "enabled"),
        ("share", "devices"),
        ("phone", "devices"),
        ("desktop", "scopes"),
        ("antigravity", "mode"),
        ("setup", "codex"),
        ("hand-back", "handed_back"),
        ("update", "status"),
    ] {
        assert!(s.ok(&[name]).get(key).is_some(), "{name}");
    }
    for args in [
        &["reset", "alpha"][..],
        &["disconnect"],
        &["hand-back", "on"],
        &["desktop", "restart"],
        &["update", "install"],
        &["share", "revoke", "id"],
        &["phone", "revoke", "id"],
    ] {
        s.cli(args, "", 2);
    }
    s.ok(&["use", "alpha"]);
    for cmd in [
        &["refresh"][..],
        &["refresh", "alpha"],
        &["reset", "alpha", "--yes"],
        &["setup", "codex", "--test"],
    ] {
        let err = s.cli(cmd, "", 1);
        assert!(err["error"].is_string(), "{cmd:?}: expected error string");
    }

    s.ok(&["phone", "on"]);
    let device = s.ok(&["phone", "request"]);
    let token = device["token"].as_str().unwrap();
    let id = device["id"].as_str().unwrap();
    s.http("GET", "/phone/api/state", token, "", &Value::Null, 403);
    s.ok(&["phone", "approve", id]);
    s.http("GET", "/api/state", token, "", &Value::Null, 401);
    let mut count = 0;
    for route in include_str!("../../../docs/inventory.tsv")
        .lines()
        .filter_map(|line| line.strip_prefix("phone\t"))
    {
        let (method, path) = route.split('\t').next().unwrap().split_once(' ').unwrap();
        let (body, status) = match path {
            "/api/accounts/{id}" => (json!({"reserve":23}), 200),
            "/api/accounts/{id}/inactive" => (json!({"inactive":false}), 200),
            "/api/accounts/{id}/use-reset" => (json!({}), 400),
            "/api/accounts/{id}/refresh" | "/api/usage/refresh" => (json!({}), 409),
            _ => (json!({}), 200),
        };
        let data = s.http(
            method,
            &format!("/phone{}", path.replace("{id}", "alpha")),
            token,
            "",
            &body,
            status,
        );
        if path == "/api/state" {
            assert!(!data.contains("settings"));
        }
        count += 1;
    }
    assert_eq!(count, 13);
    for (method, path) in [
        ("PATCH", "settings"),
        ("POST", "quit"),
        ("POST", "accounts/al/activate"),
        ("GET", "state?debug"),
        ("GET", "remote"),
    ] {
        s.http(
            method,
            &format!("/phone/api/{path}"),
            token,
            "",
            &json!({}),
            403,
        );
    }
    s.ok(&["phone", "revoke", id, "--yes"]);
    s.http("GET", "/phone/api/state", token, "", &Value::Null, 403);
    assert_eq!(
        s.get("/v0/management/auth-files", 200)["files"][0]["id"],
        "alpha"
    );
    assert_eq!(
        s.post(
            "/v0/management/reset-quota",
            json!({"account_id":"alpha"}),
            200
        )["local_exhaustion_cleared"],
        true
    );
    s.post(
        "/v0/management/api-call",
        json!({"account_id":"alpha","operation":"quota","url":"forbidden"}),
        403,
    );
    s.post(
        "/v0/management/api-call",
        json!({"account_id":"alpha","operation":"quota"}),
        409,
    );
    s.stop();
    let mut db = StateStore::open(s.dir.join("state.db")).unwrap();
    let state = db.load_provider_state(Provider::Codex).unwrap();
    assert!(state.accounts[0].exhausted_until.is_none());
    assert_eq!(state.accounts[0].reserve.unwrap().get(), 23);
    drop(db);
    let shim = s.dir.join("codex");
    symlink(BIN, &shim).unwrap();
    let out = Command::new(shim)
        .env_clear()
        .env("SWITCHER_STATE_DB", s.dir.join("state.db"))
        .env("SWITCHER_SHIM_TARGET", "/usr/bin/printenv")
        .arg("CODEX_HOME")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        s.dir.join("alpha").to_str().unwrap()
    );
}

#[test]
fn utilities_local_pairing_archive_and_desktop() {
    let mut s = Instance::new("local");
    s.ok(&["version"]);
    s.ok(&["licenses"]);
    assert!(s.ok(&["tray"])["url"]
        .as_str()
        .unwrap()
        .ends_with("/compact"));
    assert_eq!(s.ok(&["open"])["opened"], false);
    assert!(s
        .cli(&["antigravity-statusline"], "{}", 0)
        .as_str()
        .unwrap()
        .contains("Remaining"));
    s.ok(&["install", "--files-only"]);
    assert!(s.dir.join(".local/lib/switcher/bin/codex").is_symlink());
    s.ok(&["install-cli", "--dir", "bin"]);
    assert!(s.dir.join("bin/switcher").is_symlink());
    assert_eq!(s.ok(&["autostart", "on"])["enabled"], true);
    s.ok(&["autostart", "off"]);
    assert_eq!(s.ok(&["setup", "codex"])["managed_profiles"], true);
    assert_eq!(
        s.ok(&["setup", "codex", "--undo"])["managed_profiles"],
        false
    );
    assert_eq!(s.ok(&["share", "on"])["enabled"], true);
    assert_eq!(s.ok(&["away", "on"])["tailnet"], true);
    let code = s.ok(&["share", "code"]);
    assert_eq!(
        s.ok(&["connect", "local", "--code", code["code"].as_str().unwrap()])["mode"],
        "Host"
    );
    s.ok(&["discover"]);
    s.ok(&["update-host"]);
    assert_eq!(s.ok(&["use-host", "off"])["mode"], "Local");
    assert!(s
        .ok(&["disconnect", "--yes"])
        .get("mode")
        .is_some_and(Value::is_null));
    s.ok(&["antigravity", "local", "on"]);
    assert_eq!(
        s.ok(&["antigravity", "mode", "multi", "--yes"])["mode"],
        "multi"
    );
    s.ok(&["awake", "off"]);
    s.ok(&["awake", "--battery", "22", "--lid", "on"]);
    assert_eq!(s.ok(&["awake"])["battery_cutoff"], 22);
    s.api("PATCH", "/api/awake", json!({"enabled":false}), 200);
    s.api(
        "PUT",
        "/api/system/device",
        json!({"name":"workstation"}),
        200,
    );
    assert_eq!(s.ok(&["load"])["name"], "workstation");
    s.api("PUT", "/api/tokens/device", json!({"name":"lab"}), 200);
    let logs = s.dir.join(".claude/projects");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("test.jsonl"),concat!(r#"{"type":"assistant","timestamp":"2020-07-15T07:11:12Z","sessionId":"fixture","requestId":"req","message":{"id":"m1","model":"offline","usage":{"input_tokens":10,"output_tokens":5}}}"#,"\n")).unwrap();
    for added in [1, 0] {
        assert_eq!(
            s.post("/api/tokens/refresh", json!({}), 200)["added_records"],
            added
        );
    }
    assert_eq!(
        s.ok(&["insights", "--range", "all"])["totals"]["tokens"],
        15
    );
    assert_eq!(
        s.get("/api/tokens/ledgers", 200)["ledgers"][0]["computer"],
        "lab"
    );
    s.get("/api/insights/codex-days", 200);
    s.post("/api/desktop-relay/scopes", json!({"scope":"sample"}), 200);
    s.post(
        "/api/desktop-relay/scopes/sample/sessions/x/account",
        json!({"account_id":"abc"}),
        200,
    );
    s.post(
        "/api/claude/sync",
        json!({"confirmed":true,"sessions":{"x":"local-ref"}}),
        200,
    );
    s.stop();
    s.start();
    assert_eq!(s.ok(&["desktop"])["scopes"][0]["sessions"]["x"], "abc");
    for action in ["configure", "start", "restart-desktop"] {
        s.post(
            &format!("/api/desktop-relay/{action}"),
            json!({"confirmed":true}),
            409,
        );
    }
    for action in ["restore", "stop"] {
        s.post(
            &format!("/api/desktop-relay/{action}"),
            json!({"confirmed":true}),
            200,
        );
    }
    let scope = "/api/desktop-relay/scopes/sample";
    let pin = format!("{scope}/conversations/y/account");
    s.post(&pin, json!({"account_id":"xyz"}), 200);
    s.api("DELETE", &pin, json!({}), 200);
    s.api(
        "DELETE",
        &format!("{scope}/sessions/x/account"),
        json!({}),
        200,
    );
    s.api("DELETE", scope, json!({}), 200);
    assert_eq!(s.ok(&["desktop"])["scopes"], json!([]));
    assert_eq!(s.ok(&["hand-back", "on", "--yes"])["handed_back"], true);
    s.cli(&["share", "on"], "", 1);
    assert_eq!(s.ok(&["hand-back", "off"])["handed_back"], false);
    s.stop();
    s.cli(&["uninstall"], "", 2);
    s.ok(&["uninstall", "--files-only", "--yes"]);
    assert!(!s.dir.join(".local/bin/switcher").exists());
}

#[test]
fn installed_shim_matches_direct_and_rust_parity_across_all_providers() {
    let mut s = Instance::new("shim-parity");
    s.ok(&["install", "--files-only"]);
    let bin = s.dir.join(".local/lib/switcher/bin");
    let direct = s.dir.join("direct");
    fs::create_dir(&direct).unwrap();
    for name in Provider::all_shim_names() {
        assert_eq!(
            fs::read_link(bin.join(name)).unwrap(),
            s.dir.join(".local/lib/switcher/switcher-shim")
        );
        symlink(BIN, direct.join(name)).unwrap();
    }

    let import = |p: Provider, profile: &str| {
        let home = s.dir.join(profile);
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let account = s.ok(&[
            "login",
            "import",
            p.as_str(),
            "--profile",
            home.to_str().unwrap(),
            "--native-id",
            profile,
        ]);
        account["id"].as_str().unwrap().to_owned()
    };
    for p in Provider::ALL {
        let profile = match p {
            Provider::Codex => continue,
            Provider::OpenCode => ".local/share/opencode",
            _ => p.as_str(),
        };
        s.ok(&["use", &import(p, profile)]);
    }
    s.ok(&["antigravity", "mode", "multi", "--yes"]);
    let alpha = import(Provider::Codex, "alpha");
    let beta = import(Provider::Codex, "beta");

    let switcher = s.dir.join(".local/bin/switcher");
    let held = s.dir.join("held-switcher");
    fs::rename(&switcher, &held).unwrap();
    let codex = bin.join("codex");
    for (account, profile) in [(&alpha, "alpha"), (&beta, "beta"), (&alpha, "alpha")] {
        s.ok(&["use", account]);
        let out = Command::new(&codex)
            .env_clear()
            .env("SWITCHER_STATE_DB", s.dir.join("state.db"))
            .env("SWITCHER_SHIM_TARGET", "/usr/bin/printenv")
            .arg("CODEX_HOME")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        assert_eq!(
            out.stdout,
            format!("{}\n", s.dir.join(profile).display()).as_bytes()
        );
    }
    let probe = s.compare_shim_binary(&codex);
    assert_profile_parity(&s, &bin, &direct, &probe);
    s.stop();
    assert_profile_parity(&s, &bin, &direct, &probe);

    fs::rename(&held, &switcher).unwrap();
    assert_installed_shim_diagnostics(&s, &bin);
}

fn assert_profile_parity(s: &Instance, bin: &Path, direct: &Path, probe: &Path) {
    let launch = |dir: &Path, name: &str, overrides: &[&str], args: &[&str]| {
        let mut cmd = Command::new(dir.join(name));
        cmd.env_clear()
            .env("SWITCHER_STATE_DB", s.dir.join("state.db"))
            .env("SWITCHER_SHIM_TARGET", probe)
            .env("SENTINEL", "kept")
            .env("HOME", "/caller")
            .env("GEMINI_HOME", "/caller/.gemini")
            .env("XDG_DATA_HOME", "/caller/data")
            .arg("--dump-env")
            .args(args);
        for key in overrides {
            cmd.env(key, "synthetic");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{cmd:?}: {out:?}"
        );
        String::from_utf8(out.stdout).unwrap()
    };

    for spec in Provider::SPECS {
        for &name in spec.shim_names {
            let check = |args: &[&str], expected: &[(&str, &Path)]| {
                let env = launch(bin, name, spec.auth_env_overrides, args);
                let reference = launch(direct, name, spec.auth_env_overrides, args);
                assert_eq!(env, reference, "{name} {args:?}");
                let vars: Vec<_> = env.split_terminator('\0').collect();
                assert!(vars.contains(&"SENTINEL=kept"), "{name}: {vars:?}");
                for key in spec
                    .auth_env_overrides
                    .iter()
                    .chain(&["SWITCHER_SHIM_TARGET"])
                {
                    let prefix = format!("{key}=");
                    assert!(
                        !vars.iter().any(|v| v.starts_with(&prefix)),
                        "{name}: {vars:?}"
                    );
                }
                for (key, path) in expected {
                    let entry = format!("{key}={}", path.display());
                    assert!(
                        vars.contains(&entry.as_str()),
                        "{name} {args:?}: expected {entry} in {vars:?}"
                    );
                }
            };
            let (key, path) = match spec.provider {
                Provider::Codex => ("CODEX_HOME", "alpha"),
                Provider::Claude => ("CLAUDE_CONFIG_DIR", spec.id),
                Provider::Grok => ("GROK_HOME", spec.id),
                Provider::Gemini => ("GEMINI_CLI_HOME", spec.id),
                Provider::Copilot => ("COPILOT_HOME", spec.id),
                Provider::OpenCode => ("XDG_DATA_HOME", ".local/share"),
                Provider::Antigravity => {
                    let home = s.dir.join("antigravity");
                    let managed = [
                        ("HOME", home.as_path()),
                        ("GEMINI_HOME", &home.join(".gemini")),
                    ];
                    let caller = [
                        ("HOME", Path::new("/caller")),
                        ("GEMINI_HOME", Path::new("/caller/.gemini")),
                    ];
                    check(&[], &managed);
                    check(&["--gemini-dir=/custom", "--"], &caller);
                    check(&["--app-data-dir", "/custom"], &caller);
                    check(&["--", "--gemini-dir=/custom"], &managed);
                    continue;
                }
            };
            check(&[], &[(key, &s.dir.join(path))]);
        }
    }
}

fn assert_installed_shim_diagnostics(s: &Instance, bin: &Path) {
    let db = s.dir.join("state.db");
    let conflict = Command::new(bin.join("claude"))
        .env_clear()
        .env("SWITCHER_STATE_DB", &db)
        .env("SWITCHER_SHIM_TARGET", "/bin/echo")
        .env("CLAUDE_SECURESTORAGE_CONFIG_DIR", "/caller")
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(126), "{conflict:?}");
    assert!(conflict.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("split Claude credential storage"),
        "{conflict:?}"
    );

    let codex = bin.join("codex");
    let wrappers = s.dir.join("wrappers");
    let targets = s.dir.join("targets");
    fs::create_dir(&wrappers).unwrap();
    fs::create_dir(&targets).unwrap();
    symlink("/bin/echo", targets.join("codex")).unwrap();
    let wrapper = wrappers.join("codex");
    for interpreter in ["/usr/bin/env codex".to_owned(), codex.display().to_string()] {
        fs::write(&wrapper, format!("#!{interpreter}\n")).unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        let launch = |path: &[&Path]| {
            Command::new("/usr/bin/timeout")
                .arg("5s")
                .arg(&codex)
                .arg("forwarded")
                .env_clear()
                .env("SWITCHER_STATE_DB", &db)
                .env("PATH", std::env::join_paths(path).unwrap())
                .output()
                .unwrap()
        };
        let out = launch(&[bin, &wrappers, &targets]);
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{interpreter}: {out:?}"
        );
        assert_eq!(out.stdout, b"forwarded\n");
        let err = launch(&[bin, &wrappers]);
        assert_eq!(err.status.code(), Some(126), "{interpreter}: {err:?}");
        assert!(err.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&err.stderr).contains("resolves to the shim"),
            "{interpreter}: {err:?}"
        );
    }
}

#[test]
fn installed_codex_shim_falls_back_to_switcher_for_future_launch_cache() {
    let mut s = Instance::empty("future-launch-cache");
    s.seed(&[(Provider::Codex, "alpha")]);
    s.ok(&["install", "--files-only"]);
    s.start();
    s.ok(&["use", "alpha"]);
    s.stop();

    let db = s.dir.join("state.db");
    let cache = db.with_added_extension("launch");
    let switcher = s.dir.join(".local/bin/switcher");
    let held = s.dir.join("held-switcher");
    let probe = || {
        Command::new(s.dir.join(".local/lib/switcher/bin/codex"))
            .env_clear()
            .env("SWITCHER_STATE_DB", &db)
            .env("SWITCHER_SHIM_TARGET", "/usr/bin/printenv")
            .arg("CODEX_HOME")
            .output()
            .unwrap()
    };
    let expected = format!("{}\n", s.dir.join("alpha").display());
    // Prove the magic alone switches the installed shim to the fallback path.
    fs::rename(&switcher, &held).unwrap();
    let out = probe();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(out.stdout, expected.as_bytes());
    let mut bytes = fs::read(&cache).unwrap();
    bytes[..8].copy_from_slice(b"SWLNCH99");
    fs::write(&cache, bytes).unwrap();
    let out = probe();
    assert_eq!(out.status.code(), Some(126), "{out:?}");
    assert_eq!(out.stderr, b"switcher: cannot exec fallback\n");

    fs::rename(&held, &switcher).unwrap();
    let out = probe();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(out.stdout, expected.as_bytes());
}

#[test]
fn installed_codex_shim_preserves_routing_and_fallback_diagnostics() {
    let mut s = Instance::empty("installed-shim");
    s.seed(&[(Provider::Codex, "alpha")]);
    s.ok(&["install", "--files-only"]);
    let db = s.dir.join("state.db");
    let profile = s.dir.join("alpha");
    let switcher = s.dir.join(".local/bin/switcher");
    let shims = s.dir.join(".local/lib/switcher/bin");
    let shim = shims.join("codex");
    assert_eq!(
        fs::read_link(&shim).unwrap(),
        s.dir.join(".local/lib/switcher/switcher-shim")
    );
    let probe = || {
        let mut cmd = Command::new(&shim);
        cmd.env_clear()
            .env("SWITCHER_STATE_DB", &db)
            .env("SWITCHER_SHIM_TARGET", "/usr/bin/env")
            .env("OPENAI_API_KEY", "synthetic")
            .env("KEEP", "untouched");
        cmd
    };
    let check_env = |managed: bool| {
        let out = probe().output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty());
        let vars = String::from_utf8(out.stdout).unwrap();
        let expected = if managed {
            format!("CODEX_HOME={}", profile.display())
        } else {
            "OPENAI_API_KEY=synthetic".into()
        };
        assert_eq!(
            vars.lines().map(str::to_owned).collect::<BTreeSet<_>>(),
            BTreeSet::from([
                format!("SWITCHER_STATE_DB={}", db.display()),
                "KEEP=untouched".into(),
                expected,
            ])
        );
    };
    let fails = |cmd: &mut Command, reason: &str| {
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(126), "{out:?}");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
    };

    s.start();
    s.ok(&["use", "alpha"]);
    let held = s.dir.join("held-switcher");
    fs::rename(&switcher, &held).unwrap();
    check_env(true);
    s.stop();
    check_env(true);
    fs::rename(&held, &switcher).unwrap();

    let real = s.dir.join("real");
    fs::create_dir(&real).unwrap();
    symlink("/usr/bin/printenv", real.join("codex")).unwrap();
    fs::remove_file(db.with_added_extension("launch")).unwrap();
    let out = probe()
        .env_remove("SWITCHER_SHIM_TARGET")
        .env("PATH", std::env::join_paths([&shims, &real]).unwrap())
        .arg("CODEX_HOME")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, format!("{}\n", profile.display()).as_bytes());
    fails(
        probe().env("SWITCHER_SHIM_TARGET", &shim),
        "resolves to the shim",
    );

    let mut store = StateStore::open(&db).unwrap();
    fails(
        probe().env("CODEX_HOME", "/caller"),
        "conflicting caller CODEX_HOME",
    );
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o777)).unwrap();
    fails(&mut probe(), "unsafe");
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
    let stale = fs::read(db.with_added_extension("launch")).unwrap();
    store.set_setting("handed_back", true).unwrap();
    check_env(false);
    fs::write(db.with_added_extension("launch"), stale).unwrap();
    check_env(false);
    store.set_setting("handed_back", false).unwrap();
    let state = store.load_provider_state(Provider::Codex).unwrap();
    store
        .upsert_account(
            Provider::Codex,
            &state.accounts[0],
            Some("local:unverified"),
        )
        .unwrap();
    fails(&mut probe(), "unverified local account");
    drop(store);
    fs::write(&db, "corrupt").unwrap();
    fails(&mut probe(), "cannot read Switcher selection");
}

#[test]
fn dedicated_harness_and_durable_reset() {
    let mut s = Instance::empty("adapter");
    s.seed(&[(Provider::Codex, "alpha")]);
    let mock = s.dir.join("offline-codex");
    fs::write(&mock,r#"#!/usr/bin/python3 -I
import json, os, sys
assert sys.argv[1:] == ["app-server"]
os.chdir(os.environ["CODEX_HOME"])
for line in sys.stdin:
    msg=json.loads(line)
    method=msg["method"]
    if method=="initialized": continue
    if method=="initialize": result={"userAgent":"fixture"}
    elif method=="account/read":
        result={"account":{"accountId":"A","planType":"plus"}}
    elif method=="account/rateLimits/read":
        result={"accountId":"A","rateLimits":{"primary":{"usedPercent":71}},
                "rateLimitResetCredits":{"availableCount":1,"credits":[{"id":"one","resetType":"codexRateLimits","status":"available"}]}}
    elif method=="account/rateLimitResetCredit/consume":
        assert msg["params"]["creditId"]=="one"
        with open("spent","a") as out: print(msg["params"]["idempotencyKey"],file=out)
        result={"outcome":"reset"}
    else: raise AssertionError(method)
    print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":result}),flush=True)
"#).unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
    s.start();
    s.ok(&["use", "alpha"]);
    assert_eq!(
        s.ok(&["setup", "codex", "--test"])["identity_verified"],
        true
    );
    let view = s.ok(&["refresh", "alpha"]);
    assert_eq!(view["usage"]["windows"][0]["used_percent"], 71);
    assert_eq!(view["credit_id"], "one");
    assert_eq!(view["profile_ready"], true);
    let mut confirmation = json!({"confirmed":true,"quota_revision":view["quota_revision"],"account_revision":view["account_revision"]});
    s.post("/api/accounts/alpha/use-reset", confirmation.clone(), 400);
    confirmation["credit_id"] = json!("another");
    s.post("/api/accounts/alpha/use-reset", confirmation, 409);
    assert_eq!(
        s.post("/v0/management/quota", json!({"account_id":"alpha"}), 200)["windows"][0]
            ["used_percent"],
        71
    );
    assert_eq!(
        s.post(
            "/v0/management/api-call",
            json!({"account_id":"alpha","operation":"quota"}),
            200
        )["windows"][0]["used_percent"],
        71
    );
    assert_eq!(s.ok(&["forecast"])["forecast"][0]["remaining"], 29);
    s.post(
        "/api/accounts/alpha/use-reset",
        json!({"confirmed":true}),
        400,
    );
    s.post(
        "/api/accounts/alpha/use-reset",
        json!({"confirmed":true,"quota_revision":0,"account_revision":0,"credit_id":"one"}),
        409,
    );
    s.cli(&["reset", "alpha"], "", 2);
    assert!(!s.dir.join("alpha/spent").exists());
    let receipt = s.ok(&["reset", "codex", "--yes"]);
    assert_eq!(receipt["receipt"], "Redeemed");
    s.stop();
    s.start();
    assert_eq!(s.ok(&["reset", "alpha", "--yes"]), receipt);
    let spent = fs::read_to_string(s.dir.join("alpha/spent")).unwrap();
    let spent_lines: Vec<_> = spent.lines().collect();
    assert_eq!(
        spent_lines,
        vec![receipt["idempotency_key"].as_str().unwrap()]
    );
    assert!(!spent_lines[0].is_empty());
    let rechecked = s.api("POST", "/api/accounts/alpha/recheck", json!({}), 200);
    assert_eq!(rechecked["identity_verified"], true);
    s.stop();
}

#[test]
fn signed_local_update_rejects_tampering_and_requires_confirmation() {
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};
    let mut s = Instance::empty("update");
    let key = SigningKey::from_bytes(&[7; 32]);
    fs::write(s.dir.join("release-key"), key.verifying_key().as_bytes()).unwrap();
    let bundle = s.dir.join("bundle");
    fs::create_dir(&bundle).unwrap();
    let artifact = b"offline test artifact";
    let manifest=json!({"schema":1,"version":"2.0.0","os":"linux","arch":std::env::consts::ARCH,"sha256":format!("{:x}",Sha256::digest(artifact))}).to_string();
    fs::write(bundle.join("manifest.json"), &manifest).unwrap();
    fs::write(bundle.join("manifest.sig"), [0; 64]).unwrap();
    s.start();
    s.ok(&["install", "--files-only"]);
    let installed_bin = s.dir.join(".local/bin/switcher");
    let original_bin = fs::read(&installed_bin).unwrap();
    s.cli(&["update", "check"], "", 1);
    fs::write(
        bundle.join("manifest.sig"),
        key.sign(manifest.as_bytes()).to_bytes(),
    )
    .unwrap();
    assert_eq!(s.ok(&["update", "check"])["available"], true);
    fs::write(bundle.join("switcher"), b"tampered").unwrap();
    s.cli(&["update", "install", "--yes"], "", 1);
    assert_eq!(fs::read(&installed_bin).unwrap(), original_bin);
    fs::write(bundle.join("switcher"), artifact).unwrap();
    s.cli(&["update", "install"], "", 2);
    assert_eq!(fs::read(&installed_bin).unwrap(), original_bin);
    assert_eq!(
        s.ok(&["update", "install", "--yes"])["restart_required"],
        true
    );
    assert_eq!(fs::read(&installed_bin).unwrap(), artifact);
    assert_eq!(s.ok(&["update", "check"])["available"], false);
    s.stop();
}

#[test]
fn background_start_reuses_live_service() {
    let mut s = Instance::empty("background");
    let ready = s.ok(&["start", "--addr", "127.0.0.1:0"]);
    s.addr = ready["addr"].as_str().unwrap().into();
    let result = s.ok(&["start"]);
    assert_eq!(result["status"], "running");
    assert_eq!(result["addr"], ready["addr"]);
    s.ok(&["quit", "--yes"]);
}

#[test]
fn managed_codex_setup_preserves_native_routing() {
    let mut s = Instance::empty("setup");
    s.seed(&[(Provider::Codex, "alpha")]);
    let native = s.dir.join(".codex");
    fs::create_dir(&native).unwrap();
    let config = native.join("config.toml");
    let original = "model_provider = \"native\"\n";
    fs::write(&config, original).unwrap();
    let shim = s.dir.join("codex");
    symlink(BIN, &shim).unwrap();
    s.start();
    s.ok(&["use", "alpha"]);
    for (flag, managed) in [
        ("--install", true),
        ("--undo", false),
        ("--reselect", true),
        ("--remove-legacy", true),
    ] {
        assert_eq!(s.ok(&["setup", "codex", flag])["managed_profiles"], managed);
        let output = Command::new(&shim)
            .env_clear()
            .env("SWITCHER_STATE_DB", s.dir.join("state.db"))
            .env("SWITCHER_SHIM_TARGET", "/usr/bin/printenv")
            .arg("CODEX_HOME")
            .output()
            .unwrap();
        if managed {
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout).unwrap().trim(),
                s.dir.join("alpha").to_str().unwrap()
            );
        } else {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
        }
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
    }
    s.stop();
}

#[test]
fn opencode_key_uses_private_harness_store() {
    let mut s = Instance::new("go-key");
    s.ok(&["install", "--files-only"]);
    let fake = "fixture-go-key";
    let view = s.cli(&["add-key", "opencode"], fake, 0);
    assert!(!view.to_string().contains(fake));
    let id = view["id"].as_str().unwrap();
    s.ok(&["use", id]);
    s.stop();
    assert!(!fs::read(s.dir.join("state.db"))
        .unwrap()
        .windows(fake.len())
        .any(|x| x == fake.as_bytes()));
    fs::remove_file(s.dir.join(".local/bin/switcher")).unwrap();
    let shim = s.dir.join(".local/lib/switcher/bin/opencode");
    let output = Command::new(shim)
        .env_clear()
        .env("SWITCHER_STATE_DB", s.dir.join("state.db"))
        .env("SWITCHER_SHIM_TARGET", "/usr/bin/env")
        .env("OPENCODE_AUTH_CONTENT", "other")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let env_out = String::from_utf8(output.stdout).unwrap();
    assert!(
        !env_out
            .lines()
            .any(|l| l.starts_with("OPENCODE_AUTH_CONTENT=")),
        "ambient OPENCODE_AUTH_CONTENT leaked:\n{env_out}"
    );
    let xdg_data_home = env_out
        .lines()
        .find_map(|l| l.strip_prefix("XDG_DATA_HOME="))
        .expect("missing XDG_DATA_HOME");
    let auth = std::path::Path::new(xdg_data_home).join("opencode/auth.json");
    assert_eq!(
        fs::metadata(&auth).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let entry: Value = serde_json::from_slice(&fs::read(auth).unwrap()).unwrap();
    assert_eq!(entry["opencode-go"]["key"], fake);
}

#[test]
fn managed_shim_never_falls_back_on_invalid_selection() {
    use std::os::unix::process::CommandExt;
    let mut s = Instance::empty("fail-loud");
    let db = s.dir.join("state.db");
    let launch = |name: &str, conflict: Option<&str>| {
        let mut cmd = Command::new(BIN);
        cmd.arg0(name)
            .env_clear()
            .env("SWITCHER_STATE_DB", &db)
            .env("SWITCHER_SHIM_TARGET", "/bin/echo")
            .arg("direct");
        if let Some(key) = conflict {
            cmd.env(key, "/caller");
        }
        cmd.output().unwrap()
    };
    let direct = |name| {
        let out = launch(name, None);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"direct\n");
    };
    let fails = |name, key, reason: &str| {
        let out = launch(name, key);
        assert_eq!(out.status.code(), Some(126), "{out:?}");
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
    };
    direct("codex");
    assert!(!db.exists());
    s.seed(&[(Provider::Codex, "alpha"), (Provider::Claude, "beta")]);
    direct("codex");
    s.start();
    s.ok(&["use", "alpha"]);
    s.ok(&["use", "beta"]);
    fails("codex", Some("CODEX_HOME"), "CODEX_HOME");
    fails("claude", Some("CLAUDE_CONFIG_DIR"), "CLAUDE_CONFIG_DIR");
    fs::set_permissions(s.dir.join("alpha"), fs::Permissions::from_mode(0o777)).unwrap();
    fails("codex", None, "unsafe");
    fs::remove_dir(s.dir.join("alpha")).unwrap();
    fails("codex", None, "missing");
    for p in ["codex", "antigravity"] {
        let placeholder = s.ok(&["login", "import", p]);
        assert_eq!(placeholder["profile_ready"], false);
        assert!(placeholder["credit_id"].is_null());
        s.ok(&["use", placeholder["id"].as_str().unwrap()]);
    }
    fails("codex", None, "unverified");
    direct("agy");
    s.stop();
    {
        let mut store = StateStore::open(&db).unwrap();
        store.set_setting("handed_back", true).unwrap();
        direct("codex");
    }
    fs::write(&db, "corrupt").unwrap();
    fails("codex", None, "Switcher selection");
}

#[test]
fn state_and_quit_respond_while_codex_is_waiting() {
    use std::{thread, time::Instant};
    let mut s = Instance::empty("slow-refresh");
    s.seed(&[(Provider::Codex, "alpha")]);
    let mock = s.dir.join("offline-codex");
    fs::write(
        &mock,
        r#"#!/usr/bin/python3 -I
import os, json, sys, time
os.chdir(os.environ["CODEX_HOME"])
for line in sys.stdin:
    msg=json.loads(line)
    method=msg["method"]
    if method=="initialized": continue
    if method=="initialize": result={}
    if method=="account/read":
        open("started","w").close()
        while not os.path.exists("release"): time.sleep(.01)
        result={"account":{"accountId":"A"}}
    if method=="account/rateLimits/read":
        result={"accountId":"A","rateLimits":{"primary":{"usedPercent":71}}}
    print(json.dumps({"id":msg["id"],"result":result}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
    s.start();
    for quit in [false, true] {
        let started = s.dir.join("alpha/started");
        let release = s.dir.join("alpha/release");
        thread::scope(|scope| {
            let worker =
                scope.spawn(|| s.api("POST", "/api/accounts/alpha/refresh", json!({}), 409));
            let deadline = Instant::now() + Duration::from_secs(3);
            while !started.exists() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
            let start = Instant::now();
            let state = s.api("GET", "/api/state", Value::Null, 200);
            assert_eq!(state["accounts"][0]["id"], "alpha");
            assert!(state["accounts"][0]
                .get("usage")
                .is_some_and(Value::is_null));
            if quit {
                s.api("POST", "/api/quit", json!({}), 200);
            } else {
                s.api("PATCH", "/api/accounts/alpha", json!({"reserve":20}), 200);
            }
            assert!(start.elapsed() < Duration::from_secs(1));
            assert!(!worker.is_finished());
            fs::write(&release, "").unwrap();
            let error = worker.join().unwrap();
            assert!(error["error"].is_string(), "expected error string");
            if !quit {
                let after = s.api("GET", "/api/state", Value::Null, 200);
                assert_eq!(after["accounts"][0]["reserve"], 20);
                assert!(after["accounts"][0]
                    .get("usage")
                    .is_some_and(Value::is_null));
            }
        });
        fs::remove_file(started).unwrap();
        fs::remove_file(release).unwrap();
    }
}
