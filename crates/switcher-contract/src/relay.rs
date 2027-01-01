//! Exercise byte fidelity and half-closes with synthetic loopback traffic.

use crate::{compare_bytes, ByteDifference, TIMEOUT};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Instant;

const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RelayDifferences {
    pub client_to_upstream: Option<ByteDifference>,
    pub upstream_to_client: Option<ByteDifference>,
}

/// Run a relay between two connected loopback sockets. The upstream fixture
/// waits for request EOF before sending a response. Both ends read through EOF.
pub fn verify_relay(
    request: &[u8],
    response: &[u8],
    relay: impl FnOnce(TcpStream, TcpStream) -> io::Result<()> + Send,
) -> io::Result<RelayDifferences> {
    let (mut client, downstream) = loopback_pair()?;
    let (upstream, mut server) = loopback_pair()?;
    thread::scope(|scope| {
        let relay = scope.spawn(|| relay(downstream, upstream));
        let client = scope.spawn(move || {
            send(&mut client, request)?;
            receive(&mut client)
        });
        let received_request = receive(&mut server).and_then(|bytes| {
            send(&mut server, response)?;
            Ok(bytes)
        });
        drop(server);
        let received_response = client.join().unwrap();
        let relay_result = relay.join().unwrap();
        let received_request = received_request?;
        let received_response = received_response?;
        relay_result?;
        Ok(RelayDifferences {
            client_to_upstream: compare_bytes(request, &received_request),
            upstream_to_client: compare_bytes(response, &received_response),
        })
    })
}

fn loopback_pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect_timeout(&listener.local_addr()?, TIMEOUT)?;
    let (server, _) = listener.accept()?;
    for socket in [&client, &server] {
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
    }
    Ok((client, server))
}

fn send(socket: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    for chunk in bytes.chunks(31) {
        socket.write_all(chunk)?;
    }
    socket.shutdown(Shutdown::Write)
}

fn receive(socket: &mut TcpStream) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + TIMEOUT;
    let timeout = || io::Error::new(io::ErrorKind::TimedOut, "relay receive deadline");
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout());
        }
        socket.set_read_timeout(Some(remaining))?;
        let count = match socket.read(&mut chunk) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(timeout());
            }
            Err(error) => return Err(error),
        };
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len() + count > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "relay byte limit",
            ));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}
