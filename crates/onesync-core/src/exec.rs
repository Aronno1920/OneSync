//! Carry out a reviewed plan.
//!
//! Order: create folders, copy files, delete files, delete folders. Every operation verifies
//! that both sides still look as they did during analysis, and records its result, so an
//! interrupted run can simply be repeated.

use crate::db::{Book, Db, NewRecord};
use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::model::{Job, Transfers, VersionPolicy};
use crate::plan::{Action, Item, Progress, Rules};
use crate::background::Borrowed;
use crate::shadow::{self, Found, Shadows};
use crate::storage::local::LocalStorage;
use crate::storage::{self, ensure_unchanged, file_name, join, parent, Control, Entry, Folders, Kind, SharedStorage, Storage, TEMP_SUFFIX};
use crate::text;
use crate::transfer::adaptive::{Crew, Range};
use crate::transfer::checkpoint::{Checkpoints, Partial};
use crate::transfer::facts::{Machine, Place};
use crate::transfer::select::{Route, LARGE, SMALL};
use crate::transfer::sum::Sum;
use crate::transfer::{settle, Buffers, Mover, Order, Staged, Trace};
use crate::versioning::{Archive, Reason, Retired};
use chrono::{DateTime, Local};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// What to do after an operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnFailure {
    Retry,
    Skip,
    /// Leave it as it is. The job will start again because of it.
    Later,
    Stop,
}

/// Connection to whoever runs the synchronization.
pub trait Host: Sync {
    /// An operation on root `target` did not succeed. May block while waiting for the user or
    /// before a retry. `attempt` starts at 1.
    fn failed(&self, item: &Item, target: usize, error: &Error, attempt: u32) -> OnFailure;
    /// A file is complete and in its place. Both are a root and a path in it.
    fn copied(&self, from: (usize, &str), to: (usize, &str));
    /// A file or folder is gone from a root.
    fn deleted(&self, root: usize, rel: &str);
    /// An operation on `items[index]` begins.
    fn started(&self, index: usize, item: &Item);
    /// written is what the item looks like now where it was copied to.
    fn finished(&self, index: usize, progress: Progress, note: Option<Text>, written: &[Written]);
    fn log(&self, text: Text);
    /// Something that only matters to somebody who wants to know everything.
    fn detail(&self, text: Text);
    /// A shadow copy of a volume, made by another program because this one may not.
    fn borrow_shadow(&self, volume: &str) -> Result<Option<std::result::Result<Borrowed, Text>>>;
}

#[derive(Default)]
pub struct Counters {
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    pub files_copied: AtomicU64,
    pub bytes_total: AtomicU64,
    pub failed: AtomicU64,
}

pub struct Executor<'a> {
    pub job: &'a Job,
    pub rules: Rules,
    pub transfers: Transfers,
    pub roots: &'a [SharedStorage],
    pub db: &'a Db,
    pub ctl: &'a Control,
    pub host: &'a dyn Host,
    pub counters: &'a Counters,
    /// Unfinished transfers of earlier runs that can be continued.
    pub partials: Vec<Partial>,
    pub started: DateTime<Local>,
    pub version: i64,
    /// Folder for locks of this program.
    pub locks: PathBuf,
}

