//! Expect tests for stable, user-visible `switcher-web` contracts: asset manifest,
//! canonical HTTP security headers, and per-page semantic control inventory.
use expect_test::expect;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use switcher_control::{serve, LocalToken, Service};
use switcher_core::StateStore;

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
            "switcher-web-expect-{}-{}",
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

    fn raw_request(&self, method: &str, path: &str, auth: bool) -> (u16, BTreeMap<String, String>) {
        let mut socket = TcpStream::connect(self.addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let auth_hdr = if auth {
            format!(
                "Authorization: Bearer {}\r\n",
                fs::read_to_string(self.dir.join("test.db.token")).unwrap()
            )
        } else {
            String::new()
        };
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n{auth_hdr}Content-Length: 0\r\n\r\n",
            self.addr
        )
        .unwrap();
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        let status: u16 = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut headers = BTreeMap::new();
        for line in lines {
            let (k, v) = line.split_once(':').unwrap();
            let key = k.trim().to_ascii_lowercase();
            let val = if key == "content-length" {
                assert_eq!(v.trim(), body.len().to_string());
                "<len>".to_owned()
            } else if key == "content-security-policy" {
                let mut directives: Vec<&str> = v
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                directives.sort_unstable();
                directives.join("; ")
            } else {
                v.trim().to_owned()
            };
            headers.insert(key, val);
        }
        (status, headers)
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
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn expect_web_asset_manifest() {
    let mut lines = Vec::new();
    for spec in switcher_web::ASSETS {
        let (mime, body) = switcher_web::get(spec.route).unwrap();
        assert_eq!(mime, spec.mime);
        assert!(!body.is_empty());
        lines.push(format!(
            "{} | {} | file={} | html={}",
            spec.route,
            spec.mime,
            spec.asset_file.unwrap_or("<inline>"),
            spec.is_html_page
        ));
    }
    let actual = format!("{}\n", lines.join("\n"));
    expect![[r#"
        / | text/html; charset=utf-8 | file=index.html | html=true
        /compact | text/html; charset=utf-8 | file=compact.html | html=true
        /login | text/html; charset=utf-8 | file=login.html | html=true
        /phone | text/html; charset=utf-8 | file=phone.html | html=true
        /favicon.ico | image/svg+xml | file=<inline> | html=false
        /assets/themes.css | text/css; charset=utf-8 | file=themes.css | html=false
        /assets/app.css | text/css; charset=utf-8 | file=app.css | html=false
        /assets/app.js | text/javascript; charset=utf-8 | file=app.js | html=false
        /assets/compact.js | text/javascript; charset=utf-8 | file=compact.js | html=false
        /assets/phone.js | text/javascript; charset=utf-8 | file=phone.js | html=false
    "#]]
    .assert_eq(&actual);
}

#[test]
fn expect_canonical_http_security_headers() {
    let server = Server::new();
    let mut blocks = Vec::new();
    for (label, path, auth) in [
        ("GET /", "/", false),
        ("GET /assets/app.js", "/assets/app.js", false),
        ("GET /assets/app.css", "/assets/app.css", false),
        ("GET /api/state (200)", "/api/state", true),
        ("GET /api/state (401)", "/api/state", false),
        ("GET /missing (404)", "/missing", true),
    ] {
        let (status, headers) = server.raw_request("GET", path, auth);
        let mut block = format!("{label} -> {status}\n");
        for (k, v) in headers {
            block.push_str(&format!("  {k}: {v}\n"));
        }
        blocks.push(block);
    }
    let actual = blocks.join("\n");
    expect![[r#"
        GET / -> 200
          cache-control: no-store
          connection: close
          content-length: <len>
          content-security-policy: base-uri 'none'; connect-src 'self'; default-src 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self'
          content-type: text/html; charset=utf-8
          referrer-policy: no-referrer
          x-content-type-options: nosniff
          x-frame-options: DENY

        GET /assets/app.js -> 200
          cache-control: no-store
          connection: close
          content-length: <len>
          content-security-policy: base-uri 'none'; connect-src 'self'; default-src 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self'
          content-type: text/javascript; charset=utf-8
          referrer-policy: no-referrer
          x-content-type-options: nosniff
          x-frame-options: DENY

        GET /assets/app.css -> 200
          cache-control: no-store
          connection: close
          content-length: <len>
          content-security-policy: base-uri 'none'; connect-src 'self'; default-src 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self'
          content-type: text/css; charset=utf-8
          referrer-policy: no-referrer
          x-content-type-options: nosniff
          x-frame-options: DENY

        GET /api/state (200) -> 200
          cache-control: no-store
          connection: close
          content-length: <len>
          content-security-policy: base-uri 'none'; connect-src 'self'; default-src 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self'
          content-type: application/json
          referrer-policy: no-referrer
          x-content-type-options: nosniff
          x-frame-options: DENY

        GET /api/state (401) -> 401
          cache-control: no-store
          connection: close
          content-length: <len>
          content-security-policy: base-uri 'none'; connect-src 'self'; default-src 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self'
          content-type: application/json
          referrer-policy: no-referrer
          www-authenticate: Bearer
          x-content-type-options: nosniff
          x-frame-options: DENY

        GET /missing (404) -> 404
          cache-control: no-store
          connection: close
          content-length: <len>
          content-security-policy: base-uri 'none'; connect-src 'self'; default-src 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self'
          content-type: application/json
          referrer-policy: no-referrer
          x-content-type-options: nosniff
          x-frame-options: DENY
    "#]].assert_eq(&actual);
}

fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    Some(&rest[..rest.find('"')?])
}

#[test]
fn expect_page_semantic_tabs_and_forms() {
    let mut out = String::new();
    for route in ["/", "/compact", "/login", "/phone"] {
        let (_, html) = switcher_web::get(route).unwrap();
        let mut tabs = Vec::new();
        let mut forms = Vec::new();
        let mut scripts = Vec::new();
        for piece in html.split('<').skip(1) {
            let Some((tag, _)) = piece.split_once('>') else {
                continue;
            };
            if tag.starts_with("button") && extract_attr(tag, "role") == Some("tab") {
                if let Some(ctrl) = extract_attr(tag, "aria-controls") {
                    tabs.push(ctrl.to_owned());
                }
            } else if tag.starts_with("form") {
                if let Some(id) = extract_attr(tag, "id") {
                    forms.push(id.to_owned());
                }
            } else if tag.starts_with("script") {
                if let Some(src) = extract_attr(tag, "src") {
                    scripts.push(src.to_owned());
                }
            }
        }
        out.push_str(&format!(
            "{route}\n  tabs: [{}]\n  forms: [{}]\n  scripts: [{}]\n",
            tabs.join(", "),
            forms.join(", "),
            scripts.join(", "),
        ));
    }
    expect![[r#"
        /
          tabs: [accounts, usage, insights, load]
          forms: [edit, enrollment, skill, power, pin, claude-sync, connect, set-password]
          scripts: [/assets/app.js]
        /compact
          tabs: []
          forms: []
          scripts: [/assets/compact.js]
        /login
          tabs: []
          forms: [unlock, enrollment]
          scripts: [/assets/app.js]
        /phone
          tabs: [accounts, usage, limits, load]
          forms: [device, edit]
          scripts: [/assets/phone.js]
    "#]]
    .assert_eq(&out);
}
