//! Files to be copied: the same ones on every computer, and nothing that could be compressed.

use onesync_core::transfer::native;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// A folder of our own inside one that somebody else has chosen. Disappears with everything in it.
pub struct Area(pub PathBuf);

impl Area {
    pub fn new(inside: &Path, name: &str) -> io::Result<Self> {
        let dir = inside.join(format!("onesync-bench-{}-{name}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        if let Err(e) = remove(&self.0) {
            eprintln!("Please delete {} yourself: {e}", self.0.display());
        }
    }
}

/// Virus scanners and the search index may still be looking at files that have just been written.
pub fn remove(dir: &Path) -> io::Result<()> {
    for _ in 0..20 {
        match fs::remove_dir_all(dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(std::time::Duration::from_millis(250)),
            _ => return Ok(()),
        }
    }
    fs::remove_dir_all(dir)
}

fn fill(f: &mut File, seed: &str, size: u64) -> io::Result<()> {
    let mut numbers = blake3::Hasher::new().update(seed.as_bytes()).finalize_xof();
    let mut buf = vec![0u8; (1 << 20).min(size as usize)];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        numbers.fill(&mut buf[..n]);
        f.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

pub fn large(dir: &Path, megabytes: u64) -> io::Result<u64> {
    fs::create_dir_all(dir)?;
    let mut f = File::create(dir.join("large.bin"))?;
    fill(&mut f, "large", megabytes << 20)?;
    f.sync_all()?;
    Ok(megabytes << 20)
}

/// Sizes between 100 bytes and 100 KB, small ones more often than large ones, as they are in
/// folders with documents, pictures for the web or source code.
pub fn small(dir: &Path, count: usize) -> io::Result<u64> {
    let mut total = 0;
    for group in 0..count.div_ceil(100) {
        let sub = dir.join(format!("{:03}", group / 100)).join(format!("{:02}", group % 100));
        fs::create_dir_all(&sub)?;
        let mut open = Vec::new();
        for n in group * 100..((group + 1) * 100).min(count) {
            let seed = format!("small {n}");
            let part = u32::from_le_bytes(blake3::hash(seed.as_bytes()).as_bytes()[..4].try_into().unwrap());
            let size = (100.0 * 1000f64.powf(part as f64 / u32::MAX as f64)) as u64;
            let mut f = File::create(sub.join(format!("file {n:06}.bin")))?;
            fill(&mut f, &seed, size)?;
            open.push(f);
            total += size;
        }
        native::flush_all(&open.iter().collect::<Vec<_>>())?;
    }
    Ok(total)
}

pub fn files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                dirs.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    Ok(out)
}

/// Make the operating system forget the contents of these files, so that they are really read
/// from the disk.
pub fn forget(files: &[PathBuf]) -> io::Result<()> {
    for f in files {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const NO_BUFFERING: u32 = 0x2000_0000;
            // Whoever opens a file in this way wants what is on the disk, so that Windows
            // writes and drops what it has in its cache.
            OpenOptions::new().read(true).custom_flags(NO_BUFFERING).open(f)?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use std::os::fd::AsRawFd;
            let f = OpenOptions::new().read(true).open(f)?;
            // SAFETY: the file is open.
            unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        }
        #[cfg(target_os = "macos")]
        let _ = (f, OpenOptions::new());
    }
    Ok(())
}

/// Wait until the disk has everything that a program has written there.
pub fn store(files: &[PathBuf]) -> io::Result<()> {
    for group in files.chunks(64) {
        let open: Vec<File> = group.iter().map(|f| OpenOptions::new().write(true).open(f)).collect::<io::Result<_>>()?;
        native::flush_all(&open.iter().collect::<Vec<_>>())?;
    }
    Ok(())
}
