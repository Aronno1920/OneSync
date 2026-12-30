//! Starts a job by itself when its files change.
//!
//! Every job has a [`Guard`] with a thread of its own. A server that does not answer can block
//! every look at a folder for many seconds, and that must not concern the other jobs.
//!
//! The operating system reports what changes. A report says little: programs touch files without
//! changing them, temporary files come and go, and synchronizing causes reports as well. So each
//! path is compared with the records of the last synchronization, and only a real difference
//! starts the job. The way from a report to a start:
//!
//! 1. [`Shared::hear`] collects the paths, on the thread of the operating system's reports.
//! 2. [`Watch::weigh`] waits until nothing has changed for a moment, then judges them. Files that
//!    are still being written have to wait on their own, see [`Watch::check_open`].
//! 3. [`Watch::launch`] starts the job, or says in the log what it is waiting for.
//!
//! Reports can get lost: too many at once, a drive that is unplugged, a computer that sleeps, a
//! folder that is replaced. Whenever that may have happened, and in long intervals just to be
//! sure, [`compare`] looks for differences quietly.

pub mod system;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::filter::{FilterSet, FolderScan, Status};
use crate::i18n::Text;
use crate::model::{Job, Location, LogLevel, Root};
use crate::plan::hour_apart;
use crate::scan::{self, key};
use crate::session::End;
use crate::storage::{self, check_rel, is_reserved, Control, Entry, Kind, SharedStorage};
use crate::text;
use crate::vars;
use chrono::Local;
use notify::event::{EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Condvar, Mutex};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use system::{folder_id, is_being_written, FolderId};

const fn seconds(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// How often to see whether a folder is still the same one. This costs next to nothing.
const LOOK: Duration = seconds(3);
/// How often to look for a folder that is missing or could not be watched.
const SEARCH: Duration = seconds(10);
/// The same for servers: one that is switched off can block every look for many seconds.
const LOOK_SERVER: Duration = seconds(15);
const SEARCH_SERVER: Duration = seconds(60);
/// Changes that never pause start the job nevertheless, after this time or five pauses.
const LONGEST: Duration = seconds(30);
/// How often to see whether a program has finished writing a file.
const OPEN: Duration = seconds(5);
const HOUR: Duration = seconds(3600);
/// Pause before the first repetition of a run that failed. Doubles every time.
const AGAIN: Duration = seconds(300);
const REPETITIONS: u32 = 3;
/// More paths than this are not judged one by one.
const MANY: usize = 20_000;
/// A folder whose watchers end again and again, or that is another one with every look, is on a
/// device that is not good at this. After so many times it is not relied on any more.
const PATIENCE: u32 = 4;
/// Files to name in the log at once.
const NAMED: usize = 10;

/// A file or folder of the job: the number of the root and the path in it.
type Spot = (usize, String);

/// Watches the folders of a job as long as it exists.
pub struct Guard {
    job: Job,
    shared: Arc<Shared>,
    /// Closed when the thread ends.
    ended: Receiver<()>,
}

impl Guard {
    /// `None` if the job does not start with changes or is not ready yet.
    pub fn new(eng: &Arc<Engine>, job: &Job) -> Option<Self> {
        let ready = job.roots.len() > 1
            && job.roots.iter().all(|r| r.location.is_configured())
            && job.source.is_none_or(|s| s < job.roots.len());
        if !ready {
            return None;
        }
        let shared = Arc::new(Shared::default());
        let watch = Watch::new(eng.clone(), job.clone(), shared.clone())?;
        let (alive, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let _alive: mpsc::Sender<()> = alive;
            watch.run();
        });
        Some(Self { job: job.clone(), shared, ended })
    }

    /// Whether this is still the way to watch the job.
    pub fn fits(&self, job: &Job) -> bool {
        let what = |j: &Job| {
            let a = &j.automation;
            let times = (a.on_change_min, a.settle_sec, a.compare_min);
            (times, j.source, j.propagate_deletions, j.propagate_modifications, j.rules.ignore_dst)
        };
        let (a, b) = (&self.job, job);
        what(a) == what(b) && a.roots == b.roots && a.include == b.include && a.exclude == b.exclude
    }

    pub fn is_alive(&self) -> bool {
        self.ended.try_recv() != Err(mpsc::TryRecvError::Disconnected)
    }

    /// Unix time of the last start because of changes.
    pub fn last_start(&self) -> i64 {
        self.shared.started.load(SeqCst)
    }

    /// Ask it to end without waiting for that.
    pub fn stop(&self) {
        self.shared.stopped.store(true, SeqCst);
        self.shared.call();
    }

    /// Wait until it has ended after [`Guard::stop`], but not for a server that does not answer.
    pub fn wait(&self, until: Instant) {
        let _ = self.ended.recv_timeout(until.saturating_duration_since(Instant::now()));
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------- reports

/// What the threads that hear about changes tell the one that decides.
#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    stopped: AtomicBool,
    started: AtomicI64,
}

#[derive(Default)]
struct Inbox {
    /// `true` for a folder that may have arrived with everything in it.
    changed: HashMap<Spot, bool>,
    /// There was more than could be reported.
    incomplete: bool,
    /// Time of the first and the last report.
    times: Option<(Instant, Instant)>,
    /// Watchers that will not report anything any more: the number and the reason, if they know
    /// one.
    deaf: Vec<(u64, Option<String>)>,
    called: bool,
}

impl Shared {
    fn call(&self) {
        self.inbox.lock().called = true;
        self.wake.notify_all();
    }

    fn sleep(&self, time: Duration) {
        let mut inbox = self.inbox.lock();
        if !inbox.called {
            self.wake.wait_for(&mut inbox, time);
        }
        inbox.called = false;
    }

    /// Something happened in root `index`, which was at `top` when watcher `number` began.
    fn hear(&self, index: usize, number: u64, top: &Path, report: notify::Result<notify::Event>) {
        let mut inbox = self.inbox.lock();
        let quiet_before = inbox.times.is_none();
        let mut lost = false;
        let mut why = None;
        match report {
            // It ends with an error, for example when a drive or a server is gone.
            Err(e) => (lost, why) = (true, Some(e.to_string())),
            Ok(e) if e.need_rescan() => inbox.incomplete = true,
            Ok(e) if matches!(e.kind, EventKind::Access(_)) => return,
            Ok(e) => {
                let contents = |k| matches!(k, ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_));
                let moved = !matches!(e.kind, EventKind::Modify(k) if contents(k));
                inbox.incomplete |= e.paths.is_empty();
                let mut news = inbox.incomplete;
                for path in &e.paths {
                    let Ok(inside) = path.strip_prefix(top) else { continue };
                    let names: Vec<_> = inside.components().map(|c| c.as_os_str().to_string_lossy()).collect();
                    if names.is_empty() {
                        // The folder itself was deleted or has another name now.
                        lost |= moved;
                    } else if !is_own(&names) {
                        news = true;
                        if inbox.changed.len() < MANY {
                            *inbox.changed.entry((index, names.join("/"))).or_default() |= moved;
                        } else {
                            inbox.incomplete = true;
                        }
                    }
                }
                if !news && !lost {
                    return;
                }
            }
        }
        if lost {
            inbox.deaf.push((number, why));
        }
        if !lost || !inbox.changed.is_empty() {
            let now = Instant::now();
            inbox.times = Some((inbox.times.map_or(now, |t| t.0), now));
        }
        if lost || quiet_before {
            inbox.called = true;
            self.wake.notify_all();
        }
    }
}

