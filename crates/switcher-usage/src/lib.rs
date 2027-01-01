//! Local harness usage archive and forecasts from caller-supplied quota observations.

mod archive;
mod forecast;
mod insights;
mod logs;
mod pricing;
mod sqlite;

pub use archive::{Archive, ImportProgress, LogSource};
pub use forecast::*;
pub use insights::*;
pub use pricing::*;

use std::{fmt, io};

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Database(String),
    Invalid(&'static str),
    Overflow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Database(error) => f.write_str(error),
            Self::Invalid(error) => f.write_str(error),
            Self::Overflow => f.write_str("usage total exceeds its accounting range"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<&'static str> for Error {
    fn from(error: &'static str) -> Self {
        Self::Invalid(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
