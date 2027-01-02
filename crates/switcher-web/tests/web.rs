use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use switcher_control::Service;
use switcher_control::{serve, LocalToken};
use switcher_core::StateStore;

const EXPECTED_BOOLEAN_SETTINGS: [&str; 7] = [
    "merge_accounts",
    "compact_accounts",
    "menu_usage_bars",
    "antigravity_other_models",
    "reset_notifications",
    "auto_use_reset",
    "auto_switch_claude",
];

struct Server {
    addr: SocketAddr,
    dir: PathBuf,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "switcher-web-{}-{}",
            std::process::id(),
            addr.port()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("test.db");
        let token = LocalToken::load_or_create(&path).unwrap();
        let worker = thread::spawn(move || {
            let service = Service::new(StateStore::open(path).unwrap());
            serve(listener, service, token).unwrap();
        });
        Self {
            addr,
            dir,
            worker: Some(worker),
        }
    }

    fn send(&self, method: &str, path: &str, headers: &str, body: &str, status: u16) -> String {
        let mut socket = TcpStream::connect(self.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let token = fs::read_to_string(self.dir.join("test.db.token")).unwrap();
        let headers = format!("{headers}\r\nAuthorization: Bearer {token}");
        let request = format!(
            "{method} {path} HTTP/1.1\r\n{headers}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let mut lines = headers.lines();
        assert_eq!(
            lines.next().unwrap().split_whitespace().nth(1).unwrap(),
            status.to_string(),
            "{method} {path}: {response}"
        );
        let fields: HashMap<String, String> = lines
            .map(|line| {
                let (k, v) = line.split_once(':').unwrap();
                (k.trim().to_ascii_lowercase(), v.trim().to_owned())
            })
            .collect();
        assert_eq!(fields["content-length"], body.len().to_string());
        assert_eq!(fields["x-content-type-options"], "nosniff");
        assert_eq!(fields["x-frame-options"], "DENY");
        assert_eq!(fields["referrer-policy"], "no-referrer");
        assert_eq!(fields["cache-control"], "no-store");
        let actual_csp: BTreeSet<&str> = fields["content-security-policy"]
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let expected_csp: BTreeSet<&str> = [
            "default-src 'self'",
            "script-src 'self'",
            "style-src 'self'",
            "connect-src 'self'",
            "object-src 'none'",
            "base-uri 'none'",
            "frame-ancestors 'none'",
            "form-action 'self'",
        ]
        .into_iter()
        .collect();
        assert_eq!(actual_csp, expected_csp);
        let mime = if status != 200 || path.starts_with("/api/") {
            "application/json"
        } else if path == "/favicon.ico" {
            "image/svg+xml"
        } else if path.ends_with(".css") {
            "text/css; charset=utf-8"
        } else if path.ends_with(".js") {
            "text/javascript; charset=utf-8"
        } else {
            "text/html; charset=utf-8"
        };
        assert_eq!(fields["content-type"], mime);
        body.to_owned()
    }

    fn get(&self, path: &str, status: u16) -> String {
        self.send("GET", path, &format!("Host: {}", self.addr), "", status)
    }

    fn api(&self, method: &str, path: &str, data: Value, status: u16) -> Value {
        let headers = format!("Host: {0}\r\nOrigin: http://{0}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json", self.addr);
        let body = if method == "GET" {
            String::new()
        } else {
            data.to_string()
        };
        let result: Value =
            serde_json::from_str(&self.send(method, path, &headers, &body, status)).unwrap();
        if status != 200 {
            assert!(result["error"].is_string());
        }
        result
    }

    fn state(&self) -> Value {
        self.api("GET", "/api/state", Value::Null, 200)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if let Ok(mut socket) = TcpStream::connect(self.addr) {
                let _ = write!(
                    socket,
                    "POST /api/quit HTTP/1.1\r\nAuthorization: Bearer {}\r\nHost: {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{{}}",
                    fs::read_to_string(self.dir.join("test.db.token")).unwrap(), self.addr
                );
            }
            let _ = worker.join();
        }
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

#[test]
fn embedded_pages_assets_and_controls() {
    let server = Server::new();
    let expected_routes = [
        ("/", "text/html; charset=utf-8", true),
        ("/compact", "text/html; charset=utf-8", true),
        ("/login", "text/html; charset=utf-8", true),
        ("/phone", "text/html; charset=utf-8", true),
        ("/favicon.ico", "image/svg+xml", false),
        ("/assets/themes.css", "text/css; charset=utf-8", false),
        ("/assets/app.css", "text/css; charset=utf-8", false),
        ("/assets/app.js", "text/javascript; charset=utf-8", false),
        ("/assets/ui.js", "text/javascript; charset=utf-8", false),
        (
            "/assets/compact.js",
            "text/javascript; charset=utf-8",
            false,
        ),
        ("/assets/phone.js", "text/javascript; charset=utf-8", false),
    ];
    let manifest_routes: Vec<_> = switcher_web::ASSETS
        .iter()
        .map(|s| (s.route, s.mime, s.is_html_page))
        .collect();
    assert_eq!(manifest_routes, expected_routes);
    assert!(server.get("/favicon.ico", 200).starts_with("<svg"));
    let mut pages = HashMap::new();
    for (route, expected_mime, _) in expected_routes {
        if route == "/favicon.ico" {
            continue;
        }
        let (mime, _) = switcher_web::get(route).unwrap();
        assert_eq!(mime, expected_mime);
        let body = server.get(route, 200);
        assert!(!body.is_empty());
        for external in [
            "http:",
            "https:",
            "src=\"//",
            "href=\"//",
            "@import",
            "url(//",
        ] {
            assert!(!body.contains(external), "{route} contains {external}");
        }
        pages.insert(route, body);
    }
    for (path, _, is_html) in expected_routes {
        if !is_html {
            continue;
        }
        let html = pages[path].to_ascii_lowercase();
        assert!(!html.contains("<style"));
        for element in html.split('<').skip(1) {
            let (tag, content) = element.split_once('>').unwrap();
            if tag.starts_with("script") {
                assert!(
                    tag.contains(" src=\"/assets/") && content.trim().is_empty(),
                    "{path} has inline script"
                );
            }
            for (index, _) in tag.match_indices('=') {
                let key = tag[..index].split_whitespace().next_back().unwrap();
                assert!(
                    key != "style" && !key.starts_with("on"),
                    "{path} contains {key}"
                );
            }
        }
    }
    let phone = &pages["/phone"];
    for tab in ["accounts", "usage", "limits", "load"] {
        assert!(phone.contains(&format!("id=\"{tab}\" role=\"tabpanel\"")));
        assert!(phone.contains(&format!("role=\"tab\" id=\"tab-{tab}\"")));
        assert!(phone.contains(&format!("aria-controls=\"{tab}\"")));
    }
    for required in [
        "/assets/phone.js",
        "device-token",
        "request-access",
        "reserve",
        "end-date",
        "confirm",
    ] {
        assert!(phone.contains(required));
    }
    for forbidden in [
        "setup",
        "enroll",
        "sign in",
        "login",
        "security",
        "settings",
        "quit",
        "sharing",
        "remote",
        "host-access",
        "phone-access",
        "add-account",
        "auth/",
        "admin",
        "href=\"/\"",
    ] {
        assert!(
            !phone.to_ascii_lowercase().contains(forbidden),
            "{forbidden}"
        );
    }
    for forbidden in [
        "/api/auth",
        "/api/remote",
        "/api/phone/approve",
        "/api/phone/deny",
        "/api/settings",
        "/api/quit",
        "/api/login",
        "/api/cli-setup",
    ] {
        assert!(!pages["/assets/phone.js"].contains(forbidden));
    }
    let dashboard = &pages["/"];
    assert!(dashboard.contains("role=\"tablist\""));
    for tab in ["accounts", "usage", "insights", "load"] {
        assert!(dashboard.contains(&format!("id=\"{tab}\" role=\"tabpanel\"")));
        assert!(dashboard.contains(&format!("role=\"tab\" id=\"tab-{tab}\"")));
        assert!(dashboard.contains(&format!("aria-controls=\"{tab}\"")));
    }
    for key in EXPECTED_BOOLEAN_SETTINGS {
        assert!(dashboard.contains(&format!("name=\"{key}\"")));
    }
    for theme in ["graphite", "tide", "ember"] {
        assert!(dashboard.contains(&format!("value=\"{theme}\"")));
    }
    for slot in 1..=8 {
        assert!(dashboard.contains(&format!("value=\"custom{slot}\"")));
    }
    for page in [dashboard, &pages["/compact"]] {
        for id in ["refresh", "groups", "quit", "confirm"] {
            assert!(page.contains(&format!("id=\"{id}\"")));
        }
    }
    for duration in ["indefinite", "30m", "1h", "2h", "4h"] {
        assert!(dashboard.contains(&format!("value=\"{duration}\"")));
    }
    for action in ["approve", "deny"] {
        assert!(dashboard.contains(&format!("data-action=\"{action}\"")));
    }
    assert!(dashboard.contains("href=\"/phone\""));
    assert!(pages["/login"].contains("value=\"password\""));
    assert!(pages["/login"].contains("value=\"token\""));
    assert!(pages["/compact"].contains("Full dashboard"));
    assert!(pages["/login"].contains("id=\"unlock\""));
    for page in [dashboard, &pages["/login"]] {
        for id in [
            "enrollment",
            "provider",
            "email",
            "key",
            "cancel-login",
            "finish",
        ] {
            assert!(page.contains(&format!("id=\"{id}\"")));
        }
    }
    for id in [
        "settings",
        "skill",
        "autostart",
        "awake",
        "awake-duration",
        "awake-battery",
        "awake-display",
        "awake-lid",
        "pin-scope",
        "pin-account",
        "pin-conversation",
        "pins",
        "claude-sync",
        "pairing",
        "pairing-code",
        "tailnet",
        "connect",
        "host-address",
        "host-code",
        "host-name",
        "disconnect",
        "use-host",
        "health-check",
        "devices",
        "phone-devices",
        "phone-decision",
        "security",
        "set-password",
        "disable-password",
        "rotate-device-token",
        "update",
        "reserve",
        "end-date",
    ] {
        assert!(dashboard.contains(&format!("id=\"{id}\"")));
    }
}

#[test]
fn rejects_cross_origin_bad_framing_and_unknown_routes() {
    let server = Server::new();
    let host = format!("Host: {}", server.addr);
    for path in [
        "/unknown",
        "/assets/../Cargo.toml",
        "/assets/%2e%2e/Cargo.toml",
        "/api/missing",
    ] {
        server.get(path, 404);
    }
    for path in ["/", "/assets/app.js", "/api/state"] {
        server.send("GET", path, "Host: other.invalid", "", 403);
        server.send(
            "GET",
            path,
            &format!("{host}\r\nSec-Fetch-Site: cross-site"),
            "",
            403,
        );
        server.send("GET", path, &format!("{host}\r\nOrigin: null"), "", 403);
    }
    let json = format!("{host}\r\nContent-Type: application/json");
    for method in ["POST", "DELETE", "PATCH"] {
        for header in [
            "Origin: http://other.invalid",
            "Origin: http://127.0.0.1:1",
            "Sec-Fetch-Site: same-site",
            "Sec-Fetch-Site: cross-site",
        ] {
            server.send(
                method,
                "/api/quit",
                &format!("{json}\r\n{header}"),
                "{}",
                403,
            );
        }
    }
    server.send("POST", "/api/quit", &host, "", 403);
    server.send("POST", "/api/quit", &json, "{", 400);
    for field in [
        "host: invalid",
        "Content-Length: 0",
        "Transfer-Encoding: chunked",
    ] {
        server.send("POST", "/api/quit", &format!("{json}\r\n{field}"), "", 400);
    }
    server.send(
        "GET",
        "/",
        &format!("Host: localhost:{}", server.addr.port()),
        "",
        200,
    );
    assert_eq!(server.state()["accounts"], json!([]));
}

#[test]
fn accounts_settings_and_provider_order_survive_http_edits() {
    let mut server = Server::new();
    let account = server.api(
        "POST",
        "/api/accounts",
        json!({
            "key":"synthetic-only","provider":"opencode","email":"example@local.invalid"
        }),
        200,
    );
    assert!(!account.to_string().contains("synthetic-only"));
    assert!(account.get("usage").is_some_and(Value::is_null));
    let path = format!("/api/accounts/{}", account["id"].as_str().unwrap());
    let activate = format!("{path}/activate");
    server.api("POST", &activate, json!({}), 200);
    fn future_policy_end_date(years_ahead: u64) -> String {
        const UNIX_EPOCH_YEAR: u64 = 1970;
        const SECONDS_PER_JULIAN_YEAR: u64 = 31_557_600;
        let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let year = UNIX_EPOCH_YEAR + years_ahead + elapsed.as_secs() / SECONDS_PER_JULIAN_YEAR;
        format!("{year}-12-31")
    }
    let end = future_policy_end_date(2);
    server.api(
        "PATCH",
        &path,
        json!({"reserve_limit":37, "end_date":end,"auto_use_fable":true,"auto_use_override":false}),
        200,
    );
    let mut patch = json!({});
    for key in EXPECTED_BOOLEAN_SETTINGS {
        patch[key] = json!(true);
    }
    assert_eq!(
        server.api("PATCH", "/api/settings", patch.clone(), 200),
        patch
    );
    server.api("POST", "/api/providers/opencode/hide", json!({}), 200);
    server.api(
        "PATCH",
        "/api/providers/order",
        json!({"order":["opencode","gemini"]}),
        200,
    );
    let state = server.state();
    let selected = &state["accounts"][0];
    assert_eq!(selected["id"], account["id"]);
    assert_eq!(selected["active"], true);
    assert_eq!(selected["hand_picked"], true);
    assert_eq!(selected["reserve"], 37);
    assert_eq!(selected["end_date"], end);
    assert_eq!(selected["auto_use_fable"], true);
    assert_eq!(selected["auto_use_override"], false);
    assert_eq!(state["settings"], patch);
    assert_eq!(state["providers"][0]["hidden"], true);
    assert_eq!(state["providers"][0]["id"], "opencode");
    assert_eq!(state["providers"][1]["id"], "gemini");
    assert_eq!(state["providers"][1]["sort_order"], 1);
    server.api("PATCH", &path, json!({"reserve":96}), 400);
    server.api("PATCH", &path, json!({"end_date":"2000-01-01"}), 400);
    server.api("PATCH", "/api/settings", json!({"unknown":true}), 400);
    server.api("POST", &format!("{path}/use-reset"), json!({}), 400);
    assert_eq!(server.state(), state);
    server.api("POST", "/api/providers/opencode/show", json!({}), 200);
    server.api("PATCH", &path, json!({"reserve":0,"end_date":""}), 200);
    let inactive = format!("{path}/inactive");
    server.api("POST", &inactive, json!({"inactive":true}), 200);
    server.api("POST", &activate, json!({}), 409);
    let state = server.state();
    assert_eq!(state["accounts"][0]["inactive"], true);
    assert_eq!(state["accounts"][0]["active"], false);
    assert_eq!(state["accounts"][0]["reserve"], 0);
    assert_eq!(state["accounts"][0]["end_date"], "");
    assert_eq!(state["providers"][0]["hidden"], false);
    server.api("POST", &inactive, json!({"inactive":false}), 200);
    server.api("DELETE", &path, json!({}), 200);
    assert_eq!(server.state()["accounts"], json!([]));
    assert_eq!(
        server.api("POST", "/api/quit", json!({}), 200)["status"],
        "stopping"
    );
    server.worker.take().unwrap().join().unwrap();
    assert!(TcpStream::connect(server.addr).is_err());
}

#[test]
fn pending_cancel_finish_import_and_stale_reauthentication() {
    let server = Server::new();
    let start = |body| server.api("POST", "/api/login", body, 200);
    let login = start(json!({"provider":"grok"}));
    let path = format!("/api/login/{}", login["state"].as_str().unwrap());
    assert_eq!(
        server.api("GET", &path, Value::Null, 200)["status"],
        "pending"
    );
    assert_eq!(
        server.api("DELETE", &path, json!({}), 200)["status"],
        "cancelled"
    );
    server.api("POST", &format!("{path}/finish"), json!({}), 409);
    assert_eq!(server.state()["accounts"], json!([]));
    let fresh = start(json!({"provider":"codex"}));
    let codex_done = start(json!({"state":fresh["state"],"action":"finish"}));
    assert_eq!(codex_done["status"], "completed");
    let account = server.api(
        "POST",
        "/api/login/import",
        json!({"provider":"claude"}),
        200,
    );
    let path = format!("/api/accounts/{}", account["id"].as_str().unwrap());
    server.api("PATCH", &path, json!({"reserve":30}), 200);
    let reauth = json!({"provider":"claude","account_id":account["id"]});
    let valid = start(reauth.clone());
    assert_eq!(
        start(json!({"state":valid["state"],"action":"finish"}))["account_id"],
        account["id"]
    );
    assert_eq!(server.api("GET", &path, Value::Null, 200)["reserve"], 30);
    let stale = start(reauth);
    server.api("DELETE", &path, json!({}), 200);
    server.api(
        "POST",
        "/api/login",
        json!({"state":stale["state"],"action":"finish"}),
        409,
    );
    server.get(&path, 404);
    let remaining = server.state()["accounts"].as_array().unwrap().clone();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], codex_done["account_id"]);
}

