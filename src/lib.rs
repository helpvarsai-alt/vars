//! vars: a local guard for AI coding agents.
//!
//! The crate has no third-party dependencies. All work is local and offline.

use std::io;

pub mod config;
pub mod glob;
pub mod hash;
pub mod lock;
pub mod manifest;
pub mod safety;
pub mod scrub;
pub mod snapshot;
pub mod state;
pub mod status;
pub mod undo;
pub mod util;
pub mod watch;

/// Crate error type. `Display` is the user-facing message.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Msg(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Msg(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn err<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Msg(message.into()))
}
