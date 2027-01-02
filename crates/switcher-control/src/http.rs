use super::*;
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};
use switcher_core::fs_util::{random_bytes, random_hex, StagedFile};

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HEADERS: u64 = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_RESPONSE: u64 = 16 * 1024 * 1024;
const TOKEN_LENGTH: usize = 64;

pub struct LocalToken(String);

impl LocalToken {
    /// Load the existing management token or publish a complete private file.
    pub fn load_or_create(db: &Path) -> io::Result<Self> {
        let path = db.with_added_extension("token");
        match Self::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            other => return other,
        }
        let value = random_hex::<32>()?;
        let staged = StagedFile::write(
            path.parent().unwrap_or(Path::new(".")),
            value.as_bytes(),
            0o600,
        )?;
        match staged.link(&path) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        Self::read(&path)
    }

    fn read(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        // SAFETY: geteuid has no arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o7777 != 0o600 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "management token must be a regular file owned by the current user with mode 0600",
            ));
        }
        let mut token = String::new();
        file.take(TOKEN_LENGTH as u64 + 1)
            .read_to_string(&mut token)?;
        if token.len() != TOKEN_LENGTH || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid management token",
            ));
        }
        Ok(Self(token))
    }
}

pub fn component(text: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            encoded.push(b as char)
        } else {
            write!(encoded, "%{b:02X}").unwrap()
        }
    }
    encoded
}

pub(super) fn decode(text: &str) -> Result<String> {
    let mut bytes = text.bytes();
    let mut output = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut hex = || {
                bytes
                    .next()
                    .and_then(|b| (b as char).to_digit(16))
                    .ok_or("invalid URL escape")
            };
            output.push((hex()? * 16 + hex()?) as u8);
        } else {
            output.push(b)
        }
    }
    String::from_utf8(output).map_err(|_| "invalid URL".into())
}

fn check_address(addr: SocketAddr) -> io::Result<()> {
    if !addr.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected loopback address",
        ));
    }
    Ok(())
}

fn socket_options(socket: &TcpStream) -> io::Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))
}

struct BrowserSession {
    digest: [u8; 32],
    host: String,
    expires: Instant,
}
type Response = (&'static str, String);
fn json_response(value: Value) -> Response {
    ("application/json", value.to_string())
}

const PASSWORD: &str = "auth.password_hash";

fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .fold(0u8, |diff, (x, y)| diff | std::hint::black_box(x ^ y))
            == 0
}