impl Executor<'_> {
    /// `items` are all items of the plan. Fails only when the run was stopped.
    pub fn run(&self, items: &[Item]) -> Result<()> {
        let book = Book::new(self.db, &self.job.id, self.version, self.ctl);
        let ids = self.job.roots.iter().map(|r| r.id.clone()).collect();
        let places: Vec<Place> = self.roots.iter().map(|r| r.place()).collect();
        let machine = Machine::now();
        let route = |from: &Place, to: &Place| Route {
            from: from.clone(),
            to: to.clone(),
            machine,
            wish: self.transfers.clone(),
            verify: self.job.rules.verify,
        };
        let run = Run {
            x: self,
            items,
            index: items.iter().enumerate().map(|(i, it)| (it.key.as_str(), i)).collect(),
            routes: places.iter().map(|a| places.iter().map(|b| route(a, b)).collect()).collect(),
            checkpoints: Checkpoints::new(self.db, &self.job.id, ids, self.partials.clone()),
            folders: self.roots.iter().map(|_| Folders::default()).collect(),
            book: &book,
            shadows: Shadows::new(self.locks.clone()),
            frozen: self.roots.iter().map(|_| OnceLock::new()).collect(),
        };
        std::thread::scope(|s| {
            s.spawn(|| book.keep());
            let result = {
                let _closing = Closing(|| book.stop());
                run.all()
            };
            // A database that cannot be written stops everything else. Then it is the reason.
            book.close().and(result)
        })
    }

    pub fn archive<'b>(&'b self, policy: &'b VersionPolicy, reason: Reason) -> Archive<'b> {
        Archive { policy, reason, started: self.started, job_name: &self.job.name }
    }
}

/// Does something at the end, even after a panic.
struct Closing<F: Fn()>(F);
impl<F: Fn()> Drop for Closing<F> {
    fn drop(&mut self) {
        self.0()
    }
}

struct Run<'r> {
    x: &'r Executor<'r>,
    items: &'r [Item],
    /// Position of every item by its key.
    index: HashMap<&'r str, usize>,
    /// The way from every folder to every other.
    routes: Vec<Vec<Route>>,
    checkpoints: Checkpoints<'r>,
    folders: Vec<Folders>,
    book: &'r Book<'r>,
    shadows: Shadows,
    /// The folders in shadow copies, as far as they were needed.
    frozen: Vec<OnceLock<Frozen>>,
}

/// A folder in a shadow copy, and the way from there to every folder.
struct Frozen {
    storage: LocalStorage,
    routes: Vec<Route>,
}

/// What an item looks like on a root after it was copied there.
pub struct Written {
    pub root: usize,
    pub rel: String,
    pub entry: Entry,
    /// Checksum of the contents, if it is known.
    sum: Option<Sum>,
}

/// A complete copy of an item for one root.
struct Copy<'r> {
    root: usize,
    to: String,
    staged: Staged<'r>,
    /// Taken from a shadow copy, because a program keeps the original open.
    frozen: bool,
}

/// An item whose copies are complete but not yet in their places.
struct Open<'r> {
    item: usize,
    copies: Vec<Copy<'r>>,
}

/// Files that are stored, compared and put in their places together.
#[derive(Default)]
struct Group<'r> {
    open: Vec<Open<'r>>,
    bytes: u64,
    since: Option<Instant>,
}

impl<'r> Group<'r> {
    fn add(&mut self, open: Open<'r>, size: u64) {
        self.open.push(open);
        self.bytes += size;
        self.since.get_or_insert_with(Instant::now);
    }
    /// Large enough to make waiting for the disk worthwhile, small enough to see progress.
    fn is_full(&self) -> bool {
        self.open.len() >= 64
            || self.bytes >= 32 << 20
            || self.since.is_some_and(|t| t.elapsed() > Duration::from_secs(1))
    }
}

/// Hands out work to several threads.
struct Queue<'q> {
    work: &'q [usize],
    next: AtomicUsize,
}

impl<'q> Queue<'q> {
    fn new(work: &'q [usize]) -> Self {
        Self { work, next: AtomicUsize::new(0) }
    }
    fn next(&self) -> Option<usize> {
        self.work.get(self.next.fetch_add(1, Relaxed)).copied()
    }
}

/// Threads that were halted because of an error elsewhere only say so. The error behind it is
/// what matters.
fn cause(results: Vec<Result<()>>) -> Result<()> {
    let errors: Vec<Error> = results.into_iter().filter_map(Result::err).collect();
    let cause = errors.iter().find(|e| !matches!(e, Error::Cancelled)).or(errors.first());
    cause.map_or(Ok(()), |e| Err(e.clone()))
}