/// OneSync's own files and those that never take part in synchronization.
fn is_own(names: &[impl AsRef<str>]) -> bool {
    names.iter().enumerate().any(|(n, name)| is_reserved(if n == 0 { "" } else { "?" }, name.as_ref()))
}

fn listen(shared: &Arc<Shared>, index: usize, number: u64, base: &Path) -> notify::Result<RecommendedWatcher> {
    let (target, top) = (shared.clone(), base.to_path_buf());
    let mut w = notify::recommended_watcher(move |report| target.hear(index, number, &top, report))?;
    w.watch(base, RecursiveMode::Recursive)?;
    Ok(w)
}

// ---------------------------------------------------------------- folders

/// Where a folder of the job is at the moment.
struct Place {
    storage: SharedStorage,
    identity: String,
    base: PathBuf,
    /// `None` if it cannot be relied on.
    id: Option<FolderId>,
    /// Kept alive to receive reports. `None` if they are not wanted or not possible.
    watcher: Option<RecommendedWatcher>,
}

/// A folder of the job that can be reached through the operating system.
struct Post {
    index: usize,
    on_server: bool,
    /// Changes there start the job. Not so for the destinations of a one-way job.
    watched: bool,
    place: Option<Place>,
    /// Number of the watcher.
    number: u64,
    /// When it began, and how many before it ended soon without a good reason.
    since: Instant,
    losses: u32,
    /// How often there seemed to be another folder.
    exchanged: u32,
    next_look: Instant,
    /// It was missing when last looked for.
    missing: bool,
    /// The log already says that it is missing, or that it cannot be watched.
    told: bool,
}

/// A file that has to wait for the program that uses it.
struct Open {
    next: Instant,
    /// Runs that could not copy it.
    tries: u32,
    told: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Nothing that a synchronization would have to do with.
    Nothing,
    Changed,
    /// It is not complete yet.
    BeingWritten,
}

// ---------------------------------------------------------------- the watch

struct Watch {
    eng: Arc<Engine>,
    job: Job,
    shared: Arc<Shared>,
    posts: Vec<Post>,
    /// Upper and lower case are the same in at least one folder.
    fold: bool,
    pause: Duration,
    longest: Duration,
    interval: Option<Duration>,
    numbers: u64,
    /// Why the job is to start, until it does.
    want: Option<&'static str>,
    not_before: Option<Instant>,
    failures: u32,
    run: Option<JoinHandle<bool>>,
    /// Somebody else has started the job.
    foreign: bool,
    open: HashMap<Spot, Open>,
    /// Differences are to be looked for as soon as possible, or at this time.
    compare: bool,
    next_comparison: Option<Instant>,
    comparison: Option<Comparison>,
    /// What the last comparison found and synchronizing did not change.
    remains: Option<u64>,
    /// What the log says about a start that is held back, and about comparing.
    held: Option<&'static str>,
    told_trouble: bool,
    told_deletions: bool,
}

