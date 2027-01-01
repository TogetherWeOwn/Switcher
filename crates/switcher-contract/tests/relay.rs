use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use switcher_contract::relay::{verify_relay, RelayDifferences};
use switcher_contract::ByteDifference;

fn forward(mut from: &TcpStream, mut to: &TcpStream, mutate: bool) -> io::Result<()> {
    let mut chunk = [0; 11];
    let mut mutate = mutate;
    loop {
        let count = from.read(&mut chunk)?;
        if count == 0 {
            return to.shutdown(Shutdown::Write);
        }
        if mutate {
            chunk[0] ^= 1;
            mutate = false;
        }
        to.write_all(&chunk[..count])?;
    }
}

#[derive(Clone, Copy)]
enum Mutation {
    None,
    Request,
    Response,
}

fn relay(mutation: Mutation) -> impl FnOnce(TcpStream, TcpStream) -> io::Result<()> {
    move |downstream, upstream| {
        thread::scope(|scope| {
            let request = scope.spawn(|| {
                forward(
                    &downstream,
                    &upstream,
                    matches!(mutation, Mutation::Request),
                )
            });
            let response = forward(
                &upstream,
                &downstream,
                matches!(mutation, Mutation::Response),
            );
            request.join().unwrap()?;
            response
        })
    }
}

#[test]
fn preserves_fragmented_binary_streams_and_half_closes() {
    let request: Vec<u8> = (0..=255).cycle().take(4096).collect();
    let response: Vec<u8> = (0..=255).rev().cycle().take(4331).collect();
    assert_eq!(
        verify_relay(&request, &response, relay(Mutation::None)).unwrap(),
        RelayDifferences::default()
    );
}

#[test]
fn preserves_empty_streams_in_either_direction() {
    for (request, response) in [(&b""[..], &b"\0\xff"[..]), (b"\xff\0", b""), (b"", b"")] {
        assert_eq!(
            verify_relay(request, response, relay(Mutation::None)).unwrap(),
            RelayDifferences::default()
        );
    }
}

#[test]
fn detects_one_changed_request_byte() {
    let differences = verify_relay(b"\0\xff", b"\xff\0", relay(Mutation::Request)).unwrap();
    assert_eq!(
        differences,
        RelayDifferences {
            client_to_upstream: Some(ByteDifference::Changed {
                offset: 0,
                sent: 0,
                received: 1
            }),
            upstream_to_client: None,
        }
    );
}

#[test]
fn detects_one_changed_response_byte() {
    let differences = verify_relay(b"\0\xff", b"\xff\0", relay(Mutation::Response)).unwrap();
    assert_eq!(
        differences,
        RelayDifferences {
            client_to_upstream: None,
            upstream_to_client: Some(ByteDifference::Changed {
                offset: 0,
                sent: 255,
                received: 254
            }),
        }
    );
}

#[test]
fn non_closing_relay_times_out_even_with_continuous_progress() {
    let result = verify_relay(b"", b"", |_, mut upstream| {
        let started = Instant::now();
        // Stop on our own if the receive deadline regresses.
        while started.elapsed() < Duration::from_secs(6) {
            upstream.write_all(b"x")?;
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
}

#[test]
fn runaway_relay_hits_the_byte_limit() {
    let result = verify_relay(b"", b"", |_, mut upstream| {
        let chunk = [0; 64 * 1024];
        for _ in 0..257 {
            upstream.write_all(&chunk)?;
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
}