impl<'r> Run<'r> {
    fn all(&'r self) -> Result<()> {
        let x = self.x;
        let pick = |kind: Kind, delete: bool| -> Vec<usize> {
            let wanted = |i: &usize| {
                let it = &self.items[*i];
                it.kind == kind
                    && (it.action == Action::DeleteAll) == delete
                    && it.progress == Progress::Pending
                    && !it.targets(&x.rules).is_empty()
            };
            (0..self.items.len()).filter(wanted).collect()
        };
        let copies = pick(Kind::File, false);
        let removals = pick(Kind::File, true);
        x.counters.files_total.store((copies.len() + removals.len()) as u64, Relaxed);
        let bytes = copies.iter().map(|i| self.size(*i) * self.items[*i].targets(&x.rules).len() as u64).sum();
        x.counters.bytes_total.store(bytes, Relaxed);

        self.record_equal()?;
        for level in self.by_depth(pick(Kind::Folder, false)) {
            self.in_parallel(&level)?;
        }
        self.copy_files(copies)?;
        self.in_parallel(&removals)?;
        for level in self.by_depth(pick(Kind::Folder, true)).into_iter().rev() {
            self.in_parallel(&level)?;
        }
        Ok(())
    }

    /// Size of the file that is to be copied.
    fn size(&self, i: usize) -> u64 {
        let it = &self.items[i];
        let Action::CopyFrom(s) = it.action else { return 0 };
        it.sides[s].entry.as_ref().map_or(0, |e| e.size)
    }

    /// Folders in groups that do not depend on each other, from the top to the bottom.
    fn by_depth(&self, folders: Vec<usize>) -> Vec<Vec<usize>> {
        let mut levels: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in folders {
            levels.entry(self.items[i].key.matches('/').count()).or_default().push(i);
        }
        levels.into_values().collect()
    }

    /// Items that are equal everywhere but were never recorded, as after a first analysis.
    fn record_equal(&self) -> Result<()> {
        let rows: Vec<(&str, Vec<NewRecord>)> = self
            .items
            .iter()
            .filter(|i| i.needs_record() && i.status != crate::plan::ItemStatus::Excluded)
            .map(|i| {
                let recs = i
                    .sides
                    .iter()
                    .zip(&self.x.job.roots)
                    .filter_map(|(s, r)| {
                        Some(NewRecord { root: &r.id, rel: s.rel.as_deref()?, entry: s.entry.as_ref()? })
                    })
                    .collect();
                (i.key.as_str(), recs)
            })
            .collect();
        for chunk in rows.chunks(5000) {
            let rows = chunk.iter().map(|(k, r)| (*k, r.as_slice()));
            self.x.db.store_many(&self.x.job.id, self.x.version, rows)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ threads

    /// Run `work` on several threads, which get the numbers from 0. The first error brings all
    /// of them to a halt.
    fn together(&self, threads: usize, work: impl Fn(usize) -> Result<()> + Sync) -> Result<()> {
        let work = &work;
        let halting = |n| work(n).inspect_err(|_| self.x.ctl.cancel());
        cause(std::thread::scope(|s| {
            let all: Vec<_> = (0..threads).map(|n| s.spawn(move || halting(n))).collect();
            all.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(Error::other(text!("error.internal"))))).collect()
        }))
    }

    /// Items one by one, each with all the patience that the settings ask for.
    fn one_by_one(&'r self, work: &[usize], threads: usize) -> Result<()> {
        let queue = Queue::new(work);
        self.together(threads.min(work.len()), |_| {
            let mut b = Buffers::default();
            while let Some(i) = queue.next() {
                self.x.ctl.check()?;
                self.x.host.started(i, &self.items[i]);
                self.rest(i, vec![], None, &mut b)?;
            }
            Ok(())
        })
    }

    /// Operations that transfer no data.
    fn in_parallel(&'r self, work: &[usize]) -> Result<()> {
        // A server has to be asked for everything, and waiting for its answer costs no effort.
        let network = self.routes.iter().any(|r| r[0].from.is_network());
        let threads = match self.x.transfers.files {
            0 if network => 16,
            0 => 4,
            n => n.min(32),
        };
        self.one_by_one(work, threads)
    }

