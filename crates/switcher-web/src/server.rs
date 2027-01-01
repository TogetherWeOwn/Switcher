use crate::assets;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;
use switcher_control::Service;

const MAX_HEADERS: u64 = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

struct Response {
    status: u16,
    content_type: &'static str,
    body: Cow<'static, str>,
}

impl Response {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: value.to_string().into(),
        }
    }

    fn send(&self, mut stream: &TcpStream) -> io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            413 => "Content Too Large",
            _ => "Internal Server Error",
        };
        write!(
            stream,
            "HTTP/1.1 {} {reason}\r\n\
             Content-Type: {}\r\n\
             Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'\r\n\
             X-Content-Type-Options: nosniff\r\n\
             X-Frame-Options: DENY\r\n\
             Referrer-Policy: no-referrer\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n\
             Content-Length: {}\r\n\r\n{}",
            self.status, self.content_type, self.body.len(), self.body
        )
    }
}

type Failure = (u16, &'static str);
const BAD_REQUEST: Failure = (400, "invalid HTTP request");

fn validate(
    addr: SocketAddr,
    method: &str,
    headers: &HashMap<String, &str>,
) -> Result<usize, Failure> {
    let get = |key: &str| headers.get(key).copied();
    let host = get("host").unwrap_or_default();
    if host != addr.to_string() && !host.eq_ignore_ascii_case(&format!("localhost:{}", addr.port()))
    {
        return Err((403, "invalid loopback Host"));
    }
    let origin = get("origin");
    let site = get("sec-fetch-site");
    if origin.is_some_and(|s| !s.eq_ignore_ascii_case(&format!("http://{host}")))
        || site.is_some_and(|s| !matches!(s, "same-origin" | "none"))
    {
        return Err((403, "same origin required"));
    }
    // Preserve the management CLI's origin-less JSON requests. Browser writes
    // must come from this origin, including when Fetch Metadata is present.
    let json = get("content-type").is_some_and(|v| {
        v.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/json")
    });
    if method != "GET" && origin.is_none() && (!json || site.is_some()) {
        return Err((403, "same origin or local JSON required"));
    }
    if get("transfer-encoding").is_some() {
        return Err(BAD_REQUEST);
    }
    let length = get("content-length").unwrap_or("0");
    if !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BAD_REQUEST);
    }
    let size = length.parse().map_err(|_| BAD_REQUEST)?;
    if size > MAX_BODY {
        return Err((413, "request too large"));
    }
    Ok(size)
}

fn dispatch(socket: &TcpStream, service: &mut Service) -> Result<(Response, bool), Failure> {
    let addr = socket.local_addr().map_err(|_| BAD_REQUEST)?;
    let mut reader = BufReader::new(socket);
    let mut head = String::new();
    let mut limited = reader.by_ref().take(MAX_HEADERS);
    while !head.ends_with("\r\n\r\n") {
        if limited.read_line(&mut head).map_err(|_| BAD_REQUEST)? == 0 {
            return Err(BAD_REQUEST);
        }
    }
    let mut lines = head[..head.len() - 4].split("\r\n");
    let mut line = lines.next().ok_or(BAD_REQUEST)?.split(' ');
    let (Some(method), Some(target), Some("HTTP/1.1"), None) =
        (line.next(), line.next(), line.next(), line.next())
    else {
        return Err(BAD_REQUEST);
    };
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !target.starts_with('/')
        || target.contains(char::is_control)
    {
        return Err(BAD_REQUEST);
    }
    let mut headers = HashMap::new();
    for field in lines {
        let (key, value) = field.split_once(':').ok_or(BAD_REQUEST)?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.contains(['\n', '\r', '\0'])
            || headers
                .insert(key.to_ascii_lowercase(), value.trim_matches([' ', '\t']))
                .is_some()
        {
            return Err(BAD_REQUEST);
        }
    }
    let size = validate(addr, method, &headers)?;
    let path = target.split('?').next().unwrap_or_default();
    if !path.starts_with("/api/") {
        if let ("GET", Some((content_type, body))) = (method, assets::get(path)) {
            return Ok((
                Response {
                    status: 200,
                    content_type,
                    body: body.into(),
                },
                false,
            ));
        }
        return Err((404, "page not found"));
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).map_err(|_| BAD_REQUEST)?;
    let body = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| (400, "invalid JSON"))?
    };
    match service.handle(method, target, &body) {
        Ok(value) => Ok((
            Response::json(200, value),
            method == "POST" && path == "/api/quit",
        )),
        Err(e) => Ok((Response::json(e.status, json!({"error":e.message})), false)),
    }
}

/// Serve one request per connection on a loopback listener. The calling
/// thread owns the sole writer until the service accepts a quit request.
pub fn serve(listener: TcpListener, mut service: Service) -> io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected loopback listener",
        ));
    }
    for socket in listener.incoming() {
        let socket = socket?;
        // Browsers can open speculative connections before requesting assets.
        if socket
            .set_read_timeout(Some(Duration::from_millis(250)))
            .is_err()
            || !matches!(socket.peek(&mut [0]), Ok(1))
            || socket.set_read_timeout(Some(TIMEOUT)).is_err()
            || socket.set_write_timeout(Some(TIMEOUT)).is_err()
        {
            continue;
        }
        let (response, quit) = dispatch(&socket, &mut service).unwrap_or_else(|(status, error)| {
            (Response::json(status, json!({"error":error})), false)
        });
        let _ = response.send(&socket);
        if quit {
            break;
        }
    }
    Ok(())
}
