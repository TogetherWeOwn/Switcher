//! Connected loopback streams only. No listener, destination selection, HTTP
//! parsing, TLS termination or retries. Callbacks run on the two pump threads.
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

pub trait PassiveObserver: Sync {
    fn on_request_chunk(&self, _bytes: &[u8]) {}
    fn on_response_chunk(&self, _bytes: &[u8]) {}
}
impl PassiveObserver for () {}

pub struct ByteIdenticalRelay {
    downstream: TcpStream,
    upstream: TcpStream,
    cancelled: AtomicBool,
    started: AtomicBool,
}

impl ByteIdenticalRelay {
    pub fn new(downstream: TcpStream, upstream: TcpStream) -> io::Result<Self> {
        for socket in [&downstream, &upstream] {
            if !socket.local_addr()?.ip().is_loopback() || !socket.peer_addr()?.ip().is_loopback() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected loopback sockets",
                ));
            }
        }
        Ok(Self {
            downstream,
            upstream,
            cancelled: AtomicBool::new(false),
            started: AtomicBool::new(false),
        })
    }

    /// Interrupt blocked reads and writes in both directions. No synthetic reply.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.close();
    }

    fn close(&self) {
        for socket in [&self.downstream, &self.upstream] {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub fn forward(&self, observer: &dyn PassiveObserver) -> io::Result<()> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "relay already started",
            ));
        }
        let result = thread::scope(|scope| {
            let request = scope.spawn(|| {
                self.pump(&self.downstream, &self.upstream, |b| {
                    observer.on_request_chunk(b)
                })
            });
            let response = self.pump(&self.upstream, &self.downstream, |b| {
                observer.on_response_chunk(b)
            });
            request.join().expect("relay thread panicked").and(response)
        });
        if self.cancelled.load(Ordering::Acquire) {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            result
        }
    }

    fn pump(
        &self,
        mut from: &TcpStream,
        mut to: &TcpStream,
        observe: impl Fn(&[u8]),
    ) -> io::Result<()> {
        let mut chunk = [0; 8192];
        let mut observing = true;
        let result = loop {
            let size = match from.read(&mut chunk) {
                Ok(0) => break to.shutdown(Shutdown::Write),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e),
            };
            let bytes = &chunk[..size];
            if let Err(e) = to.write_all(bytes) {
                break Err(e);
            }
            // A failed diagnostic must not break the stream.
            if observing {
                observing = catch_unwind(AssertUnwindSafe(|| observe(bytes))).is_ok();
            }
        };
        if result.is_err() {
            self.close();
        }
        result
    }
}
