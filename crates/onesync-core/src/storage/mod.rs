//! Storage providers behind one blocking interface.
//!
//! Paths are relative to the root, use `/` and never start with it. The empty string is
//! the root itself.

mod http;
pub mod local;
pub mod onesync;
pub mod s3;
pub mod sftp;
pub mod webdav;

use crate::error::{Error, Result};
use crate::model::Location;
use crate::text;
use crate::transfer::facts::Place;
use crate::transfer::parts::{Buffer, Layout, PartReader, PartWriter};
use crate::transfer::{limit::Limiter, meter::Meter};
use crate::vars;
use parking_lot::{Condvar, Mutex};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Folder inside each root for versions and locks. Never synchronized.
pub const SERVICE_DIR: &str = "_ONESYNC";
/// Suffix of files that are still being written. Never synchronized.
pub const TEMP_SUFFIX: &str = ".onesync-tmp";
/// Service folders of this and similar programs, skipped at the top level of a root.
const RESERVED_DIRS: [&str; 4] = [SERVICE_DIR, "_SYNCAPP", "_sync.app", "_gsdata_"];
/// Folders that Windows maintains at the top level of a drive.
const SYSTEM_DIRS: [&str; 2] = ["$RECYCLE.BIN", "System Volume Information"];

/// Windows file attribute bits.
pub mod attr {
    pub const READ_ONLY: u32 = 0x1;
    pub const HIDDEN: u32 = 0x2;
    pub const SYSTEM: u32 = 0x4;
    pub const ARCHIVE: u32 = 0x20;
    pub const COMPRESSED: u32 = 0x800;
    pub const ENCRYPTED: u32 = 0x4000;

    /// Other systems have permissions instead. They travel in the upper half, which only those
    /// systems look at.
    pub fn of_mode(mode: u32) -> u32 {
        (mode & 0o7777) << 16 | if mode & 0o222 == 0 { READ_ONLY } else { 0 }
    }
    /// The permissions of a file on such a system, if they are known.
    pub fn mode(attrs: u32) -> Option<u32> {
        (attrs >> 16 != 0).then_some(attrs >> 16)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    /// Symbolic links, junctions, devices: reported, never followed or changed.
    Special,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Nanoseconds since the Unix epoch, UTC.
    pub mtime: i64,
    pub attrs: u32,
    /// Version identifier supplied by the storage (such as an ETag).
    pub tag: Option<String>,
}

impl Entry {
    /// Same version of the same item, as seen twice on one root.
    pub fn same_version(&self, other: &Entry) -> bool {
        self.kind == other.kind
            && (self.kind != Kind::File
                || (self.size == other.size
                    && match (&self.tag, &other.tag) {
                        (Some(a), Some(b)) => a == b,
                        _ => self.mtime == other.mtime,
                    }))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Caps {
    /// Modification times can be stored, so they can be compared between roots.
    pub keeps_mtime: bool,
    pub case_insensitive: bool,
    /// A write becomes visible all at once, so no temporary name is needed.
    pub atomic_write: bool,
    /// The storage compares a checksum of everything that it receives.
    pub checks_writes: bool,
    /// Reading a file fails if it is another version than the one that was asked for, or
    /// becomes one meanwhile. There is no need to look at it before and after.
    pub checks_reads: bool,
}

/// A file that is read from beginning to end.
pub struct Opened {
    pub data: Box<dyn Read + Send>,
    /// Modification time of the original, if the storage knows it better than its listings say.
    pub mtime: Option<i64>,
}

impl Opened {
    pub fn new(data: impl Read + Send + 'static) -> Self {
        Self { data: Box::new(data), mtime: None }
    }
}

/// Pause, stop, speed limit and progress, shared with running operations.
#[derive(Default)]
pub struct Control {
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    resumed: Condvar,
    pauses: AtomicU32,
    pub bytes: AtomicU64,
    meter: Meter,
    limiter: Option<Arc<Limiter>>,
}

impl Control {
    pub fn limited(limiter: Arc<Limiter>) -> Self {
        Self { limiter: Some(limiter), ..Default::default() }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.set_paused(false);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
    pub fn set_paused(&self, on: bool) {
        if std::mem::replace(&mut *self.paused.lock(), on) != on {
            self.pauses.fetch_add(1, Ordering::Relaxed);
        }
        self.resumed.notify_all();
    }
    pub fn is_paused(&self) -> bool {
        *self.paused.lock()
    }
    /// Changes whenever a pause begins or ends.
    pub fn pauses(&self) -> u32 {
        self.pauses.load(Ordering::Relaxed)
    }
    /// Wait while paused; fail once cancelled.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut paused = self.paused.lock();
        while *paused && !self.is_cancelled() {
            self.resumed.wait(&mut paused);
        }
        drop(paused);
        if self.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
    /// Count progress for which nothing had to be transferred.
    pub fn skip(&self, n: u64) {
        self.meter.skip(n);
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }
    /// Uncount the progress of an attempt that failed.
    pub fn take_back(&self, n: u64) {
        let _ = self.bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(n)));
    }
    /// Count bytes that were transferred. Waits while paused or above the speed limit, and
    /// fails once cancelled.
    pub fn pace(&self, n: u64) -> Result<()> {
        let total = self.bytes.fetch_add(n, Ordering::Relaxed) + n;
        self.meter.note(total);
        self.admit(n)
    }
    /// The same for bytes that are not part of the progress.
    pub fn admit(&self, n: u64) -> Result<()> {
        self.check()?;
        match &self.limiter {
            Some(l) => l.admit(n, &|| self.check()),
            None => Ok(()),
        }
    }
    /// A speed limit applies at the moment.
    pub fn is_limited(&self) -> bool {
        self.limiter.as_ref().is_some_and(|l| l.rate(chrono::Local::now()).is_some())
    }
    /// Bytes per second during the last seconds.
    pub fn rate(&self) -> u64 {
        self.meter.rate(self.bytes.load(Ordering::Relaxed))
    }
}

/// A file that is being put together from parts.
pub trait Unfinished: Send + Sync {
    /// What the storage needs to continue after an interruption. Empty if the name is enough.
    fn token(&self) -> String {
        String::new()
    }
    fn writer(&self) -> Result<Box<dyn PartWriter>>;
    /// The storage compares a checksum of every part that it receives.
    fn checks_itself(&self) -> bool {
        false
    }
    /// All parts are there: make it a complete file. The rest is as in [`Storage::put`].
    fn finish(&self, over: Option<&Entry>) -> Result<Option<Entry>>;
}

pub trait Storage: Send + Sync {
    fn caps(&self) -> Caps;
    fn display(&self) -> String;

