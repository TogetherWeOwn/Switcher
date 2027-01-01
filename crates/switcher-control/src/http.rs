use super::*;
use local_file::{random_hex, StagedFile};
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
const ITERATIONS: u32 = 100_000;

fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .fold(0u8, |diff, (x, y)| diff | std::hint::black_box(x ^ y))
            == 0
}

// PBKDF2 needs just block 1 for a 32-byte derived key. Cache the two
// HMAC prefix states so even a long password is hashed only once.
fn derive(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut key = [0u8; 64];
    if password.len() > 64 {
        key[..32].copy_from_slice(&Sha256::digest(password));
    } else {
        key[..password.len()].copy_from_slice(password);
    }
    let inner = Sha256::new().chain_update(key.map(|x| x ^ 0x36));
    let outer = Sha256::new().chain_update(key.map(|x| x ^ 0x5c));
    let mac = |message: &[u8]| -> [u8; 32] {
        let digest = inner.clone().chain_update(message).finalize();
        outer.clone().chain_update(digest).finalize().into()
    };
    let mut u = mac(&[salt, &1u32.to_be_bytes()].concat());
    let mut result = u;
    for _ in 1..rounds {
        u = mac(&u);
        for (byte, x) in result.iter_mut().zip(u) {
            *byte ^= x;
        }
    }
    result
}

fn password_hash(password: &str, salt: &str) -> Option<String> {
    if salt.len() != 32 || !salt.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut raw = [0; 16];
    for (i, b) in raw.iter_mut().enumerate() {
        *b = u8::from_str_radix(&salt[2 * i..2 * i + 2], 16).ok()?;
    }
    let digest = derive(password.as_bytes(), &raw, ITERATIONS);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("pbkdf2-sha256${ITERATIONS}${salt}${hex}"))
}

fn verify(stored: &str, value: &Value) -> Result<()> {
    if let Some(hash) = value
        .as_str()
        .zip(stored.split('$').nth(2))
        .and_then(|(p, s)| password_hash(p, s))
    {
        if equal(hash.as_bytes(), stored.as_bytes()) {
            return Ok(());
        }
    }
    Err(Error::new(403, "invalid password"))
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
                    password_hash(password, &random_hex::<16>()?).unwrap()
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

// A per-read timeout alone lets a trickle of bytes monopolize a worker
// indefinitely. Give the entire request one deadline.
struct Incoming<'a> {
    socket: &'a TcpStream,
    deadline: Instant,
}

impl Read for Incoming<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.socket.set_read_timeout(Some(left))?;
        self.socket.read(buf)
    }
}

// One request per connection. Never interpret a second framing or pipeline a mutation.
fn receive(socket: &TcpStream, server: &Server) -> Result<Response> {
    let addr = socket.local_addr()?;
    let mut reader = BufReader::new(Incoming {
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
    let mut fields = HashMap::new();
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("invalid header")?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.contains(['\n', '\r', '\0'])
            || fields
                .insert(key.to_ascii_lowercase(), value.trim())
                .is_some()
        {
            return Err("invalid or duplicate header".into());
        }
    }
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
    if fields.contains_key("transfer-encoding") {
        return Err("unsupported transfer encoding".into());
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
    let digest: [u8; 32] = Sha256::digest(bearer).into();
    let phone = path.starts_with("/phone/api/");
    let login = method == "POST" && target == "/api/auth/login";
    let phone_access = method == "POST" && target == "/api/phone/access";
    {
        let mut auth = server.auth.lock().unwrap();
        let authorized = auth.authorized(host, &digest);
        if method == "GET" && target == "/api/auth/status" {
            return Ok(json_response(
                json!({"locked":!authorized,"password_enabled":!auth.password.is_empty()}),
            ));
        }
        if !authorized
            && !login
            && !(phone_access && origin.is_some() && json)
            && !(phone && !bearer.is_empty())
        {
            return Err(unauthorized());
        }
    }
    if login && (origin.is_none() || !json) {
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
        return server.authenticate(method, target, host, &digest, &body);
    }
    // A client may have stalled while sending its body. Check revocation
    // again immediately before dispatch, without locking across socket I/O.
    let mut auth = server.auth.lock().unwrap();
    let authorized = auth.authorized(host, &digest);
    if !authorized && !phone && !(phone_access && body["request"] == true) {
        return Err(unauthorized());
    }
    let mut service = server.service.lock().unwrap();
    drop(auth);
    if service.quitting {
        return Err(Error::new(409, "server stopping"));
    }
    let result = if phone {
        service.phone_request((!authorized).then_some(bearer), method, &target[6..], body)
    } else {
        service.handle(method, target, &body)
    };
    let job = service.job.take();
    if service.quitting {
        server.quit.store(true, Ordering::Release);
    }
    drop(service);
    match (result, job) {
        (Ok(_), Some(job)) => job(Access::Shared(&server.service)),
        (result, _) => result,
    }
    .map(json_response)
}

pub fn serve(listener: TcpListener, mut service: Service, token: LocalToken) -> io::Result<()> {
    check_address(listener.local_addr()?)?;
    service
        .awake
        .restore_after_update(&mut service.store)
        .map_err(io::Error::other)?;
    let password = service
        .store
        .get_settings()
        .map_err(io::Error::other)?
        .remove(PASSWORD)
        .unwrap_or_default();
    service.http = true;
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
    let unavailable = || Error::new(503, format!("service unavailable at {addr}"));
    let token = LocalToken::read(&db.with_added_extension("token")).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            unavailable()
        } else {
            error.into()
        }
    })?;
    let mut socket = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|_| unavailable())?;
    socket_options(&socket).map_err(|_| unavailable())?;
    // A harness round-trip or signed installation can outlast the HTTP header timeout.
    if method == "POST" {
        socket
            .set_read_timeout(Some(Duration::from_secs(60)))
            .map_err(|_| unavailable())?;
    }
    let body = if method == "GET" {
        String::new()
    } else {
        body.to_string()
    };
    write!(
        socket,
        "{method} {target} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Authorization: Bearer {}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        token.0,
        body.len()
    )
    .map_err(|_| unavailable())?;
    let mut response = Vec::new();
    socket
        .take(MAX_RESPONSE + 1)
        .read_to_end(&mut response)
        .map_err(|_| unavailable())?;
    let invalid = || Error::new(502, "invalid management response");
    if response.len() as u64 > MAX_RESPONSE {
        return Err(invalid());
    }
    let end = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .ok_or_else(unavailable)?;
    let headers = std::str::from_utf8(&response[..end]).map_err(|_| invalid())?;
    let body = &response[end + 4..];
    let status = headers
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let length: usize = headers
        .split("\r\n")
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .ok_or_else(invalid)?;
    if body.len() < length {
        return Err(unavailable());
    }
    if body.len() > length {
        return Err(invalid());
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    if status != 200 {
        return Err(Error::new(
            status,
            value["error"].as_str().unwrap_or("request failed"),
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_sha256_known_answer() {
        let key = derive(b"password", b"salt", 2);
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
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
}
