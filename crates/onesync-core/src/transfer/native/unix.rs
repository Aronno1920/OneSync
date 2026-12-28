//! What Linux and macOS offer for moving files.

use super::{Seen, Whole};
use crate::error::{Error, Result};
use crate::storage::{attr, Control};
use crate::transfer::facts::{Medium, Place};
use crate::transfer::parts::Buffer;
use blake3::{Hash, Hasher};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

fn failed(e: io::Error, path: &Path) -> Error {
    Error::io(e, path.display())
}

fn seen(md: &fs::Metadata) -> Seen {
    let mtime = md.mtime().saturating_mul(1_000_000_000).saturating_add(md.mtime_nsec());
    Seen { size: md.len(), mtime, attrs: attr::of_mode(md.permissions().mode()) }
}

pub fn look(f: &File) -> io::Result<Seen> {
    Ok(seen(&f.metadata()?))
}

fn set_time(f: &File, ns: i64) -> io::Result<()> {
    let d = Duration::from_nanos(ns.unsigned_abs());
    f.set_modified(if ns >= 0 { UNIX_EPOCH + d } else { UNIX_EPOCH - d })
}

/// Apply the time and permissions of the original to a finished copy.
pub fn dress(f: &File, like: &Seen) -> io::Result<()> {
    if let Some(mode) = attr::mode(like.attrs) {
        f.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    set_time(f, like.mtime)
}

/// The same for a copy that is not open, and give it the right size.
pub fn dress_path(path: &Path, like: &Seen) -> io::Result<()> {
    let f = File::options().write(true).open(path)?;
    if f.metadata()?.len() != like.size {
        f.set_len(like.size)?;
    }
    dress(&f, like)
}

/// Open a finished copy again, to hand it to the disk.
pub fn open_copy(path: &Path) -> io::Result<Whole> {
    let file = File::open(path)?;
    let seen = look(&file)?;
    Ok(Whole { file, seen })
}

/// Permissions of a file do not keep anybody from replacing or deleting it here.
pub fn make_writable(_path: &Path) {}

/// Wait until the contents of all these files are really stored.
pub fn flush_all(files: &[&File]) -> io::Result<()> {
    files.iter().try_for_each(|f| f.sync_data())
}

/// Checksum of what is stored. Linux and macOS have no simple way around their file cache.
pub fn hash_stored(path: &Path, buf: &mut Buffer, ctl: &Control) -> Result<Hash> {
    let file = PartFile::open_source(path, true).map_err(|e| failed(e, path))?;
    let mut hash = Hasher::new();
    let mut at = 0;
    loop {
        ctl.check()?;
        let piece = buf.all();
        let n = file.read_at(at, piece).map_err(|e| failed(e, path))?;
        hash.update(&piece[..n]);
        at += n as u64;
        if n < piece.len() {
            return Ok(hash.finalize());
        }
    }
}

/// Give a finished copy its final name. Without `replace` this fails if the name is taken.
pub fn publish(_file: &File, from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(from, to)
    } else {
        rename_new(from, to)
    }
}

pub fn copy_whole(from: &Path, to: &Path, expected: &Seen, buf: &mut Vec<u8>, ctl: &Control) -> Result<Option<Whole>> {
    ctl.check()?;
    let mut src = File::open(from).map_err(|e| failed(e, from))?;
    let md = src.metadata().map_err(|e| failed(e, from))?;
    let before = seen(&md);
    if !md.is_file() || !before.same_version(expected) {
        return Ok(None);
    }
    buf.clear();
    buf.reserve_exact(before.size as usize + 1);
    Read::by_ref(&mut src).take(before.size + 1).read_to_end(buf).map_err(|e| failed(e, from))?;
    let after = look(&src).map_err(|e| failed(e, from))?;
    if buf.len() as u64 != before.size || !after.same_version(&before) {
        return Err(Error::Stale(from.display().to_string()));
    }
    write_whole(to, buf, &before).map(Some).map_err(|e| failed(e, to))
}