fn hash_password(password: &str) -> Result<String> {
    let bytes = random_bytes(16)?;
    let salt =
        SaltString::encode_b64(&bytes).map_err(|_| Error::new(500, "password salt failed"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| Error::new(500, "password hashing failed"))
}

fn verify(stored: &str, value: &Value) -> Result<()> {
    let Some(candidate) = value.as_str() else {
        return Err(Error::new(403, "invalid password"));
    };
    let parsed = PasswordHash::new(stored).map_err(|_| Error::new(403, "invalid password"))?;
    Argon2::default()
        .verify_password(candidate.as_bytes(), &parsed)
        .map_err(|_| Error::new(403, "invalid password"))
}

struct Auth {
    token: [u8; 32],
    sessions: VecDeque<BrowserSession>,
    password: String,
}

impl Auth {
    fn authorized(&mut self, host: &str, digest: &[u8; 32]) -> bool {
        self.sessions.retain(|s| s.expires > Instant::now());
        equal(&self.token, digest)
            || self
                .sessions
                .iter()
                .any(|s| s.host == host && equal(&s.digest, digest))
    }
}

struct Server {
    service: Arc<Mutex<Service>>,
    auth: Mutex<Auth>,
    quit: Arc<AtomicBool>,
}

impl Server {
    fn authenticate(
        &self,
        method: &str,
        target: &str,
        host: &str,
        digest: &[u8; 32],
        body: &Value,
    ) -> Result<Response> {
        let mut auth = self.auth.lock().unwrap();
        let local = equal(&auth.token, digest);
        let login = method == "POST" && target == "/api/auth/login";
        if !login && !auth.authorized(host, digest) {
            return Err(unauthorized());
        }
        let stored = auth.password.clone();
        let enabled = !stored.is_empty();
        match (method, target) {
            ("POST", "/api/auth/login") => {
                if !local {
                    if !enabled {
                        return Err(unauthorized());
                    }
                    drop(auth);
                    verify(&stored, &body["password"])?;
                    auth = self.auth.lock().unwrap();
                    if stored != auth.password {
                        return Err(unauthorized());
                    }
                }
                let session = random_hex::<32>()?;
                if auth.sessions.len() >= 32 {
                    auth.sessions.pop_front();
                }
                auth.sessions.push_back(BrowserSession {
                    host: host.to_owned(),
                    digest: Sha256::digest(&session).into(),
                    expires: Instant::now() + Duration::from_secs(8 * 3600),
                });
                Ok(json_response(json!({"session":session})))
            }
            ("POST", "/api/auth/logout") => {
                auth.sessions.retain(|s| s.digest != *digest);
                Ok(json_response(json!({"locked":true})))
            }
            ("DELETE", "/api/auth/sessions") => {
                auth.sessions.clear();
                Ok(json_response(json!({"revoked":true})))
            }
            ("POST", "/api/auth/password" | "/api/auth/disable") => {
                let disable = target.ends_with("/disable");
                if disable {
                    confirmed(body)?;
                }
                drop(auth);
                if enabled {
                    verify(&stored, &body["current_password"])?;
                }
                let hash = if disable {
                    String::new()
                } else {
                    let password = body
                        .get("new_password")
                        .or_else(|| body.get("password"))
                        .and_then(Value::as_str)
                        .filter(|s| s.chars().count() >= 8 && !s.trim().is_empty())
                        .ok_or("new_password must contain at least 8 characters")?;
                    hash_password(password)?
                };
                auth = self.auth.lock().unwrap();
                if stored != auth.password || !auth.authorized(host, digest) {
                    return Err(unauthorized());
                }
                self.service
                    .lock()
                    .unwrap()
                    .store
                    .set_setting(PASSWORD, &hash)?;
                auth.password = hash;
                auth.sessions.retain(|s| s.digest == *digest);
                Ok(json_response(json!({"password_enabled":!disable})))
            }
            ("POST", "/api/auth/rotate-device-token") => {
                confirmed(body)?;
                let path = self
                    .service
                    .lock()
                    .unwrap()
                    .store
                    .path()
                    .with_added_extension("token");
                let fresh = random_hex::<32>()?;
                StagedFile::write(path.parent().unwrap(), fresh.as_bytes(), 0o600)?
                    .replace(&path)?;
                auth.token = Sha256::digest(fresh).into();
                auth.sessions.clear();
                Ok(json_response(json!({"rotated":true})))
            }
            _ => Err(missing()),
        }
    }
}

fn unauthorized() -> Error {
    Error::new(401, "management authentication required")
}

struct RequestDeadlineReader<'a> {
    socket: &'a TcpStream,
    deadline: Instant,
}

impl Read for RequestDeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.socket.set_read_timeout(Some(left))?;
        self.socket.read(buf)
    }
}

fn parse_headers<'a>(
    lines: impl Iterator<Item = &'a str>,
    strict_unique: bool,
) -> std::result::Result<HashMap<String, &'a str>, &'static str> {
    let mut fields = HashMap::new();
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("invalid header")?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.contains(['\n', '\r', '\0'])
        {
            return Err("invalid header");
        }
        let lower = key.to_ascii_lowercase();
        let unique = strict_unique
            || matches!(
                lower.as_str(),
                "content-length"
                    | "transfer-encoding"
                    | "content-type"
                    | "host"
                    | "location"
                    | "authorization"
            );
        if fields.insert(lower, value.trim()).is_some() && unique {
            return Err("duplicate header");
        }
    }
    if fields.contains_key("transfer-encoding") {
        return Err("unsupported transfer encoding");
    }
    Ok(fields)
}

