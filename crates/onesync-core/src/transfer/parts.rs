//! One file in several parts at the same time, with a checksum for every part.
//!
//! The checksums serve three purposes: they prove that the copy is right, they show after an
//! interruption which parts are really there, and they tell which parts of a file have
//! changed since last time.

use super::native::ALIGNMENT;
use super::retry;
use crate::error::{Error, Result};
use crate::storage::{Control, Entry};
use crate::text;
use blake3::Hash;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Reads a file at any position. Every thread gets its own.
pub trait PartReader: Send {
    /// Fills the whole buffer. A file that ends before has changed, which is an error.
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()>;
}

/// Writes an unfinished file in any order. Every thread gets its own.
pub trait PartWriter: Send {
    /// Write a whole part. Its number counts from 0 and its position is `at`.
    fn write_part(&mut self, number: usize, at: u64, data: &[u8], pace: &mut Pace) -> Result<()>;
    /// Read what was written, from the storage and not from a cache where that is possible.
    fn read_back(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()>;
    /// Checksum of what was written. Storages that can calculate it themselves need not send
    /// everything back.
    fn stored_hash(&mut self, at: u64, len: usize, buf: &mut Buffer, pace: &mut Pace) -> Result<Hash> {
        self.read_back(at, buf.get(len), pace)?;
        Ok(blake3::hash(buf.get(len)))
    }
    /// Wait until everything written so far is on the storage.
    fn flush(&mut self) -> Result<()>;
    /// Take a part over from the version that the storage has, without sending it. Fails with
    /// [`Error::Stale`] if that is not the known version any more.
    fn take_over(&mut self, _number: usize, _at: u64, _len: usize, _old: &Old) -> Result<()> {
        Err(Error::other(text!("error.internal")))
    }
}

/// The version of a file that is about to be replaced, with the checksums of its parts.
pub struct Old {
    pub rel: String,
    pub version: Entry,
    pub hashes: Vec<Option<Hash>>,
    /// Taking parts over did not work, so nobody needs to try it again.
    failed: AtomicBool,
}

impl Old {
    pub fn new(rel: &str, version: Entry, hashes: Vec<Option<Hash>>) -> Self {
        Self { rel: rel.into(), version, hashes, failed: AtomicBool::new(false) }
    }
}

/// Both ends of a transfer in parts.
pub trait Ends: Sync {
    fn reader(&self) -> Result<Box<dyn PartReader>>;
    fn writer(&self) -> Result<Box<dyn PartWriter>>;
    /// The storage compares a checksum of every part that it receives, so that reading it back
    /// would prove nothing new.
    fn checks_itself(&self) -> bool {
        false
    }
    /// Fails if the original is not the same any more. Asked after everything has been read and
    /// before anything is compared, because a mixture of two versions is not worth it.
    fn check_original(&self) -> Result<()> {
        Ok(())
    }
}

/// Writes down which parts have arrived, to be able to continue after an interruption.
pub trait Journal: Sync {
    /// Whether it is time to do so. Whoever hears `true` has to come back with [`Self::save`].
    fn is_due(&self) -> bool;
    /// Everything listed here is on the storage, not just in some cache. So it is still there
    /// after a crash, and nobody has to read it again to find out.
    fn save(&self, arrived: Vec<Option<Hash>>);
}

pub struct NoJournal;
impl Journal for NoJournal {
    fn is_due(&self) -> bool {
        false
    }
    fn save(&self, _arrived: Vec<Option<Hash>>) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub size: u64,
    /// Size of all parts but the last.
    pub part: u64,
}

impl Layout {
    pub fn new(size: u64, part: u64) -> Self {
        Self { size, part: part.max(ALIGNMENT as u64).next_multiple_of(ALIGNMENT as u64) }
    }
    pub fn count(&self) -> usize {
        self.size.div_ceil(self.part) as usize
    }
    /// Position and length.
    pub fn range(&self, n: usize) -> (u64, usize) {
        let at = n as u64 * self.part;
        (at, self.part.min(self.size - at) as usize)
    }
}

/// Makes a request heed pause, stop and speed limit, and counts its progress.
pub struct Pace<'a> {
    ctl: &'a Control,
    toll: Toll<'a>,
    moved: u64,
}

