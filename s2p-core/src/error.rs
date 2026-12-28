//! Error type shared by the whole engine.

use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// Reading or writing a file failed.
    Io { what: String, source: io::Error },
    /// The E57 file is damaged, incomplete or uses something unsupported.
    E57 { what: String, source: e57::Error },
    /// The request itself cannot be carried out.
    Input(String),
    /// The work folder is in use, foreign, or belongs to another scan.
    WorkFolder(String),
    /// Files written by this tool do not match what was recorded about them.
    Corrupt(String),
    /// Stopped because another worker failed first.
    Stopped,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { what, .. } => write!(f, "{what}"),
            Error::E57 { what, .. } => write!(f, "{what}"),
            Error::Input(msg) | Error::WorkFolder(msg) => write!(f, "{msg}"),
            Error::Corrupt(msg) => write!(f, "damaged work folder: {msg}"),
            Error::Stopped => write!(f, "stopped because another worker failed"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::E57 { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Adds a description of what was being attempted to a low-level error.
pub trait Context<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T>;
}

impl<T> Context<T> for io::Result<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|source| Error::Io {
            what: what(),
            source,
        })
    }
}

impl<T> Context<T> for e57::Result<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|source| Error::E57 {
            what: what(),
            source,
        })
    }
}
