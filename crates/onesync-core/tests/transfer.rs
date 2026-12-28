//! The transfer engine on real disks, and with storages that behave badly.

use onesync_core::db::Db;
use onesync_core::error::{Error, Result};
use onesync_core::model::{Cache, SpeedLimit, Transfers, Way};
use onesync_core::storage::local::LocalStorage;
use onesync_core::storage::{self, Caps, Control, Entry, Kind, Opened, Storage, Unfinished, TEMP_SUFFIX};
use onesync_core::transfer::checkpoint::Checkpoints;
use onesync_core::transfer::facts::{Machine, Medium, Place};
use onesync_core::transfer::limit::Limiter;
use onesync_core::transfer::parts::{Layout, Pace, PartReader, PartWriter};
use onesync_core::transfer::select::{Method, Route};
use onesync_core::transfer::{settle, Buffers, Mover, Order, Trace};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn local(p: &Path) -> LocalStorage {
    LocalStorage::new(p.to_str().unwrap()).unwrap()
}

/// Something that no two parts have in common.
fn data(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[(i % 3) + 1]).collect()
}

fn route(src: &dyn Storage, dst: &dyn Storage, wish: Transfers, verify: bool) -> Route {
    Route { from: src.place(), to: dst.place(), machine: Machine::now(), wish, verify }
}

/// Copy a file under the same name, from beginning to end.
fn copy(src: &dyn Storage, dst: &dyn Storage, route: &Route, rel: &str, ctl: &Control) -> Result<Entry> {
    let expected = src.stat(rel)?.unwrap();
    let mover = Mover { src, dst, route, ctl, job: "job", permissions: false };
    let order = Order { from: rel, expected: &expected, to: rel, trace: None };
    let mut b = Buffers::default();
    let staged = mover.stage(&order, &mut b)?;
    if let Some((_, e)) = settle(&[&staged], ctl, &mut b).pop() {
        return Err(e);
    }
    mover.publish(staged, &order, dst.stat(rel)?.as_ref())
}

fn leftovers(st: &dyn Storage) -> Vec<String> {
    st.list("").unwrap().into_iter().map(|e| e.name).filter(|n| n.ends_with(TEMP_SUFFIX)).collect()
}

#[test]
fn every_way_makes_the_same_copy() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (src, dst) = (local(a.path()), local(b.path()));
    let time = std::time::SystemTime::now() - Duration::from_secs(12_345);
    let sizes = [0, 1, 4095, 4096, 100_000, 1 << 20, (1 << 20) + 1, (40 << 20) + 17];
    for size in sizes {
        std::fs::write(a.path().join(size.to_string()), data(size)).unwrap();
        std::fs::File::options().write(true).open(a.path().join(size.to_string())).unwrap().set_modified(time).unwrap();
    }
    let mut seen = std::collections::HashSet::new();
    for way in [Way::Automatic, Way::System, Way::Parts, Way::Stream] {
        for (verify, cache) in [(true, Cache::Use), (false, Cache::Around), (true, Cache::Automatic)] {
            let r = route(&src, &dst, Transfers { way, cache, part_mb: 3, ..Default::default() }, verify);
            for size in sizes {
                let name = size.to_string();
                seen.insert(r.choose(size as u64).method);
                let ctl = Control::default();
                let e = copy(&src, &dst, &r, &name, &ctl).unwrap();
                let what = format!("{way:?} {size} {verify} {cache:?}");
                assert!(std::fs::read(b.path().join(&name)).unwrap() == data(size), "{what}");
                assert_eq!(e.mtime, src.stat(&name).unwrap().unwrap().mtime, "{what}");
                assert_eq!(Some(e), dst.stat(&name).unwrap(), "{what}: what it says is what is there");
                assert_eq!(ctl.bytes.load(Relaxed), size as u64, "{what}");
            }
        }
    }
    assert!([Method::Whole, Method::System, Method::Parts, Method::Stream].iter().all(|m| seen.contains(m)));
    assert!(leftovers(&dst).is_empty());
}

