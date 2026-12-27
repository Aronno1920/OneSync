//! Engine errors, grouped into the classes that error-handling policies use.

use crate::i18n::Text;
use crate::model::ErrorClass;
use crate::text;
use std::{fmt, io};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub enum Error {
    DeviceNotFound(Text),
    Network(Text),
    AccessDenied(String),
    Locked(String),
    DiskFull(String),
    NotFound(Text),
    /// Changed since analysis.
    Stale(String),
    Cancelled,
    Other(Text),
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.text().fmt(f)
    }
}

impl From<Error> for Text {
    fn from(e: Error) -> Self {
        e.text()
    }
}
impl From<&Error> for Text {
    fn from(e: &Error) -> Self {
        e.text()
    }
}

impl Error {
    pub fn other(msg: impl Into<Text>) -> Self {
        Error::Other(msg.into())
    }

    pub fn text(&self) -> Text {
        match self {
            Error::DeviceNotFound(t) | Error::Network(t) | Error::Other(t) => t.clone(),
            Error::AccessDenied(path) => text!("error.access_denied", path = path.as_str()),
            Error::Locked(path) => text!("error.locked", path = path.as_str()),
            Error::DiskFull(path) => text!("error.disk_full", path = path.as_str()),
            Error::NotFound(what) => text!("error.not_found", what = what.clone()),
            Error::Stale(path) => text!("error.stale", path = path.as_str()),
            Error::Cancelled => text!("error.stopped"),
        }
    }

    pub fn class(&self) -> ErrorClass {
        match self {
            Error::DeviceNotFound(_) => ErrorClass::DeviceNotFound,
            Error::Network(_) => ErrorClass::Network,
            Error::AccessDenied(_) => ErrorClass::AccessDenied,
            _ => ErrorClass::Other,
        }
    }

    /// Repeating the operation cannot help until the folders are analyzed again.
    pub fn is_permanent(&self) -> bool {
        matches!(self, Error::Stale(_) | Error::Cancelled)
    }

    /// Classify an I/O error, naming the path it concerns.
    pub fn io(e: io::Error, path: impl fmt::Display) -> Self {
        // One of our own that passed through an interface of the standard library.
        if let Some(own) = e.get_ref().and_then(|inner| inner.downcast_ref::<Error>()) {
            return own.clone();
        }
        let path = path.to_string();
        // The words of the operating system, in its own language.
        let detailed = |path: String| Text::Plain(format!("{path}: {e}"));
        #[cfg(windows)]
        if let Some(code) = e.raw_os_error() {
            match code {
                // sharing violation, lock violation, mapped section open
                32 | 33 | 1224 => return Error::Locked(path),
                39 | 112 => return Error::DiskFull(path),
                // invalid drive, not ready, device not connected / does not exist
                15 | 21 | 1167 | 433 => {
                    return Error::DeviceNotFound(text!("error.device_unavailable", path = path))
                }
                // bad netpath, network busy, netname deleted, bad net name, unreachable, logon failure...
                51 | 53 | 54 | 59 | 64 | 67 | 1203 | 1219 | 1231 | 1232 | 1326 => {
                    return Error::Network(detailed(path))
                }
                _ => {}
            }
        }
        match e.kind() {
            io::ErrorKind::NotFound => Error::NotFound(path.into()),
            io::ErrorKind::PermissionDenied => Error::AccessDenied(path),
            io::ErrorKind::StorageFull => Error::DiskFull(path),
            io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::TimedOut => Error::Network(detailed(path)),
            _ => Error::Other(detailed(path)),
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Other(text!("error.database", error = e.to_string()))
    }
}
