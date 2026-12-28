//! Reading and writing parts of files that the operating system can open.

use super::native::{self, PartFile, Seen, ALIGNMENT};
use super::parts::{Buffer, Pace, PartReader, PartWriter};
use crate::error::{Error, Result};
use crate::storage::{Entry, Unfinished};
use std::io;
use std::path::{Path, PathBuf};

fn failed(e: io::Error, path: &Path) -> Error {
    Error::io(e, path.display().to_string().trim_start_matches(r"\\?\"))
}

/// `unbuffered` goes around the cache of the operating system. That saves memory and processor
/// time with fast disks and large files.
pub fn reader(path: &Path, unbuffered: bool) -> Result<Box<dyn PartReader>> {
    let file = PartFile::open_source(path, unbuffered).map_err(|e| failed(e, path))?;
    Ok(Box::new(LocalReader { path: path.into(), file, unbuffered }))
}

/// Create a file with its full size, whose parts can then be written in any order, or continue
/// with one that must be there already.
pub fn unfinished(path: &Path, meta: &Entry, unbuffered: bool, again: bool) -> Result<Box<dyn Unfinished>> {
    if !again {
        PartFile::create(path, meta.size).map_err(|e| failed(e, path))?;
    } else if std::fs::metadata(path).map_err(|e| failed(e, path))?.len() != meta.size {
        // Not the file that was begun.
        return Err(Error::Stale(path.display().to_string().trim_start_matches(r"\\?\").into()));
    }
    Ok(Box::new(LocalUnfinished { path: path.into(), like: meta.into(), unbuffered }))
}

struct LocalUnfinished {
    path: PathBuf,
    like: Seen,
    unbuffered: bool,
}

impl Unfinished for LocalUnfinished {
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        let file = PartFile::open_target(&self.path, self.unbuffered).map_err(|e| failed(e, &self.path))?;
        Ok(Box::new(LocalWriter { path: self.path.clone(), file, unbuffered: self.unbuffered, tail: None, check: None }))
    }
    fn finish(&self, _over: Option<&Entry>) -> Result<Option<Entry>> {
        native::dress_path(&self.path, &self.like).map_err(|e| failed(e, &self.path))?;
        Ok(None)
    }
}

struct LocalReader {
    path: PathBuf,
    file: PartFile,
    unbuffered: bool,
}

impl PartReader for LocalReader {
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        read(&self.file, self.unbuffered, at, buf, &self.path, pace)
    }
}

/// Size of a request.
fn most(unbuffered: bool, pace: &Pace) -> usize {
    if unbuffered {
        pace.unbuffered_slice()
    } else {
        pace.slice()
    }
}

fn read(file: &PartFile, unbuffered: bool, mut at: u64, buf: &mut [u8], path: &Path, pace: &mut Pace) -> Result<()> {
    for piece in buf.chunks_mut(most(unbuffered, pace)) {
        fill(file, unbuffered, at, piece, path)?;
        at += piece.len() as u64;
        pace.moved(piece.len())?;
    }
    Ok(())
}

/// Read exactly as much as asked for. Unbuffered access works in whole sectors only, so the
/// end of a file takes a detour through a buffer of its own.
fn fill(file: &PartFile, unbuffered: bool, at: u64, buf: &mut [u8], path: &Path) -> Result<()> {
    let whole = if unbuffered { buf.len() / ALIGNMENT * ALIGNMENT } else { buf.len() };
    let (body, tail) = buf.split_at_mut(whole);
    let mut got = if body.is_empty() { 0 } else { file.read_at(at, body).map_err(|e| failed(e, path))? };
    if !tail.is_empty() && got == whole {
        let mut sector = Buffer::new(ALIGNMENT);
        let sector = sector.all();
        let n = file.read_at(at + whole as u64, sector).map_err(|e| failed(e, path))?.min(tail.len());
        tail[..n].copy_from_slice(&sector[..n]);
        got += n;
    }
    if got != whole + tail.len() {
        return Err(Error::Stale(path.display().to_string().trim_start_matches(r"\\?\").into()));
    }
    Ok(())
}

struct LocalWriter {
    path: PathBuf,
    file: PartFile,
    unbuffered: bool,
    /// For the end of the file, which does not fill a sector.
    tail: Option<PartFile>,
    /// For reading back past the cache.
    check: Option<PartFile>,
}

impl LocalWriter {
    fn write(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        let whole = if self.unbuffered { data.len() / ALIGNMENT * ALIGNMENT } else { data.len() };
        let (body, rest) = data.split_at(whole);
        if !body.is_empty() {
            self.file.write_at(at, body)?;
        }
        if !rest.is_empty() {
            let tail = match self.tail.take() {
                Some(t) => t,
                None => PartFile::open_target(&self.path, false)?,
            };
            tail.write_at(at + whole as u64, rest)?;
            self.tail = Some(tail);
        }
        Ok(())
    }
}

impl PartWriter for LocalWriter {
    fn write_part(&mut self, _number: usize, mut at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
        for piece in data.chunks(most(self.unbuffered, pace)) {
            self.write(at, piece).map_err(|e| failed(e, &self.path))?;
            at += piece.len() as u64;
            pace.moved(piece.len())?;
        }
        Ok(())
    }

    fn read_back(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        let check = match self.check.take() {
            Some(c) => c,
            None => PartFile::open_source(&self.path, true).map_err(|e| failed(e, &self.path))?,
        };
        let done = read(&check, true, at, buf, &self.path, pace);
        self.check = Some(check);
        done
    }

    fn flush(&mut self) -> Result<()> {
        self.file.flush().map_err(|e| failed(e, &self.path))
    }
}