/// Safety rule: a file that appears at the last moment is never overwritten.
#[test]
fn nothing_is_overwritten_that_appeared_in_the_meantime() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (src, dst) = (local(a.path()), local(b.path()));
    for (way, size) in [(Way::Automatic, 10), (Way::System, 10), (Way::Parts, 5 << 20), (Way::Stream, 10)] {
        std::fs::write(a.path().join("f"), data(size)).unwrap();
        let r = route(&src, &dst, Transfers { way, ..Default::default() }, false);
        let ctl = Control::default();
        let mover = Mover { src: &src, dst: &dst, route: &r, ctl: &ctl, job: "job", permissions: false };
        let expected = src.stat("f").unwrap().unwrap();
        let order = Order { from: "f", expected: &expected, to: "f", trace: None };
        let staged = mover.stage(&order, &mut Buffers::default()).unwrap();
        assert!(!b.path().join("f").exists(), "nobody sees a copy before it is published");
        std::fs::write(b.path().join("f"), "precious").unwrap();
        assert!(matches!(mover.publish(staged, &order, None), Err(Error::Stale(_))), "{way:?}");
        assert_eq!(std::fs::read(b.path().join("f")).unwrap(), b"precious");
        assert!(leftovers(&dst).is_empty(), "{way:?}");
        assert_eq!(ctl.bytes.load(Relaxed), 0, "a copy that was given up is no progress");
        std::fs::remove_file(b.path().join("f")).unwrap();
    }
}

#[test]
fn the_speed_limit_holds_for_small_and_large_files() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (src, dst) = (local(a.path()), local(b.path()));
    std::fs::write(a.path().join("large"), data(3 << 20)).unwrap();
    (0..30).for_each(|n| std::fs::write(a.path().join(format!("small{n}")), data(100 << 10)).unwrap());
    let r = route(&src, &dst, Transfers::default(), false);
    for names in [vec!["large".to_string()], (0..30).map(|n| format!("small{n}")).collect()] {
        let limiter = Arc::new(Limiter::default());
        limiter.configure(&SpeedLimit { on: true, kb_per_sec: 2048, hours: None });
        let ctl = Control::limited(limiter);
        let began = Instant::now();
        names.iter().for_each(|n| drop(copy(&src, &dst, &r, n, &ctl).unwrap()));
        let time = began.elapsed().as_secs_f64();
        // 3 MB at 2 MB/s, a quarter of a second of which may be made up for.
        assert!((1.0..4.0).contains(&time), "{} files: {time} s", names.len());
    }
}

/// A copy in the state in which a crash or an interrupted connection leaves it.
struct Interrupted {
    a: tempfile::TempDir,
    b: tempfile::TempDir,
    db: Db,
    expected: Entry,
}

const SIZE: usize = (40 << 20) + 5;

fn interrupted() -> Interrupted {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(a.path().join("big"), data(SIZE)).unwrap();
    let db = Db::open(&a.path().join("state.db")).unwrap();
    {
        let (src, dst) = (local(a.path()), local(b.path()));
        let expected = src.stat("big").unwrap().unwrap();
        // Several parts arrive before the end.
        let dst = Slow { inner: &dst, parts_before_failure: AtomicUsize::new(5), writes: AtomicU64::new(0) };
        let r = share(route(&src, &dst, Transfers::default(), false));
        let points = Checkpoints::new(&db, "job", vec!["ra".into(), "rb".into()], vec![]);
        let ctl = Control::default();
        let mover = Mover { src: &src, dst: &dst, route: &r, ctl: &ctl, job: "job", permissions: false };
        let trace = Some(Trace { checkpoints: &points, root: 1, key: "big", source: "ra" });
        let order = Order { from: "big", expected: &expected, to: "big", trace };
        assert!(matches!(mover.stage(&order, &mut Buffers::default()), Err(Error::DeviceNotFound(_))));
        assert_eq!(ctl.bytes.load(Relaxed), 0);
        assert_eq!(leftovers(&dst).len(), 1, "it stays for the next attempt");
        return Interrupted { expected, db, a, b };
    }
}

/// Pretend that the destination is a server.
fn share(mut r: Route) -> Route {
    r.to.medium = Medium::Share;
    r
}

/// Fails for good after some parts, and counts what is written.
struct Slow<'a> {
    inner: &'a LocalStorage,
    parts_before_failure: AtomicUsize,
    writes: AtomicU64,
}

