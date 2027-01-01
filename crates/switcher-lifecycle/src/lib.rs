//! Local Linux installation, signed updates, and native harness hand-back.
#![cfg(target_os = "linux")]
#![deny(unsafe_code)]

mod files;
mod hand_back;
mod install;
mod transaction;
mod update;

pub use hand_back::{CodexSelection, Confirmation, HandBackManager, HandBackReport, LoginOutcome};
pub use install::{AutostartStatus, InstallManifest, InstallPlan, UninstallReport, SHIM_NAMES};
pub use transaction::{FilesystemOnly, LocalService, Recovery, SystemdUser};
pub use update::{
    KeepAwakeIntent, Release, SignatureVerifier, UpdateCheck, UpdateManager, UpdateOutcome,
    UpdateProgress,
};

use std::fmt;
use std::io;
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Busy,
    Conflict(PathBuf),
    Invalid(&'static str),
    Service,
    Signature,
    Checksum,
    ConfirmationRequired,
    Codex(switcher_harness_codex::CodexError),
    Rollback {
        operation: Box<Error>,
        recovery: Box<Error>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Busy => f.write_str("another lifecycle operation is in progress"),
            Self::Conflict(path) => write!(f, "preserved changed file at {}", path.display()),
            Self::Invalid(message) => f.write_str(message),
            Self::Service => f.write_str("systemd user service operation failed"),
            Self::Signature => f.write_str("release signature is missing or untrusted"),
            Self::Checksum => f.write_str("release artifact checksum mismatch"),
            Self::ConfirmationRequired => f.write_str("explicit confirmation is required"),
            Self::Codex(error) => error.fmt(f),
            Self::Rollback {
                operation,
                recovery,
            } => {
                write!(f, "{operation}. Rollback requires recovery: {recovery}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<switcher_harness_codex::CodexError> for Error {
    fn from(error: switcher_harness_codex::CodexError) -> Self {
        Self::Codex(error)
    }
}
