use super::*;
use local_file::{random_hex, StagedFile};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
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

// One request per connection. Never interpret a second framing or pipeline a mutation.
fn receive(
    socket: &TcpStream,
    service: &mut Service,
    token_hash: &[u8],
    sessions: &mut VecDeque<BrowserSession>,
) -> Result<Response> {
    let addr = socket.local_addr()?;
    let mut reader = BufReader::new(socket);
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
    let local = bearer.len() == TOKEN_LENGTH && digest == token_hash;
    let now = Instant::now();
    sessions.retain(|s| s.expires > now);
    let browser = sessions
        .iter()
        .any(|s| s.host == host && s.digest == digest);
    if method == "GET" && target == "/api/auth/status" {
        return Ok(json_response(json!({"locked":!browser && !local})));
    }
    let phone = path.starts_with("/phone/api/");
    if !local && !browser && !(phone && !bearer.is_empty()) {
        return Err(Error::new(401, "management authentication required"));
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
    match (method, target) {
        ("POST", "/api/auth/login") => {
            if !local || origin.is_none() || !json {
                return Err(Error::new(403, "same-origin token login required"));
            }
            let session = random_hex::<32>()?;
            if sessions.len() >= 32 {
                sessions.pop_front();
            }
            sessions.push_back(BrowserSession {
                host: host.to_owned(),
                digest: Sha256::digest(&session).into(),
                expires: now + Duration::from_secs(8 * 3600),
            });
            Ok(json_response(json!({"session":session})))
        }
        ("POST", "/api/auth/logout") => {
            sessions.retain(|s| s.digest != digest);
            Ok(json_response(json!({"locked":true})))
        }
        ("DELETE", "/api/auth/sessions") => {
            sessions.clear();
            Ok(json_response(json!({"revoked":true})))
        }
        _ if phone => service
            .phone_request(
                (!local && !browser).then_some(bearer),
                method,
                &target[6..],
                body,
            )
            .map(json_response),
        _ => service.handle(method, target, &body).map(json_response),
    }
}

pub fn serve(listener: TcpListener, mut service: Service, token: LocalToken) -> io::Result<()> {
    check_address(listener.local_addr()?)?;
    service
        .awake
        .restore_after_update(&mut service.store)
        .map_err(io::Error::other)?;
    let token_hash = Sha256::digest(&token.0);
    let mut sessions = VecDeque::new();
    listener.set_nonblocking(true)?;
    let mut readiness = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut tick = Instant::now();
    loop {
        let (mut socket, _) = accept_connection(|| {
            if tick.elapsed() >= Duration::from_secs(1) {
                service.awake.tick();
                tick = Instant::now();
            }
            // Sleep until a connection or the next power check. Only this thread accepts.
            // SAFETY: readiness holds one initialized pollfd and the listener remains open.
            match unsafe { libc::poll(&mut readiness, 1, 1000) } {
                -1 => Err(io::Error::last_os_error()),
                0 => Err(io::ErrorKind::Interrupted.into()),
                _ => listener.accept(),
            }
        })?;
        if socket
            .set_read_timeout(Some(Duration::from_millis(250)))
            .is_err()
            || !matches!(socket.peek(&mut [0]), Ok(1))
        {
            continue;
        }
        if socket_options(&socket).is_err() {
            continue;
        }
        let (code, (mime, body)) = match receive(&socket, &mut service, &token_hash, &mut sessions)
        {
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
        if socket.set_nonblocking(true).is_ok() {
            let mut drain = [0u8; 1024];
            for _ in 0..8 {
                match socket.read(&mut drain) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
        }
        if service.quitting {
            return Ok(());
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