impl Watch {
    fn new(eng: Arc<Engine>, job: Job, shared: Arc<Shared>) -> Option<Self> {
        let minutes = job.automation.on_change_min?;
        let pause = match minutes {
            0 => seconds(job.automation.settle_sec.clamp(1, 3600)),
            n => seconds(n.min(1_000_000) * 60),
        };
        let interval = job.automation.compare_min.map(|m| seconds(m.clamp(1, 1_000_000) * 60));
        let now = Instant::now();
        let posts = job.roots.iter().enumerate().filter(|(_, r)| is_near(r)).map(|(index, r)| Post {
            index,
            on_server: matches!(&r.location, Location::Folder { path, .. } if path.starts_with(r"\\")),
            watched: job.source.is_none_or(|s| s == index),
            place: None,
            number: 0,
            since: now,
            losses: 0,
            exchanged: 0,
            next_look: now,
            missing: false,
            told: false,
        });
        Some(Self {
            posts: posts.collect(),
            fold: cfg!(any(windows, target_os = "macos"))
                && job.roots.iter().any(|r| matches!(r.location, Location::Folder { .. } | Location::Removable { .. })),
            pause,
            longest: LONGEST.max(pause * 5),
            interval,
            numbers: 0,
            want: None,
            not_before: None,
            failures: 0,
            run: None,
            foreign: false,
            open: HashMap::new(),
            // Files may have changed while OneSync was not running.
            compare: true,
            next_comparison: interval.map(|i| now + i),
            comparison: None,
            remains: None,
            held: None,
            told_trouble: false,
            told_deletions: false,
            eng,
            job,
            shared,
        })
    }

    fn run(mut self) {
        for (_, r) in self.far() {
            let place = r.location.display();
            self.log(LogLevel::Brief, match self.job.automation.compare_min {
                Some(n) => text!("schedule.only_compared", place = place, time = text!("time.minutes", n = n)),
                None => text!("schedule.not_watched", place = place),
            });
        }
        while !self.shared.stopped.load(SeqCst) {
            let time = self.step();
            let before = Instant::now();
            self.shared.sleep(time);
            if before.elapsed() > time + seconds(60) {
                // The computer was asleep. Nobody knows what became of drives and servers.
                self.posts.iter_mut().for_each(|p| (p.place, p.next_look) = (None, Instant::now()));
                self.compare = true;
            }
        }
        self.cancel_comparison();
    }

    /// Roots whose changes matter but which cannot report them: servers without this ability, and
    /// paths that contain the time.
    fn far(&self) -> Vec<(usize, &Root)> {
        let all = self.job.roots.iter().enumerate();
        all.filter(|(i, r)| self.job.source.is_none_or(|s| s == *i) && !is_near(r)).collect()
    }

    fn log(&self, level: LogLevel, text: Text) {
        let name = self.eng.job(&self.job.id).map_or_else(|| self.job.name.clone(), |j| j.name);
        self.eng.log.job(level, &name, text);
    }

    /// Do what there is to do now. Returns how long there will be nothing else.
    fn step(&mut self) -> Duration {
        const SOON: Duration = Duration::from_millis(250);
        if !self.run_is_over() {
            return SOON;
        }
        if self.eng.session(&self.job.id).state().is_active() {
            // Until it ends, the records do not tell its own work from changes.
            self.foreign = true;
            return SOON;
        }
        if std::mem::take(&mut self.foreign) {
            // It has probably done what was wanted.
            self.compare |= self.want.take().is_some() | self.cancel_comparison();
        }
        self.look();
        self.weigh();
        self.check_open();
        self.check_comparison();
        self.launch();
        self.time_left()
    }

    fn time_left(&self) -> Duration {
        let now = Instant::now();
        let mut next = now + LOOK;
        let mut consider = |t: Instant| next = next.min(t);
        self.posts.iter().filter(|p| p.watched).for_each(|p| consider(p.next_look));
        self.open.values().for_each(|o| consider(o.next));
        match self.shared.inbox.lock().times {
            Some((first, last)) => consider((last + self.pause).min(first + self.longest)),
            // Otherwise it has to wait anyway.
            None if self.want.is_none() => self.next_comparison.into_iter().for_each(&mut consider),
            None => {}
        }
        if self.comparison.is_some() {
            consider(now + Duration::from_millis(200));
        }
        if self.want.is_some() {
            consider(self.not_before.unwrap_or(now + seconds(1)));
        }
        next.saturating_duration_since(now).max(Duration::from_millis(20))
    }

    // ------------------------------------------------------------ folders

    /// See where the folders are, and watch those that can be watched again.
    fn look(&mut self) {
        let deaf = std::mem::take(&mut self.shared.inbox.lock().deaf);
        let (mut news, mut troubled) = (Vec::new(), Vec::new());
        for n in 0..self.posts.len() {
            let p = &mut self.posts[n];
            if let Some((_, why)) = deaf.iter().find(|d| d.0 == p.number) {
                let is_there = p.place.as_ref().is_some_and(|x| x.id.is_some() && folder_id(&x.base) == x.id);
                if let (true, Some(why)) = (is_there, why) {
                    p.losses = if p.since.elapsed() < seconds(60) { p.losses + 1 } else { 1 };
                    if p.losses >= PATIENCE {
                        // Regular comparisons have to do. Later it gets another chance.
                        p.losses = 0;
                        p.place.iter_mut().for_each(|x| x.watcher = None);
                        p.next_look = Instant::now() + seconds(600);
                        troubled.push((n, why.clone()));
                        continue;
                    }
                }
                (p.place, p.next_look) = (None, Instant::now());
            }
            if p.watched && p.next_look <= Instant::now() {
                news.push(n);
            }
        }
        for (n, why) in troubled {
            self.tell_trouble(n, why);
        }
        self.visit_all(news);
    }