    /// `Ok(false)` when the root folder does not exist but could be created. An
    /// unreachable device or server is an error.
    fn root_exists(&self) -> Result<bool>;
    fn create_root(&self) -> Result<()>;

    fn list(&self, dir: &str) -> Result<Vec<Entry>>;
    fn stat(&self, rel: &str) -> Result<Option<Entry>>;
    /// `version` is the one that is wanted, see [`Caps::checks_reads`].
    fn read(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Opened>;
    /// Create or overwrite exactly `rel` and apply `meta.mtime` where possible. Returns what
    /// a listing will show, if that is known without asking.
    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>>;
    /// The same for a small file on a storage where it becomes visible all at once. `over` is
    /// the version that it may replace. Without it, or if there is another version by now, this
    /// must fail with [`Error::Stale`].
    fn put(&self, _rel: &str, _data: &[u8], _meta: &Entry, _over: Option<&Entry>, _ctl: &Control) -> Result<Entry> {
        Err(Error::other(text!("error.internal")))
    }
    /// Replaces an existing file at `to`.
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    /// Must fail with [`Error::Stale`] if there is something at `to` already.
    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        if self.stat(to)?.is_some() {
            return Err(Error::Stale(to.to_string()));
        }
        self.rename(from, to)
    }
    /// Copy a file within the storage, with the same rule for `to`. `false` if the storage
    /// cannot do that by itself.
    fn copy_new(&self, _from: &str, _to: &str) -> Result<bool> {
        Ok(false)
    }
    fn delete_file(&self, rel: &str) -> Result<()>;
    /// Must fail when the folder is not empty.
    fn delete_dir(&self, rel: &str) -> Result<()>;
    fn create_dir(&self, rel: &str) -> Result<()>;

    /// What the place is like, for choosing the way of transferring.
    fn place(&self) -> Place {
        Place::remote(&self.display())
    }
    /// Everything in the storage, folder by folder, for storages that are asked once for
    /// everything instead of once for every folder. `seen` hears about the number of files.
    fn tree(&self, _ctl: &Control, _seen: &dyn Fn(usize)) -> Result<Option<HashMap<String, Vec<Entry>>>> {
        Ok(None)
    }
    /// Read a file at any position. `None` if the storage only reads from the beginning.
    /// `unbuffered` asks not to use the cache of the operating system.
    fn part_reader(&self, _rel: &str, _version: &Entry, _unbuffered: bool) -> Result<Option<Box<dyn PartReader>>> {
        Ok(None)
    }
    /// Begin a file that is written in parts, or continue one with the token it had. `None` if
    /// the storage only writes from beginning to end.
    fn unfinished(
        &self,
        _rel: &str,
        _meta: &Entry,
        _layout: Layout,
        _unbuffered: bool,
        _token: Option<&str>,
    ) -> Result<Option<Box<dyn Unfinished>>> {
        Ok(None)
    }
    /// Give up a file that was not finished. It can never be mistaken for a complete one, which
    /// its name shows, or else its token.
    fn discard(&self, rel: &str, _token: &str) -> Result<()> {
        if rel.ends_with(TEMP_SUFFIX) {
            self.delete_file(rel)
        } else {
            Ok(())
        }
    }

