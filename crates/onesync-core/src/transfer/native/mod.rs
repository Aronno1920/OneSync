//! What the operating system offers for moving files, behind the same functions everywhere.

use crate::storage::Entry;
use std::fs::File;

#[cfg(windows)]
#[path = "windows.rs"]
mod sys;
#[cfg(not(windows))]
#[path = "unix.rs"]
mod sys;

pub use sys::*;

/// A file as an open handle shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub size: u64,
    /// Nanoseconds since the Unix epoch, UTC.
    pub mtime: i64,
    pub attrs: u32,
}

impl Seen {
    pub fn same_version(&self, other: &Seen) -> bool {
        self.size == other.size && self.mtime == other.mtime
    }
}

impl From<&Entry> for Seen {
    fn from(e: &Entry) -> Self {
        Self { size: e.size, mtime: e.mtime, attrs: e.attrs }
    }
}

/// A complete copy that is still open and has its temporary name.
pub struct Whole {
    pub file: File,
    pub seen: Seen,
}