struct RequestAuth<'a> {
    host: &'a str,
    digest: [u8; 32],
    method: &'a str,
    target: &'a str,
    has_origin: bool,
    json: bool,
    phone: bool,
    login: bool,
    phone_access: bool,
    has_bearer: bool,
}

impl RequestAuth<'_> {
    fn preflight(&self, auth: &mut Auth) -> Result<Option<Response>> {
        let authorized = auth.authorized(self.host, &self.digest);
        if self.method == "GET" && self.target == "/api/auth/status" {
            return Ok(Some(json_response(
                json!({"locked":!authorized,"password_enabled":!auth.password.is_empty()}),
            )));
        }
        if !authorized
            && !self.login
            && !(self.phone_access && self.has_origin && self.json)
            && !(self.phone && self.has_bearer)
        {
            return Err(unauthorized());
        }
        Ok(None)
    }

    fn verify_before_dispatch(&self, auth: &mut Auth, body: &Value) -> Result<bool> {
        let authorized = auth.authorized(self.host, &self.digest);
        if !authorized && !self.phone && !(self.phone_access && body["request"] == true) {
            return Err(unauthorized());
        }
        Ok(authorized)
    }
}

fn receive(socket: &TcpStream, server: &Server) -> Result<Response> {
    let addr = socket.local_addr()?;
    let mut reader = BufReader::new(RequestDeadlineReader {
        socket,
        deadline: Instant::now() + TIMEOUT,
    });
    let mut headers = String::new();
    let mut limited = reader.by_ref().take(MAX_HEADERS);
    loop {
        if limited
            .read_line(&mut headers)
            .map_err(|_| "invalid HTTP header")?
            == 0
        {
            return Err("incomplete or oversized HTTP headers".into());
        }
        if headers.ends_with("\r\n\r\n") {
            break;
        }
    }
    let mut lines = headers.trim_end_matches("\r\n").split("\r\n");
    let mut line = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some("HTTP/1.1"), None) =
        (line.next(), line.next(), line.next(), line.next())
    else {
        return Err("expected HTTP/1.1".into());
    };
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !target.starts_with('/')
        || target.contains(char::is_control)
    {
        return Err("invalid request".into());
    }
    let fields = parse_headers(lines, true)?;
    let host = fields.get("host").copied().unwrap_or_default();
    if host != addr.to_string() && !host.eq_ignore_ascii_case(&format!("localhost:{}", addr.port()))
    {
        return Err(Error::new(403, "invalid loopback Host"));
    }
    let origin = fields.get("origin");
    let site = fields.get("sec-fetch-site");
    let json = fields.get("content-type").is_some_and(|s| {
        s.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    });
    if origin.is_some_and(|s| !s.eq_ignore_ascii_case(&format!("http://{host}")))
        || site.is_some_and(|s| !matches!(*s, "same-origin" | "none"))
        || (method != "GET" && origin.is_none() && (!json || site.is_some()))
    {
        return Err(Error::new(403, "same origin or local JSON required"));
    }
    let length: usize = fields
        .get("content-length")
        .unwrap_or(&"0")
        .parse()
        .map_err(|_| "invalid length")?;
    if length > MAX_BODY {
        return Err(Error::new(413, "request too large"));
    }
    let path = target.split('?').next().unwrap();
    if method == "GET" && length == 0 {
        if let Some((mime, content)) = switcher_web::get(path) {
            return Ok((mime, content.into()));
        }
    }
    let bearer = fields
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let req_auth = RequestAuth {
        host,
        digest: Sha256::digest(bearer).into(),
        method,
        target,
        has_origin: origin.is_some(),
        json,
        phone: path.starts_with("/phone/api/"),
        login: method == "POST" && target == "/api/auth/login",
        phone_access: method == "POST" && target == "/api/phone/access",
        has_bearer: !bearer.is_empty(),
    };
    {
        let mut auth = server.auth.lock().unwrap();
        if let Some(status_response) = req_auth.preflight(&mut auth)? {
            return Ok(status_response);
        }
    }
    if req_auth.login && (origin.is_none() || !json) {
        return Err(Error::new(403, "same-origin JSON login required"));
    }
    let mut bytes = vec![0; length];
    reader
        .read_exact(&mut bytes)
        .map_err(|_| "incomplete request")?;
    let body = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| "invalid JSON")?
    };
    if path.starts_with("/api/auth/") {
        return server.authenticate(method, target, host, &req_auth.digest, &body);
    }
    let mut auth = server.auth.lock().unwrap();
    let authorized = req_auth.verify_before_dispatch(&mut auth, &body)?;
    let mut service = server.service.lock().unwrap();
    drop(auth);
    if service.quitting {
        return Err(Error::new(409, "server stopping"));
    }
    let outcome = if req_auth.phone {
        service.phone_request((!authorized).then_some(bearer), method, &target[6..], body)
    } else {
        service.dispatch(method, target, &body)
    };
    if service.quitting {
        server.quit.store(true, Ordering::Release);
    }
    drop(service);
    match outcome? {
        DispatchOutcome::Immediate(value) => Ok(value),
        DispatchOutcome::Deferred(job) => job(Access::Shared(&server.service)),
    }
    .map(json_response)
}

