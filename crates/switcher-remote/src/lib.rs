#![forbid(unsafe_code)]
//! Management operations for use behind an authenticated transport. A host
//! must validate origin, CSRF and network membership before dispatch.
pub mod hub;
pub mod phone;
pub mod sharing;

use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    Disabled,
    InvalidCode,
    UnknownDevice,
    Pending,
    Denied,
    Revoked,
    LocalOnly,
    Forbidden,
    Stale,
    EntropyUnavailable,
}
type Result<T> = std::result::Result<T, AccessError>;

fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|_| AccessError::EntropyUnavailable)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Management-only secret. Keep this on the paired client.
pub struct DeviceToken(String);

impl DeviceToken {
    pub fn from_wire(token: String) -> Self {
        Self(token)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    fn generate() -> Result<Self> {
        Ok(Self(random::<32>()?))
    }
    fn digest(&self) -> [u8; 32] {
        Sha256::digest(&self.0).into()
    }
}