    fn copy_files(&'r self, copies: Vec<usize>) -> Result<()> {
        if copies.is_empty() {
            return Ok(());
        }
        let mut used: BTreeMap<(usize, usize), &Route> = BTreeMap::new();
        for i in &copies {
            let Action::CopyFrom(s) = self.items[*i].action else { continue };
            for t in self.items[*i].targets(&self.x.rules) {
                used.entry((s, t)).or_insert(&self.routes[s][t]);
            }
        }
        // The description names no folders, so several routes can have the same one.
        let mut told: Vec<Text> = vec![];
        for line in used.values().map(|r| r.describe()) {
            if !told.contains(&line) {
                self.x.host.detail(line.clone());
                told.push(line);
            }
        }
        let ranges: Vec<Range> = used.values().map(|r| r.files()).collect();
        // Careful at the beginning. Measuring shows soon enough if there is more to gain.
        let range = Range {
            min: 1,
            start: ranges.iter().map(|r| r.start).min().unwrap_or(1),
            max: ranges.iter().map(|r| r.max).max().unwrap_or(1),
        };
        let range = if self.x.transfers.files > 0 { Range::fixed(range.start) } else { range };
        let several = used.values().map(|r| r.large_files()).max().unwrap_or(1);
        let (large, small): (Vec<_>, Vec<_>) = copies.into_iter().partition(|i| self.size(*i) >= LARGE);
        if used.values().all(|r| r.mixes()) {
            return cause(std::thread::scope(|s| {
                let large = s.spawn(|| self.one_by_one(&large, several));
                let small = self.in_groups(&small, range);
                vec![small, large.join().unwrap_or_else(|_| Err(Error::other(text!("error.internal"))))]
            }));
        }
        self.in_groups(&small, range)?;
        self.one_by_one(&large, several)
    }

    /// Many files at the same time, as many as turn out to be good for the speed.
    fn in_groups(&'r self, work: &[usize], range: Range) -> Result<()> {
        let crew = Crew::new(range, self.x.ctl);
        let queue = Queue::new(work);
        self.together(range.max.min(work.len()), |number| {
            // Whoever leaves does so because there is nothing left to do, or because of an error.
            let _closing = Closing(|| crew.close());
            let mut b = Buffers::default();
            let mut group = Group::default();
            loop {
                if number >= crew.allowed() {
                    // Do not leave files unfinished while waiting to be needed again.
                    self.finish(&mut group, &mut b, &crew)?;
                }
                let next = if crew.enter(number) { queue.next() } else { None };
                let Some(i) = next else { return self.finish(&mut group, &mut b, &crew) };
                self.begin(i, &mut group, &mut b, &crew)?;
            }
        })
    }

    /// Make complete copies of an item and add them to a group.
    fn begin(&'r self, i: usize, group: &mut Group<'r>, b: &mut Buffers, crew: &Crew) -> Result<()> {
        let (x, item) = (self.x, &self.items[i]);
        x.ctl.check()?;
        x.host.started(i, item);
        let Action::CopyFrom(s) = item.action else { return Ok(()) };
        let mut open = Open { item: i, copies: vec![] };
        let mut alone = false;
        for t in item.targets(&x.rules) {
            alone |= !self.routes[s][t].in_groups();
            match self.stage(item, s, t, b) {
                Ok(c) => open.copies.push(c),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => {
                    // This may take a while, or even a person. The others need not wait for it.
                    drop(open);
                    self.finish(group, b, crew)?;
                    self.rest(i, vec![], Some((t, e)), b)?;
                    crew.finished();
                    return Ok(());
                }
            }
        }
        group.add(open, self.size(i));
        if alone || group.is_full() {
            self.finish(group, b, crew)?;
        }
        Ok(())
    }

