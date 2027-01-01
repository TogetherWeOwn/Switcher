//! Linux Codex bindings and dedicated, local app-server observations.
//! Never attach this client to an application's own stdio.
#![forbid(unsafe_code)]

pub mod app_server;
mod files;
mod observation;
pub mod profile;
mod reset;
pub mod setup;

use profile::CallerHomeConflict;
use std::{fmt, io};

#[derive(Debug)]
pub enum CodexAdapterError {
    Io(io::Error),
    InvalidSelection,
    CallerHomeConflict(CallerHomeConflict),
    UnsafePath,
    ConfigConflict,
    Protocol,
    Rpc(i64),
    Timeout,
    Disconnected,
    IdentityMismatch,
    UnauthorizedReset,
    AttemptConflict,
    ReceiptUnknown,
}

pub type CodexError = CodexAdapterError;
type Result<T> = std::result::Result<T, CodexError>;

impl From<io::Error> for CodexError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for CodexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::InvalidSelection => f.write_str("invalid Codex selection"),
            Self::CallerHomeConflict(_) => {
                f.write_str("caller CODEX_HOME conflicts with selection")
            }
            Self::UnsafePath => f.write_str("unsafe Codex profile or file"),
            Self::ConfigConflict => f.write_str("cannot safely edit Codex configuration"),
            Self::Protocol => f.write_str("invalid Codex app-server message"),
            Self::Rpc(code) => write!(f, "Codex app-server error {code}"),
            Self::Timeout => f.write_str("Codex app-server timed out"),
            Self::Disconnected => f.write_str("Codex app-server disconnected"),
            Self::IdentityMismatch => f.write_str("Codex account identity changed"),
            Self::UnauthorizedReset => {
                f.write_str("reset not authorized for this account and credit")
            }
            Self::AttemptConflict => f.write_str("conflicting reset attempt"),
            Self::ReceiptUnknown => {
                f.write_str("reset receipt unavailable, retry only the same attempt")
            }
        }
    }
}

impl std::error::Error for CodexError {}