    /// Say once that a folder cannot be watched.
    fn tell_trouble(&mut self, n: usize, why: String) {
        let p = &mut self.posts[n];
        if !std::mem::replace(&mut p.told, true) {
            let place = self.job.roots[p.index].location.display();
            self.log(LogLevel::Warning, text!("schedule.cannot_watch", place = place, error = why));
        }
    }

    fn visit_all(&mut self, posts: Vec<usize>) {
        let mut news = false;
        for n in posts {
            news |= self.visit(n);
        }
        if news {
            let watched = self.posts.iter().filter_map(|p| p.place.as_ref()).filter(|p| p.watcher.is_some());
            let list: Vec<_> = watched.map(|p| p.storage.display()).collect();
            self.log(LogLevel::Brief, text!("schedule.watching", places = list.join(", ")));
        }
    }

    /// Look at one folder. Returns whether it is watched from now on and was not before.
    fn visit(&mut self, n: usize) -> bool {
        let (job, eng) = (&self.job, self.eng.clone());
        let p = &mut self.posts[n];
        let root = &job.roots[p.index];
        let (look, search) = if p.on_server { (LOOK_SERVER, SEARCH_SERVER) } else { (LOOK, SEARCH) };
        let now = p.place.as_ref().and_then(|x| folder_id(&x.base));
        if let (Some(x), Some(now)) = (&p.place, now) {
            if x.id.is_none_or(|id| id == now) {
                if x.watcher.is_some() || !p.watched {
                    p.next_look = Instant::now() + look;
                    return false;
                }
            } else {
                p.exchanged += 1;
            }
        }
        // Whatever happens from here on, until it is watched again, nobody sees.
        let could_not_watch = p.place.take().is_some_and(|x| x.watcher.is_none());
        let reliable = p.exchanged < PATIENCE || !p.on_server;
        let found = storage::open(&root.location, Local::now()).and_then(|(st, identity)| {
            let base = st.local_path("").filter(|_| matches!(st.root_exists(), Ok(true)));
            let id = base.as_deref().and_then(folder_id);
            let (Some(base), Some(id)) = (base, id) else { return Err(Error::NotFound(st.display().into())) };
            Ok(Place { storage: st, identity, base, id: reliable.then_some(id), watcher: None })
        });
        let Ok(mut place) = found else {
            p.next_look = Instant::now() + search;
            // A folder that was never there may be created by the first synchronization.
            let known = eng.db.knows_root(&job.id, &root.id).unwrap_or(true);
            let first = !std::mem::replace(&mut p.missing, true);
            if first {
                p.told = false;
            }
            if p.watched && (known || job.source.is_some()) {
                self.tell_missing(n);
            }
            return false;
        };
        p.next_look = Instant::now() + look;
        let arrived = std::mem::take(&mut p.missing);
        if arrived {
            // This may have been the reason for a failure.
            self.not_before = None;
        }
        if !p.watched {
            p.told = false;
            p.place = Some(place);
            return false;
        }
        self.numbers += 1;
        (p.number, p.since) = (self.numbers, Instant::now());
        let mut trouble = None;
        match listen(&self.shared, p.index, p.number, &place.base) {
            Ok(w) => place.watcher = Some(w),
            Err(e) => trouble = Some(e.to_string()),
        }
        let bound = eng.db.is_bound(&job.id, &root.id, &place.identity).unwrap_or(false);
        let holds_files = || place.storage.list("").is_ok_and(|l| l.iter().any(|e| !is_reserved("", &e.name)));
        let filled = arrived && !bound && holds_files();
        let watching = place.watcher.is_some();
        p.place = Some(place);
        p.told &= trouble.is_some() && could_not_watch;
        if let Some(why) = trouble {
            p.next_look = Instant::now() + SEARCH_SERVER;
            self.tell_trouble(n, why);
        }
        if filled {
            self.want("schedule.files_changed");
        }
        self.compare |= !could_not_watch || watching;
        watching
    }

    fn tell_missing(&mut self, n: usize) {
        if !std::mem::replace(&mut self.posts[n].told, true) {
            let place = self.job.roots[self.posts[n].index].location.display();
            self.log(LogLevel::Warning, text!("schedule.waiting", place = place));
        }
    }

    // ------------------------------------------------------------ changes

    fn want(&mut self, why: &'static str) {
        self.want = Some(why);
        self.not_before = None;
        self.failures = 0;
    }

    /// Judge the paths that were reported, once it is quiet.
    fn weigh(&mut self) {
        let news = {
            let mut inbox = self.shared.inbox.lock();
            let Some((first, last)) = inbox.times else { return };
            if last.elapsed() < self.pause && first.elapsed() < self.longest {
                return;
            }
            inbox.times = None;
            if std::mem::take(&mut inbox.incomplete) {
                self.compare = true;
            }
            std::mem::take(&mut inbox.changed)
        };
        let filters = FilterSet::new(&self.job.include, &self.job.exclude);
        let mut real = false;
        for (n, (spot, moved)) in news.into_iter().enumerate() {
            // The synchronization looks at everything, so one change is enough.
            if real && (n > 1000 || self.told_deletions || self.job.propagate_deletions) {
                break;
            }
            match self.judge(&filters, &spot, moved) {
                Verdict::Nothing => drop(self.open.remove(&spot)),
                Verdict::Changed => {
                    real = true;
                    self.explain_deletion(&spot);
                }
                Verdict::BeingWritten => {
                    self.open.entry(spot).or_insert(Open { next: Instant::now() + OPEN, tries: 0, told: false });
                }
            }
        }
        if real {
            self.want("schedule.files_changed");
        }
    }

