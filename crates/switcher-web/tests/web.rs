use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use switcher_control::{serve, LocalToken, Service};
use switcher_core::{StateStore, BOOLEAN_SETTINGS};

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
            serve(
                listener,
                Service::new(StateStore::open(path).unwrap()),
                token,
            )
            .unwrap();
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
        let request = format!(
            "{method} {path} HTTP/1.1\r\n{headers}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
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
        let fields: HashMap<_, _> = lines.map(|line| line.split_once(": ").unwrap()).collect();
        assert_eq!(fields["Content-Length"], body.len().to_string());
        assert_eq!(fields["X-Content-Type-Options"], "nosniff");
        assert_eq!(fields["X-Frame-Options"], "DENY");
        assert_eq!(fields["Referrer-Policy"], "no-referrer");
        assert_eq!(fields["Cache-Control"], "no-store");
        assert_eq!(
            fields["Content-Security-Policy"],
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
        );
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
        assert_eq!(fields["Content-Type"], mime);
        body.to_owned()
    }

    fn get(&self, path: &str, status: u16) -> String {
        self.send("GET", path, &format!("Host: {}", self.addr), "", status)
    }

    fn api(&self, method: &str, path: &str, data: Value, status: u16) -> Value {
        let headers = format!(
            "Host: {0}\r\nOrigin: http://{0}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json",
            self.addr
        );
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
                    fs::read_to_string(self.dir.join("test.db.token")).unwrap(),
                    self.addr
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
    assert!(server.get("/favicon.ico", 200).starts_with("<svg"));
    for path in [
        "/unknown",
        "/assets/../Cargo.toml",
        "/assets/%2e%2e/Cargo.toml",
    ] {
        server.get(path, 404);
    }
    let mut pages = HashMap::new();
    for path in [
        "/",
        "/login",
        "/compact",
        "/phone",
        "/assets/phone.js",
        "/assets/app.css",
        "/assets/themes.css",
        "/assets/app.js",
        "/assets/compact.js",
    ] {
        let body = server.get(path, 200);
        assert!(!body.is_empty());
        for ext in [
            "http:",
            "https:",
            "src=\"//",
            "href=\"//",
            "@import",
            "url(//",
        ] {
            assert!(!body.contains(ext), "{path} contains {ext}");
        }
        pages.insert(path, body);
    }
    for path in ["/", "/compact", "/login", "/phone"] {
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
    for req in [
        "/assets/phone.js",
        "device-token",
        "request-access",
        "reserve",
        "end-date",
        "confirm",
    ] {
        assert!(phone.contains(req));
    }
    for bad in [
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
        assert!(!phone.to_ascii_lowercase().contains(bad), "{bad}");
    }
    for bad in [
        "/api/auth",
        "/api/remote",
        "/api/phone/approve",
        "/api/phone/deny",
        "/api/settings",
        "/api/quit",
        "/api/login",
        "/api/cli-setup",
    ] {
        assert!(!pages["/assets/phone.js"].contains(bad));
    }
    let dashboard = &pages["/"];
    assert!(dashboard.contains("role=\"tablist\""));
    for tab in ["accounts", "usage", "insights", "load"] {
        assert!(dashboard.contains(&format!("id=\"{tab}\" role=\"tabpanel\"")));
        assert!(dashboard.contains(&format!("role=\"tab\" id=\"tab-{tab}\"")));
        assert!(dashboard.contains(&format!("aria-controls=\"{tab}\"")));
    }
    for key in BOOLEAN_SETTINGS {
        assert!(dashboard.contains(&format!("name=\"{key}\"")));
    }
    for theme in ["graphite", "tide", "ember", "custom1", "custom8"] {
        assert!(dashboard.contains(&format!("value=\"{theme}\"")));
    }
    for id in [
        "refresh",
        "groups",
        "quit",
        "confirm",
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
    assert!(pages["/login"].contains("id=\"unlock\""));
    assert!(pages["/compact"].contains("Full dashboard"));
}

mod browser;