pub fn serve(listener: TcpListener, service: Service, token: LocalToken) -> io::Result<()> {
    check_address(listener.local_addr()?)?;
    let password = service
        .store
        .get_settings()
        .map_err(io::Error::other)?
        .remove(PASSWORD)
        .unwrap_or_default();
    let server = Server {
        service: Arc::new(Mutex::new(service)),
        auth: Mutex::new(Auth {
            token: Sha256::digest(token.0).into(),
            sessions: VecDeque::new(),
            password,
        }),
        quit: Arc::new(AtomicBool::new(false)),
    };
    listener.set_nonblocking(true)?;
    let mut readiness = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    thread::scope(|scope| {
        let server = &server;
        let scheduler = thread::Builder::new()
            .name("switcher-scheduler".into())
            .spawn_scoped(scope, move || loop {
                thread::park_timeout(Duration::from_secs(1));
                if server.quit.load(Ordering::Acquire) {
                    break;
                }
                let mut service = server.service.lock().unwrap();
                service.awake.tick();
                service.poll_logins();
            })?;
        let mut workers: Vec<thread::ScopedJoinHandle<'_, ()>> = Vec::new();
        let result = loop {
            workers.retain(|w| !w.is_finished());
            if server.quit.load(Ordering::Acquire) {
                break Ok(());
            }
            if workers.len() >= 32 {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            let next = accept_connection(|| {
                if server.quit.load(Ordering::Acquire) {
                    return Ok(None);
                }
                // SAFETY: readiness holds one initialized pollfd and the listener remains open.
                match unsafe { libc::poll(&mut readiness, 1, 50) } {
                    -1 => Err(io::Error::last_os_error()),
                    0 => Err(io::ErrorKind::Interrupted.into()),
                    _ => listener.accept().map(|(socket, _)| Some(socket)),
                }
            });
            match next {
                Ok(Some(socket)) => match thread::Builder::new()
                    .spawn_scoped(scope, move || respond(socket, server))
                {
                    Ok(worker) => workers.push(worker),
                    Err(e) => break Err(e),
                },
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        server.quit.store(true, Ordering::Release);
        scheduler.thread().unpark();
        result
    })
}

fn respond(mut socket: TcpStream, server: &Server) {
    if socket_options(&socket).is_err() {
        return;
    }
    let (code, (mime, body)) = match receive(&socket, server) {
        Ok(value) => (200, value),
        Err(e) => (e.status, json_response(json!({"error":e.message}))),
    };
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        _ => "Internal Server Error",
    };
    let challenge = if code == 401 {
        "WWW-Authenticate: Bearer\r\n"
    } else {
        ""
    };
    let _ = write!(
            socket,
            "HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\n{challenge}\
             Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'\r\n\
             X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n\
             Cache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
    let _ = socket.flush();
    let _ = socket.shutdown(std::net::Shutdown::Write);
    if matches!(code, 401 | 403 | 413) {
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut remaining = MAX_BODY;
        let mut buf = [0; 4096];
        while remaining > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if socket.set_read_timeout(Some(left)).is_err() {
                break;
            }
            let n = remaining.min(buf.len());
            match socket.read(&mut buf[..n]) {
                Ok(0) | Err(_) => break,
                Ok(n) => remaining -= n,
            }
        }
    }
}

fn accept_connection<T>(mut accept: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match accept() {
            Ok(socket) => return Ok(socket),
            Err(error) => match error.kind() {
                io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                io::ErrorKind::Interrupted
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::ConnectionReset => (),
                _ => return Err(error),
            },
        }
    }
}

const PEER_TIMEOUT: Duration = Duration::from_secs(2);
const MANAGEMENT_POST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PEER_RESPONSE: usize = 4 * 1024 * 1024;

#[allow(clippy::disallowed_methods)]
pub(super) fn send_json(
    addr: SocketAddr,
    method: &str,
    target: &str,
    bearer: &str,
    payload: &str,
    peer: bool,
) -> Result<Value> {
    let write_timeout = if peer { PEER_TIMEOUT } else { TIMEOUT };
    let read_timeout = if peer {
        PEER_TIMEOUT
    } else if method == "POST" {
        MANAGEMENT_POST_TIMEOUT
    } else {
        TIMEOUT
    };
    let max_bytes = if peer {
        MAX_PEER_RESPONSE
    } else {
        MAX_RESPONSE as usize
    };
    let unavailable = || {
        Error::new(
            503,
            if peer {
                "peer unavailable".into()
            } else {
                format!("service unavailable at {addr}")
            },
        )
    };
    let invalid = || {
        Error::new(
            502,
            if peer {
                "invalid peer response"
            } else {
                "invalid management response"
            },
        )
    };
    let mut socket = TcpStream::connect_timeout(&addr, write_timeout).map_err(|_| unavailable())?;
    socket
        .set_write_timeout(Some(write_timeout))
        .map_err(|_| unavailable())?;
    write!(
        socket,
        "{method} {target} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Authorization: Bearer {bearer}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    )
    .map_err(|_| unavailable())?;
    let deadline = Instant::now() + read_timeout;
    let mut response = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(unavailable)?;
        socket
            .set_read_timeout(Some(left))
            .map_err(|_| unavailable())?;
        let n = socket.read(&mut buf).map_err(|_| unavailable())?;
        if n == 0 {
            break;
        }
        if response.len() + n > max_bytes {
            return Err(invalid());
        }
        response.extend_from_slice(&buf[..n]);
    }
    let end = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| if peer { invalid() } else { unavailable() })?;
    let headers = std::str::from_utf8(&response[..end]).map_err(|_| invalid())?;
    let body = &response[end + 4..];
    let mut lines = headers.split("\r\n");
    let status = lines
        .next()
        .and_then(|s| s.strip_prefix("HTTP/1.1 "))
        .and_then(|s| s.split_once(' '))
        .filter(|(s, r)| s.len() == 3 && !r.contains(char::is_control))
        .and_then(|(s, _)| s.parse::<u16>().ok())
        .filter(|s| (100..600).contains(s))
        .ok_or_else(invalid)?;
    let fields = parse_headers(lines, false).map_err(|_| invalid())?;
    let length = fields
        .get("content-length")
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|v| v.parse::<usize>().ok())
        .ok_or_else(invalid)?;
    if body.len() < length {
        return Err(if peer { invalid() } else { unavailable() });
    }
    if body.len() > length {
        return Err(invalid());
    }
    if peer && status != 200 {
        return Err(if (400..=599).contains(&status) {
            Error::new(status, "peer rejected request")
        } else {
            invalid()
        });
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    if status != 200 {
        return Err(Error::new(
            status,
            value["error"].as_str().unwrap_or("request failed"),
        ));
    }
    if peer && !value.is_object() {
        return Err(invalid());
    }
    Ok(value)
}

