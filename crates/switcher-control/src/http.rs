use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HEADERS: u64 = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;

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

// One request per connection. Never interpret a second framing or pipeline a mutation.
fn receive(socket: &TcpStream, service: &mut Service) -> Result<Value> {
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
    let mut fields = HashMap::new();
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("invalid header")?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.contains(['\n', '\r'])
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
    if method != "GET" {
        let origin = fields.get("origin");
        let json = fields.get("content-type").is_some_and(|s| {
            s.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        });
        // A browser cannot send JSON cross-origin without a successful preflight.
        if origin.is_some_and(|s| !s.eq_ignore_ascii_case(&format!("http://{host}")))
            || fields
                .get("sec-fetch-site")
                .is_some_and(|s| !matches!(*s, "same-origin" | "none"))
            || (origin.is_none() && !json)
        {
            return Err(Error::new(403, "same-origin or JSON request required"));
        }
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
    let mut bytes = vec![0; length];
    reader
        .read_exact(&mut bytes)
        .map_err(|_| "incomplete request")?;
    let body = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| "invalid JSON")?
    };
    service.handle(method, target, &body)
}

pub fn serve(listener: TcpListener, mut service: Service) -> io::Result<()> {
    check_address(listener.local_addr()?)?;
    for socket in listener.incoming() {
        let mut socket = socket?;
        if socket_options(&socket).is_err() {
            continue;
        }
        let (code, value) = match receive(&socket, &mut service) {
            Ok(value) => (200, value),
            Err(e) => (e.status, json!({"error":e.message})),
        };
        let reason = match code {
            200 => "OK",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            413 => "Content Too Large",
            _ => "Internal Server Error",
        };
        let body = value.to_string();
        let _ = write!(
            socket,
            "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\n\
             Cache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if service.quitting {
            break;
        }
    }
    Ok(())
}

pub fn request(addr: SocketAddr, method: &str, target: &str, body: &Value) -> Result<Value> {
    check_address(addr)?;
    if method.contains(char::is_whitespace) || target.contains(char::is_whitespace) {
        return Err("invalid request target".into());
    }
    let mut socket = TcpStream::connect_timeout(&addr, TIMEOUT)
        .map_err(|_| Error::new(503, format!("service unavailable at {addr}")))?;
    socket_options(&socket)?;
    let body = if method == "GET" {
        String::new()
    } else {
        body.to_string()
    };
    write!(
        socket,
        "{method} {target} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )?;
    let mut response = String::new();
    socket
        .take(16 * 1024 * 1024)
        .read_to_string(&mut response)?;
    let invalid = || Error::new(502, "invalid management response");
    let (headers, body) = response.split_once("\r\n\r\n").ok_or_else(invalid)?;
    let status = headers
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let value: Value = serde_json::from_str(body).map_err(|_| invalid())?;
    if status != 200 {
        return Err(Error::new(
            status,
            value["error"].as_str().unwrap_or("request failed"),
        ));
    }
    Ok(value)
}