impl Interrupted {
    /// Continue, and return how many bytes had to be written.
    fn go_on(&self, expected: &Entry, verify: bool) -> u64 {
        let (src, inner) = (local(self.a.path()), local(self.b.path()));
        let dst = Slow { inner: &inner, parts_before_failure: AtomicUsize::new(usize::MAX), writes: AtomicU64::new(0) };
        let r = share(route(&src, &dst, Transfers::default(), verify));
        let found = self.db.partials("job").unwrap();
        let points = Checkpoints::new(&self.db, "job", vec!["ra".into(), "rb".into()], found);
        let ctl = Control::default();
        let mover = Mover { src: &src, dst: &dst, route: &r, ctl: &ctl, job: "job", permissions: false };
        let trace = Some(Trace { checkpoints: &points, root: 1, key: "big", source: "ra" });
        let order = Order { from: "big", expected, to: "big", trace };
        let mut b = Buffers::default();
        let staged = mover.stage(&order, &mut b).unwrap();
        assert!(settle(&[&staged], &ctl, &mut b).is_empty());
        mover.publish(staged, &order, None).unwrap();
        assert!(std::fs::read(self.b.path().join("big")).unwrap() == std::fs::read(self.a.path().join("big")).unwrap());
        assert_eq!(ctl.bytes.load(Relaxed), expected.size, "resumed parts are progress, too");
        assert!(self.db.partials("job").unwrap().is_empty(), "no checkpoint of a complete file");
        dst.writes.load(Relaxed)
    }
}

#[test]
fn an_interrupted_transfer_continues() {
    let i = interrupted();
    let kept = i.db.partials("job").unwrap().remove(0);
    let arrived = kept.hashes.iter().flatten().count() as u64 * kept.part;
    assert!(arrived >= kept.part);
    assert_eq!(i.go_on(&i.expected, false), SIZE as u64 - arrived, "nothing twice");
    assert!(leftovers(&local(i.b.path())).is_empty());
}

/// Safety rule: the comparison includes what is left of an interrupted copy.
#[test]
fn damaged_remains_are_replaced() {
    let i = interrupted();
    let kept = i.db.partials("job").unwrap().remove(0);
    let first = kept.hashes.iter().position(Option::is_some).unwrap() as u64 * kept.part;
    let path = i.b.path().join(&kept.temp);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[first as usize + 9] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let arrived = kept.hashes.iter().flatten().count() as u64 * kept.part;
    assert_eq!(i.go_on(&i.expected, true), SIZE as u64 - arrived + kept.part, "the damaged part once more");

}

/// Safety rule: a copy never gets holes because its remains are gone.
#[test]
fn remains_that_are_gone_are_not_missed() {
    // Deleted, cut off, or deleted by somebody who has left another file there.
    for what in 0..3 {
        let i = interrupted();
        let kept = i.db.partials("job").unwrap().remove(0);
        let path = i.b.path().join(&kept.temp);
        if what == 1 {
            std::fs::File::options().write(true).open(&path).unwrap().set_len(kept.part / 2).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        if what == 2 {
            std::fs::create_dir(&path).unwrap();
        }
        assert_eq!(i.go_on(&i.expected, false), SIZE as u64, "{what}");
        assert!(what == 2 || leftovers(&local(i.b.path())).is_empty());
    }
}

/// Safety rule: parts of two versions are never mixed.
#[test]
fn a_changed_original_is_transferred_from_the_beginning() {
    let i = interrupted();
    let path = i.a.path().join("big");
    let mut bytes = data(SIZE);
    bytes[0] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let time = std::time::SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    let now = local(i.a.path()).stat("big").unwrap().unwrap();
    assert_eq!(i.go_on(&now, false), SIZE as u64);
}

#[cfg(windows)]
#[test]
fn large_files_keep_their_streams_and_attributes() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (src, dst) = (local(a.path()), local(b.path()));
    std::fs::write(a.path().join("f"), data(5 << 20)).unwrap();
    // Joined as a path, the name would mean drive F.
    let note = |dir: &Path| format!("{}:note", dir.join("f").display());
    std::fs::write(note(a.path()), "stream").unwrap();
    std::fs::write(a.path().join("ro"), data(5 << 20)).unwrap();
    for name in ["f", "ro"] {
        let mut p = std::fs::metadata(a.path().join(name)).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(a.path().join(name), p).unwrap();
    }
    for way in [Way::Automatic, Way::System, Way::Parts] {
        let r = route(&src, &dst, Transfers { way, ..Default::default() }, true);
        for name in ["f", "ro"] {
            let e = copy(&src, &dst, &r, name, &Control::default()).unwrap();
            assert_eq!(e.attrs & storage::attr::READ_ONLY, storage::attr::READ_ONLY, "{way:?} {name}");
            assert!(std::fs::read(b.path().join(name)).unwrap() == data(5 << 20));
        }
        assert_eq!(std::fs::read_to_string(note(b.path())).unwrap(), "stream", "{way:?}");
    }
    assert!(leftovers(&dst).is_empty());
}