    /// Say once why a deleted file stays in the other folders.
    fn explain_deletion(&mut self, (index, rel): &Spot) {
        let gone = |p: &Place| matches!(p.storage.stat(rel), Ok(None));
        if !self.job.propagate_deletions && !self.told_deletions && self.place(*index).is_some_and(gone) {
            self.told_deletions = true;
            self.log(LogLevel::Brief, text!("schedule.deletions_stay", option = Text::key("rules.deletions")));
        }
    }

    fn place(&self, index: usize) -> Option<&Place> {
        self.posts.iter().find(|p| p.index == index)?.place.as_ref()
    }

    /// Whether a synchronization would have anything to do with this path.
    fn judge(&self, filters: &FilterSet, (index, rel): &Spot, moved: bool) -> Verdict {
        let Some(place) = self.place(*index) else { return Verdict::Nothing };
        if check_rel(rel).is_err() || self.is_left_out(filters, rel) {
            return Verdict::Nothing;
        }
        match place.storage.stat(rel) {
            Ok(now) => self.judge_entry(filters, *index, place, rel, now, moved),
            Err(_) => Verdict::Changed,
        }
    }

    /// A folder above it does not take part.
    fn is_left_out(&self, filters: &FilterSet, rel: &str) -> bool {
        let above = rel.match_indices('/').map(|(n, _)| &rel[..n]);
        !(self.job.include.is_empty() && self.job.exclude.is_empty())
            && above.into_iter().any(|dir| matches!(filters.folder(dir, &nameless(dir)), FolderScan::Skip(_)))
    }

    fn judge_entry(&self, filters: &FilterSet, index: usize, place: &Place, rel: &str, now: Option<Entry>, moved: bool) -> Verdict {
        let (db, root) = (&self.eng.db, &self.job.roots[index].id);
        let key = key(rel, self.fold);
        // Without an answer it counts as unknown, which leads to a synchronization.
        let before = db.seen(&self.job.id, root, &place.identity, &key).unwrap_or(None);
        let inside = || db.seen_inside(&self.job.id, root, &place.identity, &key).unwrap_or(0);
        let left_out = |e: &Entry, s: Status| filters.excludes(rel, e.kind, &[e], s).is_some();
        let Some(now) = now else {
            // Temporary files come and go without a trace.
            return match before {
                Some(e) if left_out(&e, Status::Deleted) => Verdict::Nothing,
                None if inside() == 0 && !is_short_name(rel) => Verdict::Nothing,
                _ => Verdict::Changed,
            };
        };
        match now.kind {
            Kind::Special if before.is_none() => Verdict::Nothing,
            Kind::Special => Verdict::Changed,
            Kind::File => match before {
                Some(e) if self.is_same(&now, &e) => Verdict::Nothing,
                Some(_) if left_out(&now, Status::Changed) => Verdict::Nothing,
                None if left_out(&now, Status::New) => Verdict::Nothing,
                _ if place.storage.local_path(rel).is_some_and(|p| is_being_written(&p)) => Verdict::BeingWritten,
                _ => Verdict::Changed,
            },
            Kind::Folder => {
                let takes_part = match filters.folder(rel, &now) {
                    FolderScan::Skip(_) => return Verdict::Nothing,
                    FolderScan::Traverse => false,
                    FolderScan::Include => !left_out(&now, Status::New),
                };
                match before {
                    Some(e) if e.kind != Kind::Folder => Verdict::Changed,
                    None if takes_part => Verdict::Changed,
                    // The files inside have reports of their own, unless they came with it.
                    _ if !moved => Verdict::Nothing,
                    _ => {
                        let mut left = MANY;
                        match self.judge_inside(filters, index, place, rel, &mut left) {
                            (Verdict::Nothing, n) if n != inside() => Verdict::Changed,
                            (verdict, _) => verdict,
                        }
                    }
                }
            }
        }
    }

    /// The same for everything inside a folder, and how much of it was there before.
    fn judge_inside(&self, filters: &FilterSet, index: usize, place: &Place, dir: &str, left: &mut usize) -> (Verdict, u64) {
        let Ok(list) = place.storage.list(dir) else { return (Verdict::Changed, 0) };
        let (mut verdict, mut known) = (Verdict::Nothing, 0);
        for e in list {
            let rel = storage::join(dir, &e.name);
            if is_reserved(dir, &e.name) || check_rel(&rel).is_err() {
                continue;
            }
            *left = left.saturating_sub(1);
            if *left == 0 {
                return (Verdict::Changed, 0);
            }
            let folder = e.kind == Kind::Folder;
            let mut v = self.judge_entry(filters, index, place, &rel, Some(e), false);
            let (job, root) = (&self.job.id, &self.job.roots[index].id);
            let recorded = self.eng.db.seen(job, root, &place.identity, &key(&rel, self.fold));
            known += recorded.is_ok_and(|r| r.is_some()) as u64;
            if folder && v == Verdict::Nothing {
                let (deeper, n) = self.judge_inside(filters, index, place, &rel, left);
                v = deeper;
                known += n;
            }
            match v {
                Verdict::Changed => return (v, 0),
                Verdict::BeingWritten => verdict = v,
                Verdict::Nothing => {}
            }
        }
        (verdict, known)
    }