    /// Store, compare and publish everything in a group.
    fn finish(&'r self, group: &mut Group<'r>, b: &mut Buffers, crew: &Crew) -> Result<()> {
        let open = std::mem::take(group).open;
        let mut bad: HashMap<(usize, usize), Error> = HashMap::new();
        for t in 0..self.x.roots.len() {
            let copies = open.iter().flat_map(|o| o.copies.iter().map(|c| (o.item, c))).filter(|(_, c)| c.root == t);
            let (whose, copies): (Vec<usize>, Vec<&Staged>) = copies.map(|(i, c)| (i, &c.staged)).unzip();
            for (n, e) in settle(&copies, self.x.ctl, b) {
                bad.insert((whose[n], t), e);
            }
        }
        let mut trouble = Vec::new();
        for o in open {
            let item = &self.items[o.item];
            let mut written = Vec::new();
            let mut failed = None;
            for c in o.copies {
                let t = c.root;
                let result = match bad.remove(&(o.item, t)) {
                    Some(e) => Err(e),
                    None => self.x.ctl.check().and_then(|()| self.publish(item, c)),
                };
                match result {
                    Ok(w) => written.push(w),
                    Err(e) => {
                        failed = Some((t, e));
                        break;
                    }
                }
            }
            match failed {
                None => self.done(o.item, &written, None),
                Some((_, Error::Cancelled)) => {
                    self.save(item, &written);
                    return Err(Error::Cancelled);
                }
                Some(first) => trouble.push((o.item, written, first)),
            }
            crew.finished();
        }
        for (i, written, first) in trouble {
            self.rest(i, written, Some(first), b)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ one item

    /// Do what is left to do for an item, and handle errors as the settings say. `first` is an
    /// error that has happened already, with the root it happened on. `Err` means that the
    /// whole run stops.
    fn rest(
        &'r self,
        i: usize,
        mut written: Vec<Written>,
        mut first: Option<(usize, Error)>,
        b: &mut Buffers,
    ) -> Result<()> {
        let (x, item) = (self.x, &self.items[i]);
        let mut failure: Option<Text> = None;
        for t in item.targets(&x.rules) {
            if written.iter().any(|w| w.root == t) {
                continue;
            }
            let mut attempt = 0;
            loop {
                attempt += 1;
                let result = match first.take_if(|f| f.0 == t) {
                    Some((_, e)) => Err(e),
                    None => x.ctl.check().and_then(|()| self.process(item, t, b)),
                };
                let e = match result {
                    Ok(done) => {
                        written.extend(done);
                        break;
                    }
                    Err(e) => e,
                };
                if matches!(e, Error::Cancelled) {
                    self.save(item, &written);
                    return Err(e);
                }
                match x.host.failed(item, t, &e, attempt) {
                    OnFailure::Retry if !e.is_permanent() => {}
                    OnFailure::Stop => {
                        self.save(item, &written);
                        x.host.finished(i, Progress::Failed, Some(e.text()), &written);
                        return Err(Error::Cancelled);
                    }
                    OnFailure::Later => {
                        self.save(item, &written);
                        x.host.finished(i, Progress::Skipped, Some(text!("note.later")), &written);
                        return Ok(());
                    }
                    _ => {
                        failure = Some(e.text());
                        break;
                    }
                }
            }
        }
        self.done(i, &written, failure);
        Ok(())
    }

    /// One attempt for one item on one root. Returns what a copy looks like there.
    fn process(&'r self, item: &'r Item, t: usize, b: &mut Buffers) -> Result<Option<Written>> {
        match item.action {
            Action::Nothing => Ok(None),
            Action::DeleteAll => self.delete(item, t).map(|()| None),
            Action::CopyFrom(s) => {
                let (from, original) = self.original(item, s)?;
                if original.kind == Kind::Folder {
                    return self.copy_folder(item, from, original, s, t).map(Some);
                }
                let c = self.stage(item, s, t, b)?;
                if let Some((_, e)) = settle(&[&c.staged], self.x.ctl, b).pop() {
                    return Err(e);
                }
                self.publish(item, c).map(Some)
            }
        }
    }

    fn done(&self, i: usize, written: &[Written], failure: Option<Text>) {
        let (c, item) = (self.x.counters, &self.items[i]);
        self.save(item, written);
        if item.kind == Kind::File {
            c.files_done.fetch_add(1, Relaxed);
            c.files_copied.fetch_add(written.len() as u64, Relaxed);
        }
        if failure.is_some() {
            c.failed.fetch_add(1, Relaxed);
            return self.x.host.finished(i, Progress::Failed, failure, written);
        }
        if item.action == Action::DeleteAll {
            // Only once it is gone everywhere: until then the records prove that the remaining
            // copies are leftovers and not new files.
            self.book.gone(&item.key);
        }
        self.x.host.finished(i, Progress::Done, None, written);
    }

    fn save(&self, item: &Item, written: &[Written]) {
        let Action::CopyFrom(s) = item.action else { return };
        if written.is_empty() {
            return;
        }
        let ids = &self.x.job.roots;
        let mut recs: Vec<NewRecord> = item
            .same_as(s)
            .into_iter()
            .filter_map(|i| {
                Some(NewRecord {
                    root: &ids[i].id,
                    rel: item.sides[i].rel.as_deref()?,
                    entry: item.sides[i].entry.as_ref()?,
                })
            })
            .collect();
        recs.extend(written.iter().map(|w| NewRecord { root: &ids[w.root].id, rel: &w.rel, entry: &w.entry }));
        self.book.synced(&item.key, &recs, written.iter().find_map(|w| w.sum));
    }

    // ------------------------------------------------------------ copying

    fn original<'i>(&self, item: &'i Item, s: usize) -> Result<(&'i str, &'i Entry)> {
        let side = &item.sides[s];
        let missing = || Error::NotFound(item.rel.as_str().into());
        Ok((side.rel.as_deref().ok_or_else(missing)?, side.entry.as_ref().ok_or_else(missing)?))
    }

    /// Path of an item on root `t`, whether or not it is there already.
    fn path(&self, item: &Item, t: usize) -> Result<String> {
        let rel = match &item.sides[t].rel {
            Some(r) => r.clone(),
            None => join(&self.spelling(parent(&item.key), parent(&item.rel), t), file_name(&item.rel)),
        };
        storage::check_rel(&rel)?;
        Ok(rel)
    }

    /// Spelling of a folder on root `t`, where it may differ in case from other roots.
    fn spelling(&self, key: &str, rel: &str, t: usize) -> String {
        if key.is_empty() {
            return String::new();
        }
        if let Some(r) = self.index.get(key).and_then(|i| self.items[*i].sides[t].rel.clone()) {
            return r;
        }
        join(&self.spelling(parent(key), parent(rel), t), file_name(rel))
    }

    /// The analysis has seen this folder on root `t`.
    fn was_there(&self, item: &Item, t: usize, dir: &str) -> bool {
        let folder = self.index.get(parent(&item.key)).map(|i| &self.items[*i].sides[t]);
        folder.is_some_and(|f| f.rel.as_deref() == Some(dir) && f.entry.as_ref().is_some_and(|e| e.kind == Kind::Folder))
    }

    fn mover(&'r self, s: usize, t: usize) -> Mover<'r> {
        Mover {
            src: &*self.x.roots[s],
            dst: &*self.x.roots[t],
            route: &self.routes[s][t],
            ctl: self.x.ctl,
            job: &self.x.job.id,
            permissions: self.x.job.rules.copy_security,
        }
    }

    /// Where to look up and remember how far a copy has come and what its parts look like.
    fn trace<'a>(&'a self, item: &'a Item, s: usize, t: usize) -> Option<Trace<'a>> {
        Some(Trace { checkpoints: &self.checkpoints, root: t, key: &item.key, source: &self.x.job.roots[s].id })
    }

    /// Make a complete copy on root `t` that nobody notices yet.
    fn stage(&'r self, item: &'r Item, s: usize, t: usize, b: &mut Buffers) -> Result<Copy<'r>> {
        let (from, expected) = self.original(item, s)?;
        if expected.kind != Kind::File {
            return Err(Error::Stale(from.into()));
        }
        let (dst, to) = (&*self.x.roots[t], self.path(item, t)?);
        if expected.size > SMALL {
            // Before going to the trouble. It is checked again in the end.
            ensure_unchanged(dst, &to, item.sides[t].entry.as_ref())?;
        }
        let dir = parent(&to);
        if !self.was_there(item, t, dir) {
            self.folders[t].make(dst, dir)?;
        }
        let order = Order { from, expected, to: &to, trace: self.trace(item, s, t) };
        let mover = self.mover(s, t);
        let mut frozen = false;
        let staged = match mover.stage(&order, b) {
            Err(Error::NotFound(_)) => {
                // Somebody has deleted the folder in the meantime.
                self.folders[t].forget(dir);
                self.folders[t].make(dst, dir)?;
                mover.stage(&order, b)?
            }
            // Nobody else knows the unfinished copy, so it is the original that is locked.
            Err(Error::Locked(path)) => match self.frozen(from, s)? {
                Some(f) => {
                    let staged = Mover { src: &f.storage, route: &f.routes[t], ..mover }.stage(&order, b)?;
                    self.x.host.log(text!("log.shadow_used", path = from));
                    frozen = true;
                    staged
                }
                None => return Err(Error::Locked(path)),
            },
            other => other?,
        };
        Ok(Copy { root: t, to, staged, frozen })
    }

    /// Folder `s` in a shadow copy, if that helps with a file in it that is locked. `None` means
    /// that the file has to wait.
    fn frozen(&'r self, rel: &str, s: usize) -> Result<Option<&'r Frozen>> {
        let x = self.x;
        let (Some(folder), Some(file)) = (x.roots[s].local_path(""), x.roots[s].local_path(rel)) else { return Ok(None) };
        if !x.transfers.shadow || !shadow::is_settled(&file) {
            return Ok(None);
        }
        if self.frozen[s].get().is_none() {
            let storage = match self.shadows.find(&folder, x.ctl, &|volume| x.host.borrow_shadow(volume))? {
                Found::Here(storage) => storage,
                Found::Refused(why) => {
                    x.host.log(text!("log.shadow_refused", path = x.roots[s].display(), error = why));
                    return Ok(None);
                }
                Found::Nowhere => return Ok(None),
            };
            // It is on the same disk, but no longer on the same volume.
            let from = |r: &Route| Place { clones: false, volume: String::new(), ..r.from.clone() };
            let routes = self.routes[s].iter().map(|r| Route { from: from(r), ..r.clone() }).collect();
            // Another thread may have been faster. Then both have found the same.
            let _ = self.frozen[s].set(Frozen { storage, routes });
        }
        Ok(self.frozen[s].get())
    }

    /// Put a copy in its place, after saving what was there before.
    fn publish(&'r self, item: &Item, c: Copy<'r>) -> Result<Written> {
        let Action::CopyFrom(s) = item.action else { return Err(Error::Cancelled) };
        let (x, dst, t) = (self.x, &*self.x.roots[c.root], c.root);
        let (from, expected) = self.original(item, s)?;
        let mut retired = None;
        if let Some(old) = &item.sides[t].entry {
            ensure_unchanged(dst, &c.to, Some(old))?;
            if old.kind == Kind::Folder {
                // Succeeds only when the folder is empty by now.
                dst.delete_dir(&c.to)?;
                x.host.deleted(t, &c.to);
            } else {
                let archive = x.archive(&x.job.versioning.modified, Reason::Modified);
                retired = Some(archive.retire(dst, &c.to, old, x.ctl, &self.folders[t])?);
            }
        }
        let order = Order { from, expected, to: &c.to, trace: self.trace(item, s, t) };
        let stays = matches!(retired, Some(Retired::InPlace | Retired::CopiedTo(_)));
        let over = item.sides[t].entry.as_ref().filter(|_| stays);
        let sum = c.staged.sum();
        match self.mover(s, t).publish(c.staged, &order, over) {
            Ok(entry) => {
                x.host.copied((s, from), (t, &c.to));
                if c.frozen {
                    // Without this, changes are noticed only once the program closes the file.
                    let _ = x.db.add_open_file(&x.job.id, &x.job.roots[s].id, &item.key);
                }
                Ok(Written { root: t, rel: c.to, entry, sum })
            }
            Err(e) => {
                match &retired {
                    // Not over anything that has taken its place.
                    Some(Retired::MovedTo(kept)) => {
                        if let Err(undo) = dst.rename_new(kept, &c.to) {
                            x.host.log(text!("log.version_remains", path = c.to.as_str(), kept = kept.as_str(), error = undo));
                        }
                    }
                    Some(Retired::CopiedTo(copy)) => drop(dst.delete_file(copy)),
                    _ => {}
                }
                Err(e)
            }
        }
    }

    fn copy_folder(&self, item: &Item, from: &str, expected: &Entry, s: usize, t: usize) -> Result<Written> {
        let (src, dst, to) = (&*self.x.roots[s], &*self.x.roots[t], self.path(item, t)?);
        let old = item.sides[t].entry.as_ref();
        ensure_unchanged(src, from, Some(expected))?;
        ensure_unchanged(dst, &to, old)?;
        if let Some(file) = old.filter(|o| o.kind == Kind::File) {
            self.remove(t, &to, file, &self.x.job.versioning.deleted, Reason::Deleted)?;
        }
        self.folders[t].make(dst, &to)?;
        if self.x.job.rules.copy_security {
            if let (Some(a), Some(b)) = (src.local_path(from), dst.local_path(&to)) {
                storage::local::copy_security(&a, &b)?;
            }
        }
        let entry = dst.stat(&to)?.ok_or_else(|| Error::other(text!("error.copy_gone", path = to.as_str())))?;
        if entry.kind != Kind::Folder {
            return Err(Error::other(text!("error.copy_incomplete", path = to)));
        }
        Ok(Written { root: t, rel: to, entry, sum: None })
    }

    // ------------------------------------------------------------ deleting

    fn delete(&self, item: &Item, t: usize) -> Result<()> {
        let st = &*self.x.roots[t];
        let (Some(rel), Some(expected)) = (&item.sides[t].rel, &item.sides[t].entry) else { return Ok(()) };
        if expected.kind == Kind::Folder {
            if st.stat(rel)?.is_none() {
                return Ok(());
            }
            // Items that arrived since analysis keep the folder alive.
            if st.list(rel)?.iter().any(|e| !e.name.ends_with(TEMP_SUFFIX)) {
                self.x.host.log(text!("log.folder_kept", path = rel.as_str()));
                return Ok(());
            }
            st.delete_dir(rel)?;
            self.x.host.deleted(t, rel);
            return Ok(());
        }
        match ensure_unchanged(st, rel, Some(expected)) {
            // Somebody else was faster.
            Err(Error::Stale(_)) if st.stat(rel)?.is_none() => return Ok(()),
            other => drop(other?),
        }
        self.remove(t, rel, expected, &self.x.job.versioning.deleted, Reason::Deleted)
    }

    fn remove(&self, t: usize, rel: &str, entry: &Entry, policy: &VersionPolicy, why: Reason) -> Result<()> {
        let st: &dyn Storage = &*self.x.roots[t];
        match self.x.archive(policy, why).retire(st, rel, entry, self.x.ctl, &self.folders[t])? {
            Retired::InPlace | Retired::CopiedTo(_) => st.delete_file(rel)?,
            Retired::MovedTo(_) | Retired::Gone => {}
        }
        self.x.host.deleted(t, rel);
        Ok(())
    }
}
