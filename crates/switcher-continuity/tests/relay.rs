use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use switcher_continuity::{ByteIdenticalRelay, PassiveObserver};
use switcher_contract::{
    relay::{verify_relay, RelayDifferences},
    ByteDifference,
};

#[derive(Default)]
struct Capture {
    request: Mutex<Vec<u8>>,
    response: Mutex<Vec<u8>>,
}
impl PassiveObserver for Capture {
    fn on_request_chunk(&self, bytes: &[u8]) {
        self.request.lock().unwrap().extend(bytes);
    }
    fn on_response_chunk(&self, bytes: &[u8]) {
        self.response.lock().unwrap().extend(bytes);
    }
}

#[test]
fn binary_and_refusal_preserve_both_streams_through_half_close() {
    let binary: Vec<u8> = (0..=255).cycle().take(65537).collect();
    let refusal = b"HTTP/1.1 429 Too Many Requests\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n\xff\0!\r\n0\r\n\r\n";
    for (request, response) in [
        (binary.as_slice(), refusal.as_slice()),
        (b"", &binary),
        (b"", b""),
        (&binary, b""),
    ] {
        let capture = Capture::default();
        let delta = verify_relay(request, response, |a, b| {
            ByteIdenticalRelay::new(a, b)?.forward(&capture)
        })
        .unwrap();
        assert_eq!(delta, RelayDifferences::default());
        assert_eq!(*capture.request.lock().unwrap(), request);
        assert_eq!(*capture.response.lock().unwrap(), response);
    }
}

#[test]
fn contract_detects_one_byte_mutation_in_either_direction() {
    for mutate_request in [true, false] {
        let diff = verify_relay(b"abc", b"xyz", |mut a, mut b| {
            let mut chunk = [0; 3];
            a.read_exact(&mut chunk)?;
            chunk[1] ^= u8::from(mutate_request);
            b.write_all(&chunk)?;
            b.shutdown(Shutdown::Write)?;
            b.read_exact(&mut chunk)?;
            chunk[1] ^= u8::from(!mutate_request);
            a.write_all(&chunk)
        })
        .unwrap();
        let changed = |d| matches!(d, Some(ByteDifference::Changed { offset: 1, .. }));
        assert_eq!(changed(diff.client_to_upstream), mutate_request);
        assert_eq!(changed(diff.upstream_to_client), !mutate_request);
    }
}

fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let b = listener.accept().unwrap().0;
    for s in [&a, &b] {
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    }
    (a, b)
}

#[test]
fn response_can_finish_before_request_with_slow_reader() {
    let (mut client, a) = pair();
    let (mut server, b) = pair();
    let relay = ByteIdenticalRelay::new(a, b).unwrap();
    let bytes = vec![0x87; 4 * 1024 * 1024];
    thread::scope(|s| {
        let pump = s.spawn(|| relay.forward(&()));
        let sender = s.spawn(|| {
            server.write_all(&bytes).unwrap();
            server.shutdown(Shutdown::Write).unwrap();
            let mut tail = Vec::new();
            server.read_to_end(&mut tail).unwrap();
            tail
        });
        thread::sleep(Duration::from_millis(40));
        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        assert_eq!(received, bytes);
        client.write_all(b"tail").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        assert_eq!(sender.join().unwrap(), b"tail");
        pump.join().unwrap().unwrap();
    });
}

#[test]
fn cancellation_unblocks_both_pumps_without_fabricating_bytes() {
    let (mut client, a) = pair();
    let (mut server, b) = pair();
    let relay = ByteIdenticalRelay::new(a, b).unwrap();
    thread::scope(|s| {
        let pump = s.spawn(|| relay.forward(&()));
        client.write_all(b"prefix").unwrap();
        let mut request = [0; 6];
        server.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"prefix");
        relay.cancel();
        assert_eq!(
            pump.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(client.read(&mut request).unwrap(), 0);
        assert_eq!(server.read(&mut request).unwrap(), 0);
    });
}