// ---------------------------------------------------------------- storages for tests

impl Storage for Slow<'_> {
    fn caps(&self) -> Caps {
        self.inner.caps()
    }
    fn display(&self) -> String {
        self.inner.display()
    }
    fn root_exists(&self) -> Result<bool> {
        self.inner.root_exists()
    }
    fn create_root(&self) -> Result<()> {
        self.inner.create_root()
    }
    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        self.inner.list(dir)
    }
    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        self.inner.stat(rel)
    }
    fn read(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Opened> {
        self.inner.read(rel, version, ctl)
    }
    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>> {
        self.inner.write(rel, data, meta, ctl)
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.inner.rename(from, to)
    }
    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        self.inner.rename_new(from, to)
    }
    fn delete_file(&self, rel: &str) -> Result<()> {
        self.inner.delete_file(rel)
    }
    fn delete_dir(&self, rel: &str) -> Result<()> {
        self.inner.delete_dir(rel)
    }
    fn create_dir(&self, rel: &str) -> Result<()> {
        self.inner.create_dir(rel)
    }
    fn place(&self) -> Place {
        self.inner.place()
    }
    fn local_path(&self, rel: &str) -> Option<std::path::PathBuf> {
        self.inner.local_path(rel)
    }
    fn unfinished(&self, rel: &str, meta: &Entry, l: Layout, un: bool, token: Option<&str>) -> Result<Option<Box<dyn Unfinished>>> {
        let inner = self.inner.unfinished(rel, meta, l, un, token)?.unwrap();
        // The writers cannot borrow, so they count somewhere else and this waits for them.
        let shared = Arc::new((AtomicUsize::new(self.parts_before_failure.load(Relaxed)), AtomicU64::new(0)));
        Ok(Some(Box::new(SlowFile { inner, shared, writes: &self.writes as *const _ as usize })))
    }
}

struct SlowFile {
    inner: Box<dyn Unfinished>,
    shared: Arc<(AtomicUsize, AtomicU64)>,
    /// Address of the counter, which outlives every transfer.
    writes: usize,
}

impl Unfinished for SlowFile {
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        Ok(Box::new(SlowWriter { inner: self.inner.writer()?, shared: self.shared.clone() }))
    }
    fn finish(&self, over: Option<&Entry>) -> Result<Option<Entry>> {
        // SAFETY: `Slow` lives until the end of the test function that made this file.
        let writes = unsafe { &*(self.writes as *const AtomicU64) };
        writes.store(self.shared.1.load(Relaxed), Relaxed);
        self.inner.finish(over)
    }
}

struct SlowWriter {
    inner: Box<dyn PartWriter>,
    shared: Arc<(AtomicUsize, AtomicU64)>,
}

impl PartWriter for SlowWriter {
    fn write_part(&mut self, number: usize, at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
        if self.shared.0.try_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_err() {
            return Err(Error::DeviceNotFound("gone".into()));
        }
        self.shared.1.fetch_add(data.len() as u64, Relaxed);
        self.inner.write_part(number, at, data, pace)
    }
    fn read_back(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        self.inner.read_back(at, buf, pace)
    }
    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
}

/// A server in memory. Either it behaves like a simple file server, or like object storage:
/// files appear all at once, and larger ones are put together from parts.
struct Server {
    objects: bool,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    uploads: Arc<Mutex<BTreeMap<String, BTreeMap<usize, Vec<u8>>>>>,
    /// Damages every file that is written.
    broken: bool,
}

impl Server {
    fn new(objects: bool) -> Self {
        Self { objects, files: Arc::default(), uploads: Arc::default(), broken: false }
    }
}