#[test]
fn skill_install_inspect_preserve_edits_and_remove() {
    let server = Server::new();
    let dir = server.dir.join("test skill");
    let path = format!(
        "/api/agent-skill?dir={}",
        switcher_control::component(dir.to_str().unwrap())
    );
    let manage = |action, status| {
        server.api(
            "POST",
            "/api/agent-skill",
            json!({"action":action,"dir":dir}),
            status,
        )
    };
    let file = dir.join("SKILL.md");
    let (_, index) = switcher_web::get("/").unwrap();
    for tab in include_str!("../../../docs/inventory.tsv")
        .lines()
        .filter_map(|line| line.strip_prefix("tab\t"))
        .map(|line| line.split('\t').next().unwrap())
    {
        assert!(
            index.contains(&format!("aria-controls=\"{tab}\"")),
            "missing dashboard tab {tab}"
        );
    }
    assert_eq!(manage("install", 200)["installed"], true);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        include_str!("../../../skill/SKILL.md")
    );
    assert_eq!(
        server.api("GET", &path, Value::Null, 200)["installed"],
        true
    );
    assert_eq!(manage("remove", 200)["installed"], false);
    assert!(!file.exists());
    manage("install", 200);
    fs::write(&file, "user edits").unwrap();
    manage("remove", 409);
    assert_eq!(fs::read_to_string(file).unwrap(), "user edits");
}
mod browser;
