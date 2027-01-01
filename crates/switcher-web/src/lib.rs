//! Embedded, loopback-only desktop UI for the local management service.
//! See `examples/dashboard.rs` for starting a standalone instance.
mod assets;
mod server;

pub use server::serve;