#[derive(Clone, Copy)]
enum Toll<'a> {
    /// Progress of the transfer.
    Counted(&'a AtomicU64),
    /// Uses the line, but is no progress.
    Limited,
    /// The other end has counted it already.
    Free,
}

impl<'a> Pace<'a> {
    /// For a request that is no progress.
    pub fn uncounted(ctl: &'a Control) -> Self {
        Self { ctl, toll: Toll::Limited, moved: 0 }
    }

    pub fn control(&self) -> &'a Control {
        self.ctl
    }

    /// How much to move at most before saying so. Pause, stop and speed limit take effect in
    /// between.
    pub fn slice(&self) -> usize {
        if self.ctl.is_limited() {
            64 << 10
        } else {
            4 << 20
        }
    }

    /// The same for access past the cache of the operating system. There, the size of a single
    /// request decides about the speed: the disk serves every one of them separately.
    pub fn unbuffered_slice(&self) -> usize {
        if self.ctl.is_limited() {
            self.slice()
        } else {
            64 << 20
        }
    }

    pub fn moved(&mut self, n: usize) -> Result<()> {
        let n = n as u64;
        match self.toll {
            Toll::Counted(total) => {
                total.fetch_add(n, Relaxed);
                self.moved += n;
                self.ctl.pace(n)
            }
            Toll::Limited => self.ctl.admit(n),
            Toll::Free => self.ctl.check(),
        }
    }

    /// The request failed, so everything has to be moved again.
    fn undo(&mut self) {
        if let Toll::Counted(total) = self.toll {
            total.fetch_sub(self.moved, Relaxed);
            self.ctl.take_back(self.moved);
        }
        self.moved = 0;
    }
}

pub struct Transfer<'a> {
    pub layout: Layout,
    pub workers: usize,
    /// Read every part back and compare it.
    pub verify: bool,
    /// Progress is what has been read, because reading is what takes the time.
    pub downloading: bool,
    pub ends: &'a dyn Ends,
    /// Parts that are the same in this version need not be sent.
    pub old: Option<&'a Old>,
    pub journal: &'a dyn Journal,
    /// What has arrived stays there if somebody stops the transfer.
    pub resumable: bool,
    pub ctl: &'a Control,
    /// Name of the file for messages.
    pub name: &'a str,
}

/// Memory at an address that unbuffered access accepts.
pub struct Buffer {
    data: Vec<u8>,
    start: usize,
    len: usize,
}

impl Buffer {
    pub fn new(len: usize) -> Self {
        let data = vec![0u8; len + ALIGNMENT];
        let start = data.as_ptr().align_offset(ALIGNMENT);
        Self { data, start, len }
    }
    pub fn get(&mut self, len: usize) -> &mut [u8] {
        debug_assert!(len <= self.len);
        &mut self.data[self.start..self.start + len]
    }
    pub fn all(&mut self) -> &mut [u8] {
        self.get(self.len)
    }
}

type Work<'a> = &'a (dyn Fn(usize, &mut dyn PartReader, &mut dyn PartWriter, &mut Buffer) -> Result<()> + Sync);

