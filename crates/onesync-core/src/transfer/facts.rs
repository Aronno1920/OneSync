//! What is known about the two places and this computer before anything is transferred.

use serde::Serialize;

/// What a place stores its files on, as far as it matters for speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Medium {
    /// Any part of the disk is reached equally fast (SSD, NVMe).
    Flash,
    /// Jumping between files costs time (hard disk, or a RAID that behaves like one).
    Spinning,
    /// USB sticks, memory cards and external drives.
    Removable,
    /// A folder on a server, reached through the operating system (SMB, NFS).
    Share,
    /// A server with a protocol of its own.
    Remote,
    Unknown,
}

/// The connection to a file server, as negotiated by the operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Share {
    /// Version of the SMB protocol, such as (3, 1, 1).
    pub dialect: (u16, u16, u16),
    /// The server can use several network connections at the same time. The operating system
    /// opens them by itself as soon as there is more than one request to serve.
    pub multichannel: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Place {
    pub medium: Medium,
    /// Such as `NTFS`; empty if unknown.
    pub file_system: String,
    /// Files can share their data with others on the same volume (ReFS, Btrfs, XFS, APFS).
    pub clones: bool,
    /// Equal for places on the same volume or share. Empty if unknown.
    pub volume: String,
    /// Equal for places on the same disk or server, which then has to do both halves of the
    /// work. Empty if unknown.
    pub device: String,
    pub share: Option<Share>,
    /// Files can be read at any position.
    pub reads_parts: bool,
    /// Files can be written in parts that arrive in any order.
    pub writes_parts: bool,
    /// A new version can take parts over from the one that is there, without anybody sending
    /// them.
    pub takes_over: bool,
    /// Smallest useful size of a part. 0 if it does not matter.
    pub part: u64,
    /// Useful number of connections to a remote place.
    pub connections: usize,
    /// Only one of them can write to the same file.
    pub one_writer: bool,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            medium: Medium::Unknown,
            file_system: String::new(),
            clones: false,
            volume: String::new(),
            device: String::new(),
            share: None,
            reads_parts: false,
            writes_parts: false,
            takes_over: false,
            part: 0,
            connections: 0,
            one_writer: false,
        }
    }
}

impl Place {
    pub fn remote(server: &str) -> Self {
        Self { medium: Medium::Remote, device: server.to_lowercase(), connections: 1, ..Default::default() }
    }

    pub fn is_network(&self) -> bool {
        matches!(self.medium, Medium::Share | Medium::Remote)
    }

    pub fn same_volume(&self, other: &Place) -> bool {
        !self.volume.is_empty() && self.volume == other.volume
    }

    pub fn same_device(&self, other: &Place) -> bool {
        self.same_volume(other) || (!self.device.is_empty() && self.device == other.device)
    }

    /// The disk or file server that jobs have to share, see [`crate::queue`]. `None` if it is
    /// unknown, and for servers with a protocol of their own: there the connection usually is the
    /// limit, and nobody knows their disks.
    pub fn shared(&self) -> Option<&str> {
        let name = if self.device.is_empty() { &self.volume } else { &self.device };
        (self.medium != Medium::Remote && !name.is_empty()).then_some(name)
    }

    /// What a file looks like through an open handle is exactly what a listing shows later.
    /// FAT rounds times when it stores them, and servers may do anything.
    pub fn is_exact(&self) -> bool {
        self.share.is_none() && matches!(self.file_system.as_str(), "NTFS" | "ReFS")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Machine {
    /// Logical processors.
    pub processors: usize,
    /// Memory that is free right now, in bytes.
    pub free_memory: u64,
}

impl Machine {
    pub fn now() -> Self {
        Self {
            processors: std::thread::available_parallelism().map_or(2, |n| n.get()),
            free_memory: super::native::free_memory().unwrap_or(1 << 30),
        }
    }
}