    fn is_same(&self, now: &Entry, before: &Entry) -> bool {
        now.same_version(before) || (self.job.rules.ignore_dst && hour_apart(now, before))
    }

    /// See whether the files that had to wait are ready now.
    fn check_open(&mut self) {
        let due: Vec<Spot> = self.open.iter().filter(|(_, o)| o.next <= Instant::now()).map(|(s, _)| s.clone()).collect();
        if due.is_empty() {
            return;
        }
        let filters = FilterSet::new(&self.job.include, &self.job.exclude);
        let mut waiting = Vec::new();
        for spot in due {
            if let Some(o) = self.open.get_mut(&spot) {
                o.next = Instant::now() + OPEN;
            }
            match self.judge(&filters, &spot, false) {
                Verdict::Nothing => drop(self.open.remove(&spot)),
                Verdict::Changed => self.want("schedule.files_changed"),
                Verdict::BeingWritten => waiting.push(spot),
            }
        }
        self.tell_in_use(&waiting);
    }

    /// Write into the log which files follow later, each only once.
    fn tell_in_use(&mut self, files: &[Spot]) {
        let new: Vec<&Spot> = files.iter().filter(|f| self.open.get(f).is_some_and(|o| !o.told)).collect();
        for (index, rel) in new.iter().take(NAMED) {
            let path = self.job.roots[*index].location.display();
            let separator = std::path::MAIN_SEPARATOR_STR;
            let path = format!("{}{separator}{}", path.trim_end_matches(['/', '\\']), rel.replace('/', separator));
            self.log(LogLevel::Brief, text!("schedule.file_in_use", path = path));
        }
        if new.len() > NAMED {
            self.log(LogLevel::Brief, text!("schedule.files_in_use", n = new.len() - NAMED));
        }
        for f in files {
            if let Some(o) = self.open.get_mut(f) {
                o.told = true;
            }
        }
    }

    // ------------------------------------------------------------ comparing

    fn check_comparison(&mut self) {
        // Do not get ahead of changes that are still going on.
        if self.shared.inbox.lock().times.is_some() {
            return;
        }
        if let Some(c) = &self.comparison {
            if !c.thread.is_finished() {
                return;
            }
        }
        if let Some(c) = self.comparison.take() {
            let failed = || (Differences::default(), Some(Error::other(text!("error.internal"))));
            let (found, trouble) = c.thread.join().unwrap_or_else(|_| failed());
            self.next_comparison = self.interval.map(|i| Instant::now() + i);
            // A run that ended meanwhile has probably dealt with what was found before it. Starting
            // the job because of that would be for nothing, so look again.
            if self.last_run() == c.last_run {
                self.take_in(found);
            } else {
                self.compare = true;
            }
            match trouble {
                Some(e) if !std::mem::replace(&mut self.told_trouble, true) => {
                    self.log(LogLevel::Warning, text!("schedule.compare_failed", error = e));
                }
                Some(_) => {}
                None => self.told_trouble = false,
            }
        }
        let due = self.compare || self.next_comparison.is_some_and(|t| t <= Instant::now());
        if due && self.want.is_none() {
            self.compare = false;
            self.comparison = Some(self.start_comparison());
        }
    }

    fn take_in(&mut self, found: Differences) {
        for spot in found.being_written {
            self.open.entry(spot).or_insert(Open { next: Instant::now() + OPEN, tries: 0, told: false });
        }
        // What was found before and is still there cannot be helped by trying again.
        if found.count > 0 && self.remains.replace(found.mark) != Some(found.mark) {
            self.want("schedule.missed_changes");
        }
    }

    fn start_comparison(&self) -> Comparison {
        let near = self.posts.iter().filter(|p| p.watched);
        let near = near.filter_map(|p| p.place.as_ref().map(|x| (p.index, Some((x.storage.clone(), x.identity.clone())))));
        let roots: Vec<_> = near.chain(self.far().into_iter().map(|(i, _)| (i, None))).collect();
        let ctl = Arc::new(Control::default());
        let (eng, job, fold, stop) = (self.eng.clone(), self.job.clone(), self.fold, ctl.clone());
        let last_run = self.last_run();
        Comparison { ctl, last_run, thread: std::thread::spawn(move || compare(&eng, &job, roots, fold, &stop)) }
    }

    fn last_run(&self) -> i64 {
        self.eng.db.last_run(&self.job.id).unwrap_or(0)
    }

    /// Returns whether there was one.
    fn cancel_comparison(&mut self) -> bool {
        self.comparison.take().map(|c| c.ctl.cancel()).is_some()
    }

    // ------------------------------------------------------------ starting

