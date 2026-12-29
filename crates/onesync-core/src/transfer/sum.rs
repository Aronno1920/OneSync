//! Checksums that are remembered, to find out later whether a file still is what it was.

use super::native::PartFile;
use super::parts::Buffer;
use crate::error::{Error, Result};
use crate::storage::{ensure_unchanged, Control, Entry, Storage};
use blake3::{Hash, Hasher};
use std::io::{ErrorKind, Read};

/// Checksum of the contents of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sum {
    /// 0 for the checksum of the whole file. Otherwise it is the checksum of the checksums of
    /// all parts with this size: a file that was copied in parts has nothing else.
    pub part: u64,
    pub hash: Hash,
}

impl Sum {
    pub fn whole(hash: Hash) -> Self {
        Self { part: 0, hash }
    }
    pub fn of_parts(part: u64, all: &[Hash]) -> Self {
        let mut sum = Adder::new(part);
        all.iter().for_each(|h| sum.part(*h));
        sum.end()
    }
}

/// Makes the checksum of data that arrives piece by piece.
struct Adder {
    part: u64,
    /// Up to the end of the current part.
    room: u64,
    current: Hasher,
    parts: Hasher,
}

impl Adder {
    fn new(part: u64) -> Self {
        Self { part, room: part, current: Hasher::new(), parts: Hasher::new() }
    }

    fn add(&mut self, mut data: &[u8]) {
        while self.part > 0 && data.len() as u64 >= self.room {
            let (end, rest) = data.split_at(self.room as usize);
            let hash = self.current.update(end).finalize();
            self.part(hash);
            data = rest;
        }
        self.current.update(data);
        self.room = self.room.saturating_sub(data.len() as u64);
    }

    /// A complete part has this checksum.
    fn part(&mut self, hash: Hash) {
        self.parts.update(hash.as_bytes());
        self.current.reset();
        self.room = self.part;
    }

    fn end(mut self) -> Sum {
        if self.part == 0 {
            return Sum::whole(self.current.finalize());
        }
        if self.room < self.part {
            let last = self.current.finalize();
            self.part(last);
        }
        Sum { part: self.part, hash: self.parts.finalize() }
    }
}

/// Checksum of what a storage really has in a file, and not of what some cache remembers, as far
/// as that is possible. Fails with [`Error::Stale`] if it is not this version any more. What was
/// read counts as progress.
pub fn stored(st: &dyn Storage, rel: &str, version: &Entry, part: u64, buf: &mut Buffer, ctl: &Control) -> Result<Sum> {
    let mut read = 0;
    let look = || match st.caps().checks_reads {
        true => Ok(()),
        false => ensure_unchanged(st, rel, Some(version)).map(drop),
    };
    let sum = look().and_then(|()| contents(st, rel, version, part, buf, ctl, &mut read)).and_then(|sum| look().map(|()| sum));
    if sum.is_err() {
        ctl.take_back(read);
    }
    sum
}

fn contents(st: &dyn Storage, rel: &str, version: &Entry, part: u64, buf: &mut Buffer, ctl: &Control, read: &mut u64) -> Result<Sum> {
    let shown = |e| Error::io(e, rel);
    let mut sum = Adder::new(part);
    if let Some(path) = st.local_path(rel) {
        let file = PartFile::open_source(&path, true).map_err(shown)?;
        loop {
            ctl.check()?;
            let piece = buf.all();
            let n = file.read_at(*read, piece).map_err(shown)?;
            sum.add(&piece[..n]);
            *read += n as u64;
            ctl.pace(n as u64)?;
            if n < piece.len() {
                break;
            }
        }
    } else if part > 0 {
        // Without sending anything, if the storage can do it by itself.
        while *read < version.size {
            let len = part.min(version.size - *read);
            let Some(hash) = st.hash_stored(rel, version, *read, len, ctl)? else { break };
            sum.part(hash);
            *read += len;
            ctl.skip(len);
        }
    } else if let Some(hash) = st.hash_stored(rel, version, 0, version.size, ctl)? {
        *read = version.size;
        ctl.skip(version.size);
        return Ok(Sum::whole(hash));
    }
    if *read == 0 && st.local_path(rel).is_none() {
        let mut data = st.read(rel, Some(version), ctl)?.data;
        loop {
            ctl.check()?;
            let piece = buf.all();
            let n = match data.read(piece) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) if ctl.is_cancelled() => return Err(Error::Cancelled),
                Err(e) => return Err(shown(e)),
            };
            sum.add(&piece[..n]);
            *read += n as u64;
            ctl.pace(n as u64)?;
        }
    }
    if *read != version.size {
        return Err(Error::Stale(rel.into()));
    }
    Ok(sum.end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_does_not_matter_in_which_pieces_the_data_arrive() {
        let data: Vec<u8> = (0..100_000u32).flat_map(u32::to_le_bytes).collect();
        for part in [0u64, 4096, 65_536, 400_000, 1_000_000] {
            let of = |piece: usize| {
                let mut a = Adder::new(part);
                data.chunks(piece).for_each(|c| a.add(c));
                a.end()
            };
            let whole = of(data.len());
            for piece in [1000, 4096, 5000, 65_536, 300_000] {
                assert_eq!(of(piece), whole, "parts of {part}, pieces of {piece}");
            }
            if part == 0 {
                assert_eq!(whole, Sum::whole(blake3::hash(&data)));
            } else {
                // The same as after copying in parts.
                let parts: Vec<Hash> = data.chunks(part as usize).map(blake3::hash).collect();
                assert_eq!(whole, Sum::of_parts(part, &parts));
            }
        }
        assert_eq!(Adder::new(4096).end(), Sum::of_parts(4096, &[]));
    }
}