/// Write a small file under a temporary name. Nothing is left of it if that fails.
pub fn write_whole(to: &Path, data: &[u8], like: &Seen) -> io::Result<Whole> {
    let mut dst = File::options().read(true).write(true).create_new(true).open(to)?;
    match dst.write_all(data).and_then(|()| dress(&dst, like)).and_then(|()| look(&dst)) {
        Ok(seen) => Ok(Whole { file: dst, seen }),
        Err(e) => {
            let _ = fs::remove_file(to);
            Err(e)
        }
    }
}

/// Copy inside the kernel where it can do that, so that the data never reaches this program.
/// Counts its progress and returns how much that was.
pub fn copy_system(from: &Path, to: &Path, _unbuffered: bool, ctl: &Control) -> Result<u64> {
    ctl.check()?;
    let src = File::open(from).map_err(|e| failed(e, from))?;
    let md = src.metadata().map_err(|e| failed(e, from))?;
    let dst = File::create(to).map_err(|e| failed(e, to))?;
    let mut done = 0;
    let copied = (|| {
        while let Some(n) = step(&src, &dst, done).map_err(|e| failed(e, from))? {
            done += n;
            ctl.pace(n)?;
        }
        dress(&dst, &seen(&md)).map_err(|e| failed(e, to))?;
        Ok(done)
    })();
    if copied.is_err() {
        ctl.take_back(done);
    }
    copied
}

/// Copy the next piece. `None` at the end.
fn step(src: &File, dst: &File, at: u64) -> io::Result<Option<u64>> {
    const PIECE: usize = 8 << 20;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let (mut a, mut b) = (at as i64, at as i64);
        // SAFETY: valid descriptors and offsets.
        let n = unsafe { libc::copy_file_range(src.as_raw_fd(), &mut a, dst.as_raw_fd(), &mut b, PIECE, 0) };
        if n > 0 {
            return Ok(Some(n as u64));
        }
        let e = io::Error::last_os_error();
        let unsupported = [libc::ENOSYS, libc::EXDEV, libc::EINVAL, libc::EOPNOTSUPP, libc::EPERM];
        if n < 0 && !e.raw_os_error().is_some_and(|c| unsupported.contains(&c)) {
            return Err(e);
        }
        // Zero is the end of the file, but some virtual file systems return it for files with
        // contents, so ordinary reading has the last word.
    }
    let mut buf = vec![0u8; PIECE.min(1 << 20)];
    let n = src.read_at(&mut buf, at)?;
    dst.write_all_at(&buf[..n], at)?;
    Ok((n > 0).then_some(n as u64))
}

pub fn copy_clone(from: &Path, to: &Path, expected: &Seen, ctl: &Control) -> Result<Option<Whole>> {
    ctl.check()?;
    let src = File::open(from).map_err(|e| failed(e, from))?;
    let before = look(&src).map_err(|e| failed(e, from))?;
    if !before.same_version(expected) {
        return Ok(None);
    }
    if !clone(&src, from, to) {
        let _ = fs::remove_file(to);
        return Ok(None);
    }
    let finished = (|| {
        let file = File::options().read(true).write(true).open(to).map_err(|e| failed(e, to))?;
        let seen = dress(&file, &before).and_then(|()| look(&file)).map_err(|e| failed(e, to))?;
        if !look(&src).map_err(|e| failed(e, from))?.same_version(&before) {
            return Err(Error::Stale(from.display().to_string()));
        }
        Ok(Some(Whole { file, seen }))
    })();
    if finished.is_err() {
        let _ = fs::remove_file(to);
    }
    finished
}
#[cfg(any(target_os = "linux", target_os = "android"))]
fn clone(src: &File, _from: &Path, to: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(dst) = File::options().write(true).create_new(true).open(to) else { return false };
    // SAFETY: valid descriptors.
    unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE as _, src.as_raw_fd()) == 0 }
}

#[cfg(target_os = "macos")]
fn clone(_src: &File, from: &Path, to: &Path) -> bool {
    let (Some(a), Some(b)) = (c_path(from), c_path(to)) else { return false };
    // SAFETY: both paths are null-terminated.
    unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), 0) == 0 }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