    fn launch(&mut self) {
        let Some(why) = self.want else { return };
        // Nobody needed to know where the destinations are until now. The others may be gone
        // since the last look.
        let due = |p: &Post| p.place.is_some() || p.next_look <= Instant::now();
        self.visit_all((0..self.posts.len()).filter(|n| due(&self.posts[*n])).collect());
        // A folder that does not exist yet will be created. One that was synchronized before is
        // on a drive or share that is away, so wait for it instead of failing.
        let is_needed = |p: &Post| {
            self.job.source == Some(p.index)
                || self.eng.db.knows_root(&self.job.id, &self.job.roots[p.index].id).unwrap_or(true)
        };
        if let Some(n) = self.posts.iter().position(|p| p.place.is_none() && is_needed(p)) {
            return self.tell_missing(n);
        }
        if self.not_before.is_some_and(|t| t > Instant::now()) {
            return;
        }
        if self.eng.edition().check().is_err() {
            return self.hold("schedule.hold.free_over");
        }
        if self.eng.is_paused() {
            return self.hold("schedule.hold.paused");
        }
        if self.eng.is_reviewed(&self.job.id, true) {
            return self.hold("schedule.hold.decided");
        }
        // The analysis sees everything that has happened until now.
        {
            let mut inbox = self.shared.inbox.lock();
            inbox.changed.clear();
            inbox.incomplete = false;
            inbox.times = None;
        }
        // It fails if somebody else was faster, which the next step will see.
        let Ok(run) = self.eng.start_for_changes(&self.job.id) else { return };
        self.log(LogLevel::Brief, text!("schedule.automatic", why = Text::key(why)));
        self.shared.started.store(Local::now().timestamp(), SeqCst);
        self.run = Some(run);
        self.cancel_comparison();
        (self.want, self.held, self.not_before, self.compare) = (None, None, None, false);
    }

    /// Say once why a start has to wait.
    fn hold(&mut self, why: &'static str) {
        if self.held.replace(why) != Some(why) {
            self.log(LogLevel::Brief, Text::key(why));
        }
    }

    /// Whether nothing is running that was started here. Learns from the result.
    fn run_is_over(&mut self) -> bool {
        match self.run.take_if(|r| r.is_finished()) {
            Some(r) => drop(r.join()),
            None => return self.run.is_none(),
        }
        let now = Instant::now();
        self.next_comparison = self.interval.map(|i| now + i);
        // It may have created a folder, or failed because one is gone.
        self.posts.iter_mut().for_each(|p| p.next_look = now);
        let (end, later) = self.eng.session(&self.job.id).end();
        let mut before = std::mem::take(&mut self.open);
        for spot in &later {
            let (tries, told) = before.remove(spot).map_or((0, false), |o| (o.tries + 1, o.told));
            // The reason may be the other folder, where nothing tells when it is over.
            let next = now + (OPEN * (1 << tries.min(16))).min(HOUR);
            self.open.insert(spot.clone(), Open { next, tries, told });
        }
        self.tell_in_use(&later);
        match end {
            End::Failed { passing: true } if self.failures < REPETITIONS => {
                self.want = Some("schedule.again");
                self.not_before = Some(now + AGAIN * (1 << self.failures));
                self.failures += 1;
            }
            _ => self.failures = 0,
        }
        true
    }
}

/// Reachable through the operating system, at a path that stays the same.
fn is_near(r: &Root) -> bool {
    match &r.location {
        Location::Folder { path, .. } | Location::Removable { path, .. } => !vars::is_time_dependent(path),
        _ => false,
    }
}

fn nameless(rel: &str) -> Entry {
    Entry { name: storage::file_name(rel).into(), kind: Kind::Folder, size: 0, mtime: 0, attrs: 0, tag: None }
}

/// Windows may report what happens to a file under its short name, such as `PROGRA~1.TXT`. No
/// record has that name.
fn is_short_name(rel: &str) -> bool {
    cfg!(windows)
        && rel.split('/').any(|name| {
            let (stem, extension) = name.split_once('.').unwrap_or((name, ""));
            let number = stem.rsplit_once('~').map_or("", |(_, n)| n);
            let fits = stem.len() <= 8 && extension.len() <= 3 && stem.len() > number.len() + 1;
            fits && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
        })
}

// ---------------------------------------------------------------- comparing

struct Comparison {
    ctl: Arc<Control>,
    /// The last run of the job when it began.
    last_run: i64,
    thread: JoinHandle<(Differences, Option<Error>)>,
}

/// How the folders differ from the last synchronization.
#[derive(Debug, Default)]
struct Differences {
    count: usize,
    /// Tells these differences from others.
    mark: u64,
    being_written: Vec<Spot>,
}

/// Look for differences without a trace in the log or the history. Roots that were never
/// synchronized are left out: what is in them did not change, it was always there. Those
/// without a storage are opened first. Roots that cannot be read do not keep the others from
/// being compared.
fn compare(
    eng: &Engine,
    job: &Job,
    roots: Vec<(usize, Option<(SharedStorage, String)>)>,
    fold: bool,
    ctl: &Control,
) -> (Differences, Option<Error>) {
    let mut found = Differences::default();
    let mut trouble = None;
    let mut marks = Vec::new();
    for (index, storage) in roots {
        match compare_root(eng, job, index, storage, fold, ctl) {
            Ok((m, w)) => {
                marks.extend(m);
                found.being_written.extend(w);
            }
            Err(Error::Cancelled) => return (Differences::default(), None),
            Err(e) => trouble = Some(e),
        }
    }
    marks.sort_unstable();
    found.count = marks.len();
    let mut h = DefaultHasher::new();
    marks.hash(&mut h);
    found.mark = h.finish();
    (found, trouble)
}