    /// Checksum of a file, if the storage can calculate it by itself.
    fn hash(&self, _rel: &str, _version: Option<&Entry>, _ctl: &Control) -> Result<Option<blake3::Hash>> {
        Ok(None)
    }

    /// Checksum of a part of a file, read from the disk and not from a cache, if the storage can
    /// calculate it by itself.
    fn hash_stored(&self, _rel: &str, _version: &Entry, _at: u64, _len: u64, _ctl: &Control) -> Result<Option<blake3::Hash>> {
        Ok(None)
    }

    /// Real path, when the root is reachable through the operating system.
    fn local_path(&self, _rel: &str) -> Option<PathBuf> {
        None
    }
    fn free_space(&self) -> Option<u64> {
        None
    }
    /// Hide the service folder where the storage has such a concept.
    fn hide(&self, _rel: &str) {}

    fn create_dir_all(&self, rel: &str) -> Result<()> {
        if rel.is_empty() {
            return Ok(());
        }
        match self.stat(rel)? {
            Some(e) if e.kind == Kind::Folder => Ok(()),
            Some(_) => Err(Error::other(text!("error.file_in_the_way", path = rel))),
            None => {
                self.create_dir_all(parent(rel))?;
                match self.create_dir(rel) {
                    Ok(()) => Ok(()),
                    // Another copy thread may have created it in the meantime.
                    Err(e) => match self.stat(rel) {
                        Ok(Some(x)) if x.kind == Kind::Folder => Ok(()),
                        _ => Err(e),
                    },
                }
            }
        }
    }
}

pub type SharedStorage = Arc<dyn Storage>;

/// Folders of one storage that are known to exist, so that nobody has to ask for them again
/// with every file.
#[derive(Default)]
pub struct Folders(Mutex<HashSet<String>>);

impl Folders {
    /// Create a folder unless it is known to exist. Returns `true` when it was not known.
    pub fn make(&self, st: &dyn Storage, dir: &str) -> Result<bool> {
        if dir.is_empty() || self.0.lock().contains(dir) {
            return Ok(false);
        }
        st.create_dir_all(dir)?;
        self.0.lock().insert(dir.to_string());
        Ok(true)
    }
    /// It turned out that a folder is missing, and with it everything inside.
    pub fn forget(&self, dir: &str) {
        self.0.lock().retain(|d| !d.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')));
    }
}

/// Fails unless `rel` is still the version that was seen during the analysis, or still absent.
/// Returns what is there.
pub fn ensure_unchanged(st: &dyn Storage, rel: &str, expected: Option<&Entry>) -> Result<Option<Entry>> {
    let now = st.stat(rel)?;
    let same = |now: &Option<Entry>| match (now, expected) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same_version(b),
        _ => false,
    };
    if same(&now) {
        return Ok(now);
    }
    // Directory listings on NTFS can lag behind for hard-linked files. The plan was made
    // from a listing, so compare with a listing before giving up.
    if now.is_some() && expected.is_some() {
        let listed = st.list(parent(rel))?.into_iter().find(|e| e.name == file_name(rel));
        if same(&listed) {
            return Ok(listed);
        }
    }
    Err(Error::Stale(rel.to_string()))
}

/// The file server and the account on it, if a folder has one of its own. Windows allows only one
/// account at a time for each server.
pub fn logon(location: &Location) -> Option<(String, String)> {
    let Location::Folder { path, login, .. } = location else { return None };
    let server = path.trim().strip_prefix(r"\\")?.split('\\').next()?;
    (!login.is_empty()).then(|| (server.to_lowercase(), login.to_lowercase()))
}

/// The accounts that running jobs use on file servers.
static USED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// As long as this exists, nobody closes the connections with these accounts.
pub struct Logons(Vec<(String, String)>);

impl Logons {
    pub fn of<'a>(locations: impl IntoIterator<Item = &'a Location>) -> Self {
        let all: Vec<_> = locations.into_iter().filter_map(logon).collect();
        USED.lock().extend(all.iter().cloned());
        Self(all)
    }
}

impl Drop for Logons {
    fn drop(&mut self) {
        let mut used = USED.lock();
        for x in &self.0 {
            if let Some(n) = used.iter().position(|u| u == x) {
                used.swap_remove(n);
            }
        }
    }
}

/// A running job uses another account on this server.
#[cfg(windows)]
fn is_used_otherwise(server: &str, login: &str) -> bool {
    let (server, login) = (server.to_lowercase(), login.to_lowercase());
    USED.lock().iter().any(|(s, l)| *s == server && *l != login)
}

/// Connect to the place a job's folder points to. Also returns the identity of the place,
/// which sync records are bound to.
pub fn open(location: &Location, now: chrono::DateTime<chrono::Local>) -> Result<(SharedStorage, String)> {
    let storage: SharedStorage = match location {
        Location::Folder { path, login, password } => {
            let path = vars::expand_path(path, now)?;
            if !login.is_empty() && path.starts_with(r"\\") {
                local::connect_share(&path, login, password)?;
            }
            let wanted = local::LocalStorage::new(&path)?;
            if let Some(share) = local::behind_letter(&path) {
                // The records belong to the path in the settings, whichever way leads there.
                return Ok((Arc::new(local::LocalStorage::new(&share)?), wanted.display().to_lowercase()));
            }
            Arc::new(wanted)
        }
        Location::Removable { path, serial, label } => {
            let drive = local::drives().into_iter().find(|d| d.serial.eq_ignore_ascii_case(serial));
            let drive = drive.ok_or_else(|| {
                Error::DeviceNotFound(text!("error.connect_drive", label = label.as_str(), serial = serial.as_str()))
            })?;
            let inside = vars::expand_path(path, now)?;
            let inside = inside.trim_start_matches(['\\', '/']);
            let st = local::LocalStorage::new(&format!("{}{inside}", drive.path))?;
            // The drive letter may change from one connection to the next.
            return Ok((Arc::new(st), format!("removable:{serial}:{inside}").to_lowercase()));
        }
        Location::Sftp { host, port, path, login, password, key_file, host_key } => {
            let server = sftp::Server {
                host: host.trim().into(),
                port: *port,
                login: login.trim().into(),
                password: password.clone(),
                key_file: vars::expand_path(key_file.trim(), now)?,
                host_key: host_key.clone(),
            };
            Arc::new(sftp::SftpStorage::open(server, &vars::expand_path(path, now)?)?)
        }
        Location::Webdav { url, login, password } => {
            Arc::new(webdav::WebdavStorage::open(&vars::expand_path(url, now)?, login.trim(), password)?)
        }
        Location::S3 { endpoint, region, bucket, prefix, access_key, secret_key, path_style } => {
            Arc::new(s3::S3Storage::open(s3::Account {
                endpoint: endpoint.trim().into(),
                region: region.trim().into(),
                bucket: bucket.trim().into(),
                prefix: vars::expand_path(prefix, now)?,
                access_key: access_key.trim().into(),
                secret_key: secret_key.trim().into(),
                path_style: *path_style,
            })?)
        }
        Location::Onesync { host, port, folder, code } => Arc::new(onesync::OneSyncStorage::open(onesync::Server {
            host: host.trim().into(),
            port: *port,
            folder: vars::expand_path(folder, now)?,
            code: code.clone(),
        })?),
        // Not even the one with encryption offers a safe way to check what has arrived.
        Location::Ftp { .. } => return Err(Error::other(text!("error.not_supported", place = location.display()))),
    };
    let identity = storage.display();
    let identity = if storage.caps().case_insensitive { identity.to_lowercase() } else { identity };
    Ok((storage, identity))
}

pub fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(p, _)| p)
}