impl Transfer<'_> {
    /// Transfer all parts for which `known` has no checksum. The others are there from an
    /// earlier attempt. Returns the checksums of all parts.
    pub fn run(&self, known: Vec<Option<Hash>>) -> Result<Vec<Hash>> {
        let mut known = known;
        known.resize(self.layout.count(), None);
        let moved = AtomicU64::new(0);
        let result = self.attempt(known, &moved);
        if result.is_err() {
            // It has to be transferred again, or was kept and will be counted next time.
            self.ctl.take_back(moved.load(Relaxed));
        }
        result
    }

    fn attempt(&self, known: Vec<Option<Hash>>, moved: &AtomicU64) -> Result<Vec<Hash>> {
        let (resumed, missing): (Vec<usize>, Vec<usize>) = (0..known.len()).partition(|n| known[*n].is_some());
        for n in &resumed {
            let len = self.layout.range(*n).1 as u64;
            self.ctl.skip(len);
            moved.fetch_add(len, Relaxed);
        }
        let hashes = Mutex::new(known);
        let copy: Work = &|n, r, w, buf| {
            let hash = self.copy_part(n, r, w, buf, Toll::Counted(moved))?;
            hashes.lock()[n] = Some(hash);
            if self.journal.is_due() {
                let arrived = hashes.lock().clone();
                w.flush()?;
                self.journal.save(arrived);
            }
            Ok(())
        };
        let done = self.each(&missing, copy);
        if matches!(done, Err(Error::Cancelled)) && self.resumable {
            let arrived = hashes.lock().clone();
            if self.ends.writer().and_then(|mut w| w.flush()).is_ok() {
                self.journal.save(arrived);
            }
        }
        done?;
        self.ends.check_original()?;

        if self.verify && !self.ends.checks_itself() {
            let all: Vec<usize> = (0..self.layout.count()).collect();
            self.ends.writer()?.flush()?;
            let bad = Mutex::new(Vec::new());
            self.each(&all, &|n, _, w, buf| {
                if !self.is_right(n, hashes.lock()[n], w, buf)? {
                    bad.lock().push(n);
                }
                Ok(())
            })?;
            // Once more for parts that did not arrive as they were sent. If that does not help
            // either, the storage cannot be trusted.
            let bad = bad.into_inner();
            self.each(&bad, &|n, r, w, buf| {
                let hash = self.copy_part(n, r, w, buf, Toll::Limited)?;
                hashes.lock()[n] = Some(hash);
                w.flush()?;
                if !self.is_right(n, Some(hash), w, buf)? {
                    return Err(Error::other(text!("error.copy_differs", path = self.name)));
                }
                Ok(())
            })?;
            if !bad.is_empty() {
                self.ends.check_original()?;
            }
        }
        Ok(hashes.into_inner().into_iter().flatten().collect())
    }

    fn copy_part(&self, n: usize, r: &mut dyn PartReader, w: &mut dyn PartWriter, buf: &mut Buffer, toll: Toll) -> Result<Hash> {
        let (at, len) = self.layout.range(n);
        let (reading, writing) = if self.downloading { (toll, Toll::Free) } else { (Toll::Free, toll) };
        self.request(reading, |pace| r.read_at(at, buf.get(len), pace))?;
        let data = buf.get(len);
        let hash = blake3::hash(data);
        // Only at the first attempt. If the old part turns out to be damaged, the original has
        // to be sent after all.
        if matches!(toll, Toll::Counted(_)) && self.take_over(n, at, len, hash, w)? {
            if let Toll::Counted(total) = writing {
                total.fetch_add(len as u64, Relaxed);
                self.ctl.skip(len as u64);
            }
            return Ok(hash);
        }
        self.request(writing, |pace| w.write_part(n, at, data, pace))?;
        Ok(hash)
    }

    /// Take a part over from the old version, if it is the same there.
    fn take_over(&self, n: usize, at: u64, len: usize, hash: Hash, w: &mut dyn PartWriter) -> Result<bool> {
        let same = |o: &&Old| !o.failed.load(Relaxed) && o.hashes.get(n) == Some(&Some(hash));
        let Some(old) = self.old.filter(same) else { return Ok(false) };
        match self.request(Toll::Free, |_| w.take_over(n, at, len, old)) {
            Ok(()) => Ok(true),
            Err(Error::Cancelled) => Err(Error::Cancelled),
            // Whatever the reason is, sending the part always works.
            Err(_) => {
                old.failed.store(true, Relaxed);
                Ok(false)
            }
        }
    }

    fn is_right(&self, n: usize, wanted: Option<Hash>, w: &mut dyn PartWriter, buf: &mut Buffer) -> Result<bool> {
        let (at, len) = self.layout.range(n);
        let mut stored = None;
        self.request(Toll::Limited, |pace| w.stored_hash(at, len, buf, pace).map(|h| stored = Some(h)))?;
        Ok(stored == wanted)
    }

    fn request(&self, toll: Toll, mut op: impl FnMut(&mut Pace) -> Result<()>) -> Result<()> {
        let mut pace = Pace { ctl: self.ctl, toll, moved: 0 };
        retry::persist(self.ctl, || op(&mut pace).inspect_err(|_| pace.undo()))
    }

    /// Do something with every listed part, on several threads.
    fn each(&self, parts: &[usize], work: Work) -> Result<()> {
        let next = AtomicUsize::new(0);
        let failed: Mutex<Option<Error>> = Mutex::new(None);
        let run = || -> Result<()> {
            let (mut r, mut w) = (self.ends.reader()?, self.ends.writer()?);
            let mut buf = Buffer::new(self.layout.part.min(self.layout.size) as usize);
            while let Some(n) = parts.get(next.fetch_add(1, Relaxed)) {
                // One failure ends the transfer, so the others need not go on.
                if failed.lock().is_some() {
                    break;
                }
                self.ctl.check()?;
                work(*n, &mut *r, &mut *w, &mut buf)?;
            }
            Ok(())
        };
        let guarded = || {
            if let Err(e) = run() {
                let mut f = failed.lock();
                if f.as_ref().is_none_or(|old| matches!(old, Error::Cancelled)) {
                    *f = Some(e);
                }
            }
        };
        let workers = self.workers.clamp(1, 64).min(parts.len());
        if workers == 1 {
            guarded();
        } else {
            std::thread::scope(|s| (0..workers).for_each(|_| drop(s.spawn(guarded))));
        }
        failed.into_inner().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicBool;

    /// Two files in memory. Writing can fail or damage data.
    #[derive(Default)]
    struct Memory {
        from: Vec<u8>,
        to: Mutex<Vec<u8>>,
        writes: Mutex<Vec<u64>>,
        /// Network errors still to come.
        interruptions: AtomicUsize,
        /// Damages the first write of the part at this position.
        damage: Mutex<HashSet<u64>>,
        always_damaged: AtomicBool,
        /// What the storage has already.
        old: Vec<u8>,
        taken: Mutex<Vec<u64>>,
        flushed: Mutex<HashSet<u64>>,
    }
    struct End<'a>(&'a Memory);

    impl PartReader for End<'_> {
        fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
            let at = at as usize;
            buf.copy_from_slice(self.0.from.get(at..at + buf.len()).ok_or(Error::Stale("x".into()))?);
            pace.moved(buf.len())
        }
    }
    impl PartWriter for End<'_> {
        fn write_part(&mut self, number: usize, at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
            assert_eq!(number as u64, at / PART);
            let m = self.0;
            if m.interruptions.try_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok() {
                pace.moved(data.len() / 2)?;
                return Err(Error::Network("interrupted".into()));
            }
            let mut to = m.to.lock();
            to[at as usize..at as usize + data.len()].copy_from_slice(data);
            if m.damage.lock().remove(&at) || m.always_damaged.load(Relaxed) {
                to[at as usize] ^= 1;
            }
            m.writes.lock().push(at);
            pace.moved(data.len())
        }
        fn read_back(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
            buf.copy_from_slice(&self.0.to.lock()[at as usize..at as usize + buf.len()]);
            pace.moved(buf.len())
        }
        fn flush(&mut self) -> Result<()> {
            // What is written from now on is not part of it.
            let written = self.0.writes.lock().clone();
            std::thread::yield_now();
            self.0.flushed.lock().extend(written);
            Ok(())
        }
        fn take_over(&mut self, _: usize, at: u64, len: usize, old: &Old) -> Result<()> {
            let m = self.0;
            let range = at as usize..at as usize + len;
            m.to.lock()[range.clone()].copy_from_slice(m.old.get(range).ok_or(Error::Stale(old.rel.clone()))?);
            m.taken.lock().push(at);
            Ok(())
        }
    }
    /// The readers and writers borrow the memory, which the trait does not allow for.
    struct Shared(&'static Memory);
    impl Ends for Shared {
        fn reader(&self) -> Result<Box<dyn PartReader>> {
            Ok(Box::new(End(self.0)))
        }
        fn writer(&self) -> Result<Box<dyn PartWriter>> {
            Ok(Box::new(End(self.0)))
        }
    }

    const PART: u64 = 4096;

    fn memory(size: usize) -> &'static Memory {
        let from: Vec<u8> = (0..size).map(|i| (i * 31 + i / 251) as u8).collect();
        Box::leak(Box::new(Memory { to: Mutex::new(vec![0; size]), from, ..Default::default() }))
    }

    fn run(m: &'static Memory, verify: bool, known: Vec<Option<Hash>>, ctl: &Control) -> Result<Vec<Hash>> {
        run_with(m, verify, known, None, ctl)
    }

    fn run_with(m: &'static Memory, verify: bool, known: Vec<Option<Hash>>, old: Option<&Old>, ctl: &Control) -> Result<Vec<Hash>> {
        let layout = Layout::new(m.from.len() as u64, PART);
        let downloading = m.from.len() % 2 == 0;
        Transfer { layout, workers: 4, verify, downloading, ends: &Shared(m), old, journal: &NoJournal, resumable: false, ctl, name: "x" }.run(known)
    }

    #[test]
    fn only_new_parts_are_sent() {
        for (size, damaged) in [(10 * 4096 + 5, false), (10 * 4096 + 6, true)] {
            let mut m = Memory { to: Mutex::new(vec![0; size]), from: memory(size).from.clone(), ..Default::default() };
            // The version before had other data in part 4, and it was shorter.
            m.old = m.from[..8 * 4096 + 100].to_vec();
            m.old[4 * 4096] ^= 1;
            let hashes: Vec<_> = m.old.chunks(4096).map(|p| Some(blake3::hash(p))).collect();
            if damaged {
                // Part 2 has changed since then without anybody noticing.
                m.old[2 * 4096] ^= 1;
            }
            let m: &'static Memory = Box::leak(Box::new(m));
            let version = Entry { name: "x".into(), kind: crate::storage::Kind::File, size: m.old.len() as u64, mtime: 0, attrs: 0, tag: None };
            let (old, ctl) = (Old::new("x", version, hashes), Control::default());
            run_with(m, true, vec![], Some(&old), &ctl).unwrap();
            assert_eq!(*m.to.lock(), m.from);
            assert_eq!(ctl.bytes.load(Relaxed), size as u64);
            let sorted = |l: &Mutex<Vec<u64>>| {
                let mut l: Vec<u64> = l.lock().iter().map(|at| at / 4096).collect();
                l.sort();
                l
            };
            assert_eq!(sorted(&m.taken), [0, 1, 2, 3, 5, 6, 7]);
            let sent: &[u64] = if damaged { &[2, 4, 8, 9, 10] } else { &[4, 8, 9, 10] };
            assert_eq!(sorted(&m.writes), sent, "a damaged part is sent again");
        }
    }

    #[test]
    fn a_storage_that_cannot_take_parts_over_gets_all_of_them() {
        let (m, ctl) = (memory(20_000), Control::default());
        let version = Entry { name: "x".into(), kind: crate::storage::Kind::File, size: 20_000, mtime: 0, attrs: 0, tag: None };
        // The storage has lost the file in the meantime.
        let old = Old::new("x", version, m.from.chunks(4096).map(|p| Some(blake3::hash(p))).collect());
        run_with(m, false, vec![], Some(&old), &ctl).unwrap();
        assert_eq!(*m.to.lock(), m.from);
        assert_eq!(ctl.bytes.load(Relaxed), 20_000);
    }

    #[test]
    fn all_sizes_arrive_complete() {
        for size in [1, 4095, 4096, 4097, 40_960, 100_001] {
            let (m, ctl) = (memory(size), Control::default());
            let hashes = run(m, true, vec![], &ctl).unwrap();
            assert_eq!(*m.to.lock(), m.from, "{size}");
            assert_eq!(hashes.len(), size.div_ceil(4096));
            assert_eq!(ctl.bytes.load(Relaxed), size as u64);
        }
    }

    #[test]
    fn continues_where_it_stopped() {
        let (m, ctl) = (memory(10 * 4096 + 5), Control::default());
        let good = run(m, false, vec![], &ctl).unwrap();
        for damaged in [false, true] {
            m.writes.lock().clear();
            // Parts 0 to 5 are there already. A comparison notices that one is not right.
            m.to.lock()[3 * 4096 + 7] ^= if damaged { 0xff } else { 0 };
            m.to.lock()[6 * 4096..].fill(0);
            let known = (0..11).map(|n| (n < 6).then_some(good[n])).collect();
            let ctl = Control::default();
            assert_eq!(run(m, damaged, known, &ctl).unwrap(), good);
            assert_eq!(*m.to.lock(), m.from);
            let mut written: Vec<u64> = std::mem::take(&mut *m.writes.lock()).iter().map(|at| at / 4096).collect();
            written.sort();
            let wanted: &[u64] = if damaged { &[3, 6, 7, 8, 9, 10] } else { &[6, 7, 8, 9, 10] };
            assert_eq!(written, wanted, "only what was missing or damaged");
            assert_eq!(ctl.bytes.load(Relaxed), m.from.len() as u64);
        }
    }

    /// Safety rule: what is written down is on the disk.
    #[test]
    fn only_parts_that_were_flushed_are_written_down() {
        struct Eager(&'static Memory, Mutex<Vec<Vec<Option<Hash>>>>);
        impl Journal for Eager {
            fn is_due(&self) -> bool {
                true
            }
            fn save(&self, arrived: Vec<Option<Hash>>) {
                let flushed = self.0.flushed.lock();
                let listed = (0..arrived.len()).filter(|n| arrived[*n].is_some());
                assert!(listed.into_iter().all(|n| flushed.contains(&(n as u64 * PART))));
                self.1.lock().push(arrived);
            }
        }
        let (m, ctl) = (memory(200 * 4096), Control::default());
        let journal = Eager(m, Mutex::default());
        let layout = Layout::new(m.from.len() as u64, PART);
        let t = Transfer { layout, workers: 8, verify: false, downloading: false, ends: &Shared(m), old: None, journal: &journal, resumable: true, ctl: &ctl, name: "x" };
        t.run(vec![]).unwrap();
        let saved = journal.1.into_inner();
        assert_eq!(saved.len(), 200);
        assert!(saved.iter().any(|s| s.iter().flatten().count() == 200), "the last one has everything");
    }

    #[test]
    fn short_interruptions_and_damage_are_repaired() {
        let (m, ctl) = (memory(50_000), Control::default());
        m.interruptions.store(3, Relaxed);
        *m.damage.lock() = [0, 8192].into();
        run(m, true, vec![], &ctl).unwrap();
        assert_eq!(*m.to.lock(), m.from);
        assert_eq!(ctl.bytes.load(Relaxed), 50_000, "nothing counts twice");
        // Without the comparison, damage would go unnoticed.
        *m.damage.lock() = [8192].into();
        run(m, false, vec![], &ctl).unwrap();
        assert_ne!(*m.to.lock(), m.from);
    }

    #[test]
    fn storage_that_never_returns_what_was_written_is_an_error() {
        let (m, ctl) = (memory(20_000), Control::default());
        m.always_damaged.store(true, Relaxed);
        assert!(run(m, true, vec![], &ctl).unwrap_err().to_string().contains('x'));
        assert_eq!(ctl.bytes.load(Relaxed), 0, "a failed transfer does not count");
    }

    #[test]
    fn stopping_ends_all_threads() {
        let (m, ctl) = (memory(1 << 20), Control::default());
        ctl.cancel();
        assert!(matches!(run(m, true, vec![], &ctl), Err(Error::Cancelled)));
    }
}