/// A number for every difference, and the files that are not complete yet.
fn compare_root(
    eng: &Engine,
    job: &Job,
    index: usize,
    storage: Option<(SharedStorage, String)>,
    fold: bool,
    ctl: &Control,
) -> Result<(Vec<u64>, Vec<Spot>)> {
    let root = &job.roots[index];
    let (st, identity) = match storage {
        Some(s) => s,
        None => storage::open(&root.location, Local::now())?,
    };
    // A path that contains the time leads to a new folder now and then. All of it is news.
    let is_next = || Ok::<_, Error>(vars::is_time_dependent(&root.location.display()) && eng.db.knows_root(&job.id, &root.id)?);
    if !(eng.db.is_bound(&job.id, &root.id, &identity)? || is_next()?) || !st.root_exists()? {
        return Ok(Default::default());
    }
    let filters = FilterSet::new(&job.include, &job.exclude);
    let scan = scan::scan(&*st, &filters, fold, ctl, &|_, _| {})?;
    let records = eng.db.load(&job.id, &[(root.id.clone(), identity)])?;
    let mut marks = Vec::new();
    let mut being_written = Vec::new();
    let mark = |key: &str, e: Option<&Entry>| {
        let mut h = DefaultHasher::new();
        (index, key, e.map(|e| (e.size, e.mtime, &e.tag))).hash(&mut h);
        h.finish()
    };
    for (key, f) in &scan.items {
        ctl.check()?;
        let status = match records.get(key).and_then(|r| r[0].as_ref()) {
            None => Status::New,
            Some(r) if f.entry.same_version(&r.entry) => continue,
            Some(r) if job.rules.ignore_dst && hour_apart(&f.entry, &r.entry) => continue,
            Some(_) if !job.propagate_modifications => continue,
            Some(_) => Status::Changed,
        };
        if filters.excludes(&f.rel, f.entry.kind, &[&f.entry], status).is_some() {
            continue;
        }
        if f.entry.kind == Kind::File && st.local_path(&f.rel).is_some_and(|p| is_being_written(&p)) {
            being_written.push((index, f.rel.clone()));
        } else {
            marks.push(mark(key, Some(&f.entry)));
        }
    }
    let is_blocked = |key: &str| {
        let above = key.match_indices('/').map(|(n, _)| &key[..n]);
        !scan.blocked.is_empty() && above.chain([key]).any(|k| scan.blocked.contains_key(k))
    };
    for (key, r) in records.iter().filter(|_| job.propagate_deletions) {
        let Some(r) = r[0].as_ref().filter(|_| !scan.items.contains_key(key) && !is_blocked(key)) else { continue };
        if filters.excludes(&r.rel, r.entry.kind, &[&r.entry], Status::Deleted).is_none() {
            marks.push(mark(key, None));
        }
    }
    Ok((marks, being_written))
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, Flag, RemoveKind};
    use notify::Event;

    fn report(s: &Shared, kind: EventKind, paths: &[&str]) {
        let mut e = Event::new(kind);
        e.paths = paths.iter().map(PathBuf::from).collect();
        s.hear(0, 7, Path::new("/top"), Ok(e));
    }

    #[test]
    fn own_files_do_not_count_as_changes() {
        let s = Shared::default();
        let kind = EventKind::Create(CreateKind::Any);
        report(&s, kind, &["/top/_ONESYNC/lock.json"]);
        report(&s, kind, &["/top/sub/abc.onesync-tmp"]);
        assert!(s.inbox.lock().times.is_none());
        // Only at the top does the name belong to OneSync.
        report(&s, kind, &["/top/sub/_onesync"]);
        report(&s, kind, &["/top/a/b.txt"]);
        let inbox = s.inbox.lock();
        assert!(inbox.times.is_some());
        let mut all: Vec<_> = inbox.changed.keys().map(|(_, r)| r.as_str()).collect();
        all.sort_unstable();
        assert_eq!(all, ["a/b.txt", "sub/_onesync"]);
    }

    /// A drive that is somewhere below a folder with the name of the service folder.
    #[test]
    fn only_the_path_inside_the_folder_matters() {
        let s = Shared::default();
        let mut e = Event::new(EventKind::Modify(ModifyKind::Any));
        e.paths = vec![PathBuf::from("/_ONESYNC/data/f")];
        s.hear(0, 1, Path::new("/_ONESYNC/data"), Ok(e));
        assert_eq!(s.inbox.lock().changed.len(), 1);
    }

    #[test]
    fn lost_reports_are_noticed() {
        let s = Shared::default();
        s.hear(0, 7, Path::new("/top"), Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        assert!(std::mem::take(&mut s.inbox.lock().incomplete), "too many at once");
        assert!(s.inbox.lock().deaf.is_empty());
        s.hear(0, 7, Path::new("/top"), Err(notify::Error::generic("gone")));
        assert_eq!(std::mem::take(&mut s.inbox.lock().deaf), [(7, Some("gone".to_string()))]);
        report(&s, EventKind::Remove(RemoveKind::Folder), &["/top"]);
        assert_eq!(std::mem::take(&mut s.inbox.lock().deaf), [(7, None)], "the folder itself");
        // Its time changes with everything that is created in it.
        report(&s, EventKind::Modify(ModifyKind::Data(DataChange::Any)), &["/top"]);
        assert!(s.inbox.lock().deaf.is_empty());
    }

    #[test]
    fn short_names() {
        for (name, short) in [
            ("PROGRA~1", true),
            ("sub/NOTES~12.TXT", true),
            ("~$letter.docx", false),
            ("~WRL0001.tmp", false),
            ("~12.tmp", false),
            ("a long name~1.txt", false),
            ("plain.txt", false),
        ] {
            assert_eq!(is_short_name(name), short && cfg!(windows), "{name}");
        }
    }
}