pub fn file_name(rel: &str) -> &str {
    rel.rsplit_once('/').map_or(rel, |(_, n)| n)
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Name for a copy in progress. Its beginning tells the copies of a job on this computer from
/// those of other jobs and computers.
pub fn temp_name(job: &str) -> String {
    format!("{}{}{TEMP_SUFFIX}", temp_prefix(job), uuid::Uuid::new_v4().simple())
}

pub fn temp_prefix(job: &str) -> String {
    let id = blake3::hash(format!("{}/{job}", vars::computer_name()).as_bytes());
    format!("{}-", &id.to_hex()[..12])
}

/// Names that never take part in synchronization.
pub fn is_reserved(dir: &str, name: &str) -> bool {
    name.ends_with(TEMP_SUFFIX)
        || (dir.is_empty()
            && RESERVED_DIRS.iter().chain(&SYSTEM_DIRS).any(|r| r.eq_ignore_ascii_case(name)))
}

/// Refuse names that could leave the root or have a special meaning. Listings from remote
/// servers are not trusted.
pub fn check_rel(rel: &str) -> Result<()> {
    let bad = |c: &str| {
        c.is_empty()
            || c == "."
            || c == ".."
            || c.contains('\0')
            || (cfg!(windows)
                && (c.chars().any(|ch| ch.is_control() || r#"\:*?"<>|"#.contains(ch)) || is_device_name(c)))
    };
    if !rel.is_empty() && rel.split('/').any(bad) {
        return Err(Error::other(text!("error.bad_name", path = rel)));
    }
    Ok(())
}

fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// Checksum of a file, as the storage hands it out.
pub fn checksum(st: &dyn Storage, rel: &str, ctl: &Control) -> Result<blake3::Hash> {
    checksum_of(st, rel, None, ctl)
}

/// The same for a certain version. It is found faster if the size is known.
pub fn checksum_of(st: &dyn Storage, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<blake3::Hash> {
    if let Some(h) = st.hash(rel, version, ctl)? {
        return Ok(h);
    }
    let mut hash = blake3::Hasher::new();
    let mut data = Tap::uncounted(st.read(rel, version, ctl)?.data, ctl);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match data.read(&mut buf) {
            Ok(0) => return Ok(hash.finalize()),
            Ok(n) => hash.update(&buf[..n]),
            Err(_) if ctl.is_cancelled() => return Err(Error::Cancelled),
            Err(e) => return Err(Error::io(e, rel)),
        };
    }
}

/// Reads a stream while heeding pause, stop and speed limit.
pub struct Tap<'a> {
    from: Box<dyn Read + Send + 'a>,
    ctl: &'a Control,
    hash: Option<blake3::Hasher>,
    /// Counted as progress so far.
    counted: Option<u64>,
}

impl<'a> Tap<'a> {
    pub fn uncounted(from: Box<dyn Read + Send + 'a>, ctl: &'a Control) -> Self {
        Self { from, ctl, hash: None, counted: None }
    }
    /// What is read is progress, and it goes into a checksum if that is wanted.
    pub fn counted(from: Box<dyn Read + Send + 'a>, ctl: &'a Control, hash: bool) -> Self {
        Self { from, ctl, hash: hash.then(blake3::Hasher::new), counted: Some(0) }
    }
    pub fn progress(&self) -> u64 {
        self.counted.unwrap_or(0)
    }
    pub fn hash(&self) -> Option<blake3::Hash> {
        self.hash.as_ref().map(blake3::Hasher::finalize)
    }
}

impl Read for Tap<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        const LIMITED: usize = 64 << 10;
        let most = if self.ctl.is_limited() { buf.len().min(LIMITED) } else { buf.len() };
        let n = self.from.read(&mut buf[..most])?;
        if let Some(h) = &mut self.hash {
            h.update(&buf[..n]);
        }
        let go_on = match &mut self.counted {
            Some(c) => {
                *c += n as u64;
                self.ctl.pace(n as u64)
            }
            None => self.ctl.admit(n as u64),
        };
        // `Error::io` finds the reason again.
        go_on.map_err(std::io::Error::other)?;
        Ok(n)
    }
}

/// Copy a stream, with pause and stop support. Returns the byte count.
pub fn pump(from: &mut dyn Read, to: &mut dyn std::io::Write, ctl: &Control, what: &str) -> Result<u64> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        ctl.check()?;
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) if ctl.is_cancelled() => return Err(Error::Cancelled),
            Err(e) => return Err(Error::io(e, what)),
        };
        to.write_all(&buf[..n]).map_err(|e| Error::io(e, what))?;
        total += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_are_refused() {
        for bad in ["../x", "a/../../b", "a//b", "/abs", ".", "a/./b", "nul\0"] {
            assert!(check_rel(bad).is_err(), "{bad:?}");
        }
        assert!(check_rel("").is_ok());
        assert!(check_rel("a/b c/ü.txt").is_ok());
        assert!(check_rel("console/com10.txt").is_ok());
        if cfg!(windows) {
            for bad in ["a:stream", "C:/x", r"a\..\b", "NUL", "com1.txt", "x?"] {
                assert!(check_rel(bad).is_err(), "{bad:?}");
            }
        }
    }

    #[test]
    fn reserved_names() {
        assert!(is_reserved("", "_onesync"));
        assert!(is_reserved("", "_SYNCAPP"));
        assert!(!is_reserved("sub", "_SYNCAPP"));
        assert!(is_reserved("sub", "a.txt.123.onesync-tmp"));
        assert!(!is_reserved("", "a.txt"));
    }
}