impl Storage for Server {
    fn caps(&self) -> Caps {
        let objects = self.objects;
        Caps { keeps_mtime: true, case_insensitive: false, atomic_write: objects, checks_writes: objects, checks_reads: false }
    }
    fn display(&self) -> String {
        "server".into()
    }
    fn root_exists(&self) -> Result<bool> {
        Ok(true)
    }
    fn create_root(&self) -> Result<()> {
        Ok(())
    }
    fn list(&self, _dir: &str) -> Result<Vec<Entry>> {
        let names: Vec<String> = self.files.lock().unwrap().keys().cloned().collect();
        names.iter().map(|n| Ok(self.stat(n)?.unwrap())).collect()
    }
    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        let files = self.files.lock().unwrap();
        Ok(files.get(rel).map(|d| Entry { name: rel.into(), kind: Kind::File, size: d.len() as u64, mtime: 5, attrs: 0, tag: None }))
    }
    fn read(&self, rel: &str, _: Option<&Entry>, _: &Control) -> Result<Opened> {
        let all = self.files.lock().unwrap().get(rel).cloned();
        Ok(Opened::new(Cursor::new(all.ok_or(Error::NotFound(rel.into()))?)))
    }
    fn put(&self, rel: &str, data: &[u8], _: &Entry, over: Option<&Entry>, _: &Control) -> Result<Entry> {
        assert!(self.objects, "not a storage where files appear all at once");
        storage::ensure_unchanged(self, rel, over)?;
        self.files.lock().unwrap().insert(rel.into(), data.to_vec());
        Ok(self.stat(rel)?.unwrap())
    }
    fn write(&self, rel: &str, data: &mut dyn Read, _meta: &Entry, _ctl: &Control) -> Result<Option<Entry>> {
        let mut all = Vec::new();
        data.read_to_end(&mut all).map_err(|e| Error::io(e, rel))?;
        if self.broken {
            all[0] ^= 1;
        }
        self.files.lock().unwrap().insert(rel.into(), all);
        Ok(None)
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let mut files = self.files.lock().unwrap();
        let d = files.remove(from).ok_or(Error::NotFound(from.into()))?;
        files.insert(to.into(), d);
        Ok(())
    }
    fn delete_file(&self, rel: &str) -> Result<()> {
        self.files.lock().unwrap().remove(rel).map(|_| ()).ok_or(Error::NotFound(rel.into()))
    }
    fn delete_dir(&self, _rel: &str) -> Result<()> {
        Ok(())
    }
    fn create_dir(&self, _rel: &str) -> Result<()> {
        Ok(())
    }
    fn place(&self) -> Place {
        Place { reads_parts: self.objects, writes_parts: self.objects, part: 5 << 20, connections: 4, ..Place::remote("server") }
    }
    fn part_reader(&self, rel: &str, _: &Entry, _: bool) -> Result<Option<Box<dyn PartReader>>> {
        let all = self.files.lock().unwrap().get(rel).cloned();
        Ok(self.objects.then(|| Box::new(Object(all.unwrap())) as Box<dyn PartReader>))
    }
    fn unfinished(&self, rel: &str, _: &Entry, _: Layout, _: bool, token: Option<&str>) -> Result<Option<Box<dyn Unfinished>>> {
        if !self.objects {
            return Ok(None);
        }
        let mut uploads = self.uploads.lock().unwrap();
        let id = match token {
            Some(t) if uploads.contains_key(t) => t.to_string(),
            Some(t) => return Err(Error::NotFound(t.into())),
            None => format!("upload {}", uploads.len() + 1),
        };
        uploads.entry(id.clone()).or_default();
        Ok(Some(Box::new(Upload { id, rel: rel.into(), uploads: self.uploads.clone(), files: self.files.clone() })))
    }
    fn discard(&self, rel: &str, token: &str) -> Result<()> {
        if token.is_empty() {
            assert!(rel.ends_with(TEMP_SUFFIX), "never a complete file");
            return self.delete_file(rel);
        }
        self.uploads.lock().unwrap().remove(token);
        Ok(())
    }
}

struct Object(Vec<u8>);
impl PartReader for Object {
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        buf.copy_from_slice(&self.0[at as usize..at as usize + buf.len()]);
        pace.moved(buf.len())
    }
}

struct Upload {
    id: String,
    rel: String,
    uploads: Arc<Mutex<BTreeMap<String, BTreeMap<usize, Vec<u8>>>>>,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
}