pub fn request(
    addr: SocketAddr,
    db: &Path,
    method: &str,
    target: &str,
    body: &Value,
) -> Result<Value> {
    check_address(addr)?;
    if method.contains(char::is_whitespace) || target.contains(char::is_whitespace) {
        return Err("invalid request target".into());
    }
    let token = LocalToken::read(&db.with_added_extension("token")).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Error::new(503, format!("service unavailable at {addr}"))
        } else {
            error.into()
        }
    })?;
    let payload = if method == "GET" {
        String::new()
    } else {
        body.to_string()
    };
    send_json(addr, method, target, &token.0, &payload, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2_password_round_trip_uses_unique_salts() {
        let secret = random_hex::<16>().unwrap();
        let other = random_hex::<16>().unwrap();
        let first = hash_password(&secret).unwrap();
        let second = hash_password(&secret).unwrap();
        assert_ne!(first, second);
        let parsed_first = PasswordHash::new(&first).unwrap();
        let parsed_second = PasswordHash::new(&second).unwrap();
        assert_eq!(parsed_first.algorithm.as_str(), "argon2id");
        assert_eq!(parsed_second.algorithm.as_str(), "argon2id");
        assert_ne!(
            parsed_first.salt.unwrap().as_str(),
            parsed_second.salt.unwrap().as_str()
        );
        assert!(verify(&first, &json!(secret)).is_ok());
        assert!(verify(&second, &json!(secret)).is_ok());
        assert!(verify(&first, &json!(other)).is_err());
    }

    #[test]
    fn accept_retries_transient_errors_and_propagates_fatal_errors() {
        use io::ErrorKind::*;
        let mut incoming = [
            Err(Interrupted.into()),
            Err(ConnectionAborted.into()),
            Err(ConnectionReset.into()),
            Err(WouldBlock.into()),
            Ok("connection"),
            Err(PermissionDenied.into()),
        ]
        .into_iter();
        assert_eq!(
            accept_connection(|| incoming.next().unwrap()).unwrap(),
            "connection"
        );
        assert_eq!(
            accept_connection(|| incoming.next().unwrap())
                .unwrap_err()
                .kind(),
            PermissionDenied
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 48,
            failure_persistence: None,
            ..proptest::prelude::ProptestConfig::default()
        })]

        #[test]
        fn prop_bug13b_accept_retries_transients_and_propagates_fatals(
            transients in proptest::collection::vec(
                proptest::sample::select(vec![
                    io::ErrorKind::Interrupted,
                    io::ErrorKind::ConnectionAborted,
                    io::ErrorKind::ConnectionReset,
                    io::ErrorKind::WouldBlock,
                ]),
                0..=12,
            ),
            fatal in proptest::option::of(proptest::sample::select(vec![
                io::ErrorKind::PermissionDenied,
                io::ErrorKind::InvalidInput,
                io::ErrorKind::OutOfMemory,
                io::ErrorKind::BrokenPipe,
            ])),
            conn_id in 0u32..1000,
        ) {
            let mut seq: Vec<io::Result<u32>> = transients
                .into_iter()
                .map(|k| Err(io::Error::from(k)))
                .collect();
            match fatal {
                Some(kind) => seq.push(Err(io::Error::from(kind))),
                None => seq.push(Ok(conn_id)),
            }
            let mut iter = seq.into_iter();
            let got = accept_connection(|| iter.next().unwrap());
            match fatal {
                Some(kind) => proptest::prop_assert_eq!(got.unwrap_err().kind(), kind),
                None => proptest::prop_assert_eq!(got.unwrap(), conn_id),
            }
            proptest::prop_assert!(iter.next().is_none());
        }
    }
}