fn clone(_src: &File, _from: &Path, _to: &Path) -> bool {
    false
}

fn c_path(p: &Path) -> Option<CString> {
    CString::new(p.as_os_str().as_bytes()).ok()
}

/// Rename without ever replacing a file that is there already.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if let (Some(a), Some(b)) = (c_path(from), c_path(to)) {
        // SAFETY: both paths are null-terminated.
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) };
        if rc == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
            return Err(e);
        }
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

pub const ALIGNMENT: usize = 4096;

pub struct PartFile(File);

impl PartFile {
    pub fn open_source(path: &Path, _unbuffered: bool) -> io::Result<Self> {
        File::open(path).map(Self)
    }

    pub fn create(path: &Path, size: u64) -> io::Result<()> {
        File::options().write(true).create_new(true).open(path)?.set_len(size)
    }

    pub fn open_target(path: &Path, _unbuffered: bool) -> io::Result<Self> {
        File::options().read(true).write(true).open(path).map(Self)
    }

    /// Fills the buffer unless the file ends before.
    pub fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            match self.0.read_at(&mut buf[done..], at + done as u64) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }

    pub fn write_at(&self, at: u64, data: &[u8]) -> io::Result<()> {
        self.0.write_all_at(data, at)
    }

    pub fn flush(&self) -> io::Result<()> {
        self.0.sync_data()
    }
}

/// Nothing gets lost here that the copy function above would keep.
pub fn is_special(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

pub fn free_memory() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
}

pub fn place(path: &Path) -> Place {
    let mut out = Place::default();
    let Some(md) = path.ancestors().find_map(|p| fs::metadata(p).ok()) else { return out };
    out.volume = format!("dev {}", md.dev());
    #[cfg(target_os = "linux")]
    linux::describe(path, md.dev(), &mut out);
    #[cfg(target_os = "macos")]
    {
        // Whether a volume can clone turns out when it is tried, at almost no cost.
        out.clones = true;
        out.medium = Medium::Flash;
    }
    let _ = Medium::Unknown;
    out
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    pub fn describe(path: &Path, dev: u64, out: &mut Place) {
        if let Some((kind, source)) = mount(path) {
            out.clones = matches!(kind.as_str(), "btrfs" | "xfs" | "bcachefs");
            if matches!(kind.as_str(), "cifs" | "smb3" | "nfs" | "nfs4") {
                out.medium = Medium::Share;
                out.device = source.trim_start_matches('/').split(['/', ':']).next().unwrap_or("").to_lowercase();
                out.file_system = kind;
                return;
            }
            out.file_system = kind;
        }
        // SAFETY: plain arithmetic on a device number.
        let (major, minor) = (libc::major(dev as _), libc::minor(dev as _));
        let base = format!("/sys/dev/block/{major}:{minor}");
        // A partition has these files in the folder of its disk.
        let read = |name: &str| {
            [format!("{base}/{name}"), format!("{base}/../{name}")].iter().find_map(|p| fs::read_to_string(p).ok())
        };
        out.medium = match (read("removable").as_deref().map(str::trim), read("queue/rotational").as_deref().map(str::trim)) {
            (Some("1"), _) => Medium::Removable,
            (_, Some("1")) => Medium::Spinning,
            (_, Some("0")) => Medium::Flash,
            _ => Medium::Unknown,
        };
    }

    /// Type and source of the file system that holds a path.
    fn mount(path: &Path) -> Option<(String, String)> {
        let real = path.ancestors().find_map(|p| fs::canonicalize(p).ok())?;
        let text = fs::read_to_string("/proc/self/mounts").ok()?;
        text.lines()
            .filter_map(|l| {
                let mut words = l.split(' ');
                let (source, at, kind) = (words.next()?, words.next()?.replace("\\040", " "), words.next()?);
                real.starts_with(&at).then(|| (at.len(), kind.to_string(), source.to_string()))
            })
            .max_by_key(|(len, _, _)| *len)
            .map(|(_, kind, source)| (kind, source))
    }
}
