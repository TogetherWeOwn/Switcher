//! Optional local browser exercise. ChromeDriver and Chrome must match.
use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

struct Browser {
    driver: Child,
    addr: SocketAddr,
    session: String,
}

impl Browser {
    fn open() -> Self {
        let mut driver = Command::new("chromedriver")
            .arg("--port=0")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start chromedriver");
        let port = BufReader::new(driver.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|s| {
                s.strip_prefix("ChromeDriver was started successfully on port ")
                    .and_then(|port| port.trim_end_matches('.').parse::<u16>().ok())
            })
            .expect("driver port");
        let mut browser = Self {
            driver,
            addr: ([127, 0, 0, 1], port).into(),
            session: String::new(),
        };
        let result = browser.post(
            "/session",
            json!({"capabilities":{"alwaysMatch":{
                "goog:loggingPrefs":{"browser":"ALL"},
                "goog:chromeOptions":{"args":[
                    "--headless", "--disable-background-networking", "--disable-sync",
                    "--disable-component-update", "--disable-dev-shm-usage",
                    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1"
                ]}
            }}}),
        );
        browser.session = format!("/session/{}", result["sessionId"].as_str().unwrap());
        browser
    }

    fn post(&self, path: &str, data: Value) -> Value {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(40)))
            .unwrap();
        let data = data.to_string();
        write!(stream, "POST {}{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
               self.session, self.addr, data.len()).unwrap();
        let mut stream = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut headers).unwrap(), 0);
        }
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_lowercase()
                    .strip_prefix("content-length:")?
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or_else(|| panic!("{headers}"));
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        let mut json: Value = serde_json::from_slice(&body).unwrap();
        assert!(headers.starts_with("HTTP/1.1 200"), "{json}");
        json["value"].take()
    }

    fn exercise(&self, page: &str) {
        let result = self.post(
            "/execute/async",
            json!({"script":include_str!("behavior.js"),"args":[]}),
        );
        assert_eq!(result, "ok", "{page}");
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if !self.session.is_empty() {
            if let Ok(mut stream) = TcpStream::connect(self.addr) {
                let _ = write!(
                    stream,
                    "DELETE {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                    self.session, self.addr
                );
            }
        }
        let _ = self.driver.kill();
        let _ = self.driver.wait();
    }
}

#[test]
#[ignore = "requires matching Chrome and chromedriver on PATH"]
fn browser_controls_and_stale_replies() {
    let server = Server::new();
    let browser = Browser::open();
    browser.post(
        "/url",
        json!({"url":format!("http://{}/login",server.addr)}),
    );
    browser.exercise("locked login");
    browser.post("/execute/sync",json!({"script":"document.getElementById('password').value=arguments[0];document.getElementById('unlock').requestSubmit();","args":[fs::read_to_string(server.dir.join("test.db.token")).unwrap()]}));
    let mut redirected = false;
    for _ in 0..100 {
        if browser.post(
            "/execute/sync",
            json!({"script":"return location.pathname","args":[]}),
        ) == "/"
        {
            redirected = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(redirected, "unlock form did not redirect from /login to /");
    for path in ["/", "/?pins", "/compact", "/login", "/phone"] {
        if path == "/phone" {
            browser.post("/window/rect", json!({"width":390,"height":800}));
            // Start the phone exercise with a fresh console log.
            browser.post("/se/log", json!({"type":"browser"}));
        }
        browser.post(
            "/url",
            json!({"url":format!("http://{}{path}",server.addr)}),
        );
        browser.exercise(path);
        if path == "/phone" {
            let phone = server.api("GET", "/api/phone", Value::Null, 200);
            let request = phone["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|device| device["state"] == "pending")
                .unwrap();
            server.api(
                "POST",
                "/api/phone/approve",
                json!({"id":request["id"]}),
                200,
            );
            browser.exercise("approved phone");
            let log = browser.post("/se/log", json!({"type":"browser"}));
            for entry in log.as_array().unwrap() {
                assert_ne!(entry["level"], "SEVERE", "phone console error: {entry}");
            }
        }
    }
    assert_eq!(server.state()["accounts"].as_array().unwrap().len(), 2);
}