impl Unfinished for Upload {
    fn token(&self) -> String {
        self.id.clone()
    }
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        Ok(Box::new(UploadWriter(self.id.clone(), self.uploads.clone())))
    }
    fn checks_itself(&self) -> bool {
        true
    }
    fn finish(&self, over: Option<&Entry>) -> Result<Option<Entry>> {
        // It is published under its real name, not under a temporary one.
        let mut files = self.files.lock().unwrap();
        if files.contains_key(&self.rel) != over.is_some() {
            return Err(Error::Stale(self.rel.clone()));
        }
        let parts = self.uploads.lock().unwrap().remove(&self.id).unwrap();
        files.insert(self.rel.clone(), parts.into_values().flatten().collect());
        Ok(None)
    }
}

type Uploads = Arc<Mutex<BTreeMap<String, BTreeMap<usize, Vec<u8>>>>>;
struct UploadWriter(String, Uploads);
impl PartWriter for UploadWriter {
    fn write_part(&mut self, number: usize, _at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
        self.1.lock().unwrap().get_mut(&self.0).unwrap().insert(number, data.to_vec());
        pace.moved(data.len())
    }
    fn read_back(&mut self, _: u64, _: &mut [u8], _: &mut Pace) -> Result<()> {
        panic!("this storage checks everything itself")
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[test]
fn servers_of_both_kinds_get_and_return_everything() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (src, back) = (local(a.path()), local(b.path()));
    for objects in [false, true] {
        let server = Server::new(objects);
        for (size, up, down) in [(0, Method::Stream, Method::Stream), (1000, Method::Stream, Method::Stream), (20 << 20, Method::Parts, Method::Parts)] {
            let name = format!("{size}");
            std::fs::write(a.path().join(&name), data(size)).unwrap();
            let there = route(&src, &server, Transfers::default(), true);
            let here = route(&server, &back, Transfers::default(), true);
            if objects {
                assert_eq!((there.choose(size as u64).method, here.choose(size as u64).method), (up, down), "{size}");
            }
            for (from, to, r) in [(&src as &dyn Storage, &server as &dyn Storage, &there), (&server, &back, &here)] {
                let ctl = Control::default();
                let e = copy(from, to, r, &name, &ctl).unwrap();
                assert_eq!((e.size, ctl.bytes.load(Relaxed)), (size as u64, size as u64));
            }
            assert!(std::fs::read(b.path().join(&name)).unwrap() == data(size), "{size}");
        }
        assert_eq!(server.list("").unwrap().len(), 3, "no temporary names");
        // A large file that is given up at the last moment leaves the old one alone.
        std::fs::write(a.path().join("20971520"), data(21 << 20)).unwrap();
        let r = route(&src, &server, Transfers::default(), true);
        let ctl = Control::default();
        let mover = Mover { src: &src, dst: &server, route: &r, ctl: &ctl, job: "job", permissions: false };
        let expected = src.stat("20971520").unwrap().unwrap();
        let order = Order { from: "20971520", expected: &expected, to: "20971520", trace: None };
        drop(mover.stage(&order, &mut Buffers::default()).unwrap());
        assert_eq!(server.files.lock().unwrap()["20971520"].len(), 20 << 20);
        assert!(leftovers(&back).is_empty() && server.uploads.lock().unwrap().is_empty());
    }
}

/// Safety rule: damage on the way is noticed, and the old file stays.
#[test]
fn damage_is_noticed() {
    let a = tempfile::tempdir().unwrap();
    let src = local(a.path());
    std::fs::write(a.path().join("f"), data(1000)).unwrap();
    let mut server = Server::new(false);
    server.files.lock().unwrap().insert("f".into(), b"old".to_vec());
    server.broken = true;
    let ctl = Control::default();
    let e = copy(&src, &server, &route(&src, &server, Transfers::default(), true), "f", &ctl).unwrap_err();
    assert!(e.to_string().contains("copy of f"), "{e}");
    assert_eq!(*server.files.lock().unwrap(), BTreeMap::from([("f".to_string(), b"old".to_vec())]));
    // Without the comparison nobody would have noticed.
    copy(&src, &server, &route(&src, &server, Transfers::default(), false), "f", &ctl).unwrap();
}
