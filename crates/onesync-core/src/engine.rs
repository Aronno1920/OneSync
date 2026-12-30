//! All jobs together: the interface used by the desktop program and the command line.

use crate::background;
use crate::config::{self, DataDir, Export};
use crate::db::{Db, RunRecord, Totals};
use crate::edition::Edition;
use crate::error::{Error, Result};
use crate::filter;
use crate::i18n::{self, Text};
use crate::locks::ProcessLock;
use crate::log::Logger;
use crate::model::{AppSettings, ApplyTo, Filter, Job, LogLevel, Profile};
use crate::plan::{Action, Item, ItemStatus, Progress, Question, SideState};
use crate::queue::Queue;
use crate::session::{Choice, Goal, Message, Session, State};
use crate::shadow;
use crate::storage::{file_name, Entry, Kind};
use crate::text;
use crate::transfer::limit::Limiter;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering as Cmp;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Jobs, groups or settings changed.
    Profile,
    /// State, plan or messages of a job changed.
    Job { job: String },
    Finished { job: String, name: String, automatic: bool, success: bool, summary: Text },
    /// A running job waits for a decision.
    Attention { job: String, name: String },
    /// The days of the free edition are over, so that no job starts any more.
    FreeOver,
    /// The program in the background has begun, ended or told something.
    Background,
}

type Sink = Box<dyn Fn(Event) + Send + Sync>;
/// The revision it was made from, what was asked for, and the indices of the items.
type CachedView = (u64, ViewKey, Arc<Vec<u32>>);
type Order = fn(&Item, &Item) -> Cmp;

pub struct Engine {
    pub dir: DataDir,
    pub db: Db,
    pub log: Logger,
    /// Nobody can answer questions, so anything that needs a decision stops the job.
    pub headless: bool,
    profile: RwLock<Profile>,
    /// Jobs that are not in the settings, see `once`.
    once: RwLock<HashMap<String, Job>>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    views: Mutex<HashMap<String, CachedView>>,
    paused: AtomicBool,
    limited: AtomicBool,
    limiter: Arc<Limiter>,
    pub(crate) queue: Arc<Queue>,
    sink: Sink,
    /// This program works in the background, see `background`.
    background: AtomicBool,
    /// Tells the program in the background that the user wants all jobs to be paused.
    pause_wanted: Mutex<Option<ProcessLock>>,
    /// Removes what a killed program has left behind.
    cleaning: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Engine {
    /// The command line often ends sooner than that.
    fn drop(&mut self) {
        if let Some(c) = self.cleaning.lock().take() {
            let _ = c.join();
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(default)]
pub struct ViewKey {
    pub collection: String,
    pub find: String,
    pub sort: String,
    pub descending: bool,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub job: String,
    pub state: State,
    pub automatic: bool,
    pub paused: bool,
    pub activity: Text,
    pub scanned: usize,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Bytes per second at the moment.
    pub rate: u64,
    pub seconds_left: Option<u64>,
    pub failed: u64,
    pub revision: u64,
    pub open_messages: usize,
    pub last_success: Option<i64>,
}

#[derive(Debug, Default, Serialize)]
pub struct Overview {
    pub revision: u64,
    /// Items per collection.
    pub counts: HashMap<&'static str, usize>,
    pub messages: Vec<Message>,
    /// Bytes to be copied into and deleted from each root.
    pub incoming: Vec<u64>,
    pub outgoing: Vec<u64>,
    pub roots: Vec<String>,
    /// Conflicts for which nothing will be or was done.
    pub undecided: usize,
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub revision: u64,
    pub total: usize,
    pub rows: Vec<Row>,
}

#[derive(Debug, Serialize)]
pub struct Row {
    pub index: usize,
    pub path: String,
    pub folder: bool,
    pub status: ItemStatus,
    pub question: Option<Question>,
    pub dest_newer: bool,
    pub action: Action,
    pub proposed: Action,
    pub targets: Vec<usize>,
    pub overridden: bool,
    pub progress: Progress,
    pub note: Option<Text>,
    pub sides: Vec<RowSide>,
}

#[derive(Debug, Serialize)]
pub struct RowSide {
    pub present: bool,
    pub size: u64,
    /// Unix milliseconds.
    pub time: i64,
    pub state: SideState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeverSync {
    Item,
    Extension,
    Folder,
}

impl Engine {
    pub fn open(dir: DataDir, headless: bool, sink: Sink) -> Result<Arc<Self>> {
        let (profile, notes) = config::load(&dir.settings())?;
        i18n::set_language(&profile.settings.language);
        let db = Db::open(&dir.database())?;
        let log = Logger::new(dir.log(), &profile.settings);
        let limiter = Arc::new(Limiter::default());
        limiter.configure(&profile.settings.transfers.limit);
        let queue = Arc::new(Queue::default());
        queue.configure(profile.settings.transfers.jobs, profile.settings.transfers.take_turns);
        for n in notes {
            log.add(LogLevel::Warning, n);
        }
        let cleaning = Mutex::new(shadow::clean_up(dir.locks()));
        Ok(Arc::new(Self {
            db,
            log,
            headless,
            profile: RwLock::new(profile),
            once: RwLock::default(),
            sessions: Mutex::default(),
            views: Mutex::default(),
            paused: AtomicBool::new(false),
            limited: AtomicBool::new(false),
            limiter,
            queue,
            sink,
            background: AtomicBool::new(false),
            pause_wanted: Mutex::default(),
            cleaning,
            dir,
        }))
    }

    pub(crate) fn changed(&self, job: &str) {
        (self.sink)(Event::Job { job: job.into() });
    }
    pub(crate) fn attention(&self, job: &Job) {
        (self.sink)(Event::Attention { job: job.id.clone(), name: job.name.clone() });
    }
    pub(crate) fn finished(&self, job: &Job, automatic: bool, success: bool, summary: Text) {
        (self.sink)(Event::Finished {
            job: job.id.clone(),
            name: job.name.clone(),
            automatic,
            success,
            summary,
        });
    }

    // ------------------------------------------------------------ settings

    pub fn profile(&self) -> Profile {
        self.profile.read().clone()
    }

    pub fn job(&self, id: &str) -> Option<Job> {
        let saved = self.profile.read().jobs.iter().find(|j| j.id == id).cloned();
        saved.or_else(|| self.once.read().get(id).cloned())
    }

    /// Make a job known that is not to be saved. What an earlier run of it has recorded about the
    /// files is of no use: they are simply compared again.
    pub fn add_once(&self, job: Job) -> Result<()> {
        self.ensure_idle(&job.id)?;
        self.db.forget_records(&job.id)?;
        self.once.write().insert(job.id.clone(), job);
        Ok(())
    }

    /// The end of such a job. Only if files are missing, another run has something to continue.
    pub(crate) fn forget_once(&self, job: &str, complete: bool) -> Result<()> {
        if !self.once.read().contains_key(job) {
            return Ok(());
        }
        match complete {
            true => self.db.remove_job(job),
            false => self.db.forget_records(job),
        }
    }

    /// Change settings. Nothing changes in memory unless saving succeeds.
    pub fn update<T>(&self, change: impl FnOnce(&mut Profile) -> Result<T>) -> Result<T> {
        let mut guard = self.profile.write();
        let mut next = guard.clone();
        let out = change(&mut next)?;
        config::save(&self.dir.settings(), &next)?;
        self.follow(&next.settings);
        *guard = next;
        drop(guard);
        (self.sink)(Event::Profile);
        Ok(out)
    }

    fn follow(&self, s: &AppSettings) {
        self.log.configure(s);
        self.limiter.configure(&s.transfers.limit);
        self.queue.configure(s.transfers.jobs, s.transfers.take_turns);
        i18n::set_language(&s.language);
    }

    /// Use the settings that another program has saved. A job that is running ends as it began.
    pub(crate) fn reload(&self) -> Result<()> {
        let (next, notes) = config::load(&self.dir.settings())?;
        for n in notes {
            self.log.add(LogLevel::Warning, n);
        }
        self.follow(&next.settings);
        let old = std::mem::replace(&mut *self.profile.write(), next.clone());
        // Results of a job that is different now, or gone.
        for j in old.jobs.iter().filter(|j| !next.jobs.contains(j)) {
            self.session(&j.id).clear();
        }
        (self.sink)(Event::Profile);
        Ok(())
    }

    fn ensure_idle(&self, id: &str) -> Result<()> {
        if self.sessions.lock().get(id).is_some_and(|s| s.state().is_active()) || self.is_elsewhere(id) {
            return Err(Error::other(text!("error.stop_first")));
        }
        Ok(())
    }

    /// Another program is running this job. This one lets go of it a moment after the end.
    fn is_elsewhere(&self, id: &str) -> bool {
        let locks = self.dir.locks();
        (0..20).all(|n| {
            if n > 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            ProcessLock::is_held(&locks, id)
        })
    }

    /// Add or replace a job. Results of an earlier analysis are discarded. Filters that are
    /// new must be usable; those that were accepted once never get in the way.
    pub fn save_job(&self, job: Job) -> Result<()> {
        for f in job.include.iter().chain(&job.exclude) {
            let old = |j: &Job| j.include.contains(f) || j.exclude.contains(f);
            if let Some(why) = filter::problem(f).filter(|_| !self.profile.read().jobs.iter().any(old)) {
                return Err(Error::other(text!("error.filter", pattern = f.pattern.as_str(), why = why)));
            }
        }
        self.store_job(job)
    }

    fn store_job(&self, job: Job) -> Result<()> {
        self.ensure_idle(&job.id)?;
        if job.name.trim().is_empty() {
            return Err(Error::other(text!("error.job_name")));
        }
        let id = job.id.clone();
        self.update(|p| {
            if p.jobs.iter().any(|j| j.id != job.id && j.name.eq_ignore_ascii_case(job.name.trim())) {
                return Err(Error::other(text!("error.job_exists", name = job.name.trim())));
            }
            let mut job = job;
            job.name = job.name.trim().to_string();
            match p.jobs.iter_mut().find(|j| j.id == job.id) {
                Some(j) => *j = job,
                None => p.jobs.push(job),
            }
            Ok(())
        })?;
        self.session(&id).clear();
        self.changed(&id);
        Ok(())
    }

    /// Remove a job and its sync state. Synchronized files are not touched.
    pub fn remove_job(&self, id: &str) -> Result<()> {
        self.ensure_idle(id)?;
        self.update(|p| {
            p.jobs.retain(|j| j.id != id);
            p.groups.iter_mut().for_each(|g| g.jobs.retain(|j| j != id));
            Ok(())
        })?;
        self.sessions.lock().remove(id);
        self.views.lock().remove(id);
        self.db.remove_job(id)
    }

    /// A name that no job has yet.
    pub fn free_name(&self, wanted: &str) -> String {
        let p = self.profile.read();
        let taken = |n: &str| p.jobs.iter().any(|j| j.name.eq_ignore_ascii_case(n));
        if !taken(wanted) {
            return wanted.to_string();
        }
        (2..).map(|i| format!("{wanted} {i}")).find(|n| !taken(n)).unwrap_or_default()
    }

    /// Jobs by name or ID, in the given order and each only once.
    pub fn find_jobs(&self, names: &[String]) -> Result<Vec<Job>> {
        let p = self.profile.read();
        let mut out: Vec<Job> = Vec::new();
        for n in names {
            let j = p
                .jobs
                .iter()
                .find(|j| j.id.eq_ignore_ascii_case(n) || j.name.eq_ignore_ascii_case(n))
                .ok_or_else(|| Error::other(text!("error.no_job", name = n.as_str())))?;
            if !out.iter().any(|o| o.id == j.id) {
                out.push(j.clone());
            }
        }
        Ok(out)
    }

    pub fn group_jobs(&self, names: &[String]) -> Result<Vec<Job>> {
        let p = self.profile.read();
        let mut out: Vec<Job> = Vec::new();
        for n in names {
            let g = p
                .groups
                .iter()
                .find(|g| g.id.eq_ignore_ascii_case(n) || g.name.eq_ignore_ascii_case(n))
                .ok_or_else(|| Error::other(text!("error.no_group", name = n.as_str())))?;
            for j in p.jobs.iter().filter(|j| g.jobs.contains(&j.id)) {
                if !out.iter().any(|o| o.id == j.id) {
                    out.push(j.clone());
                }
            }
        }
        Ok(out)
    }

    pub fn import(&self, path: &Path, replace_job: Option<&str>) -> Result<()> {
        match Export::read(path)? {
            Export::Application { settings } => self.update(|p| {
                p.settings = settings;
                Ok(())
            }),
            Export::Job { mut job } => {
                match replace_job {
                    Some(id) => job.id = id.to_string(),
                    None => job.name = self.free_name(&job.name),
                }
                self.store_job(*job)
            }
            Export::Profile { profile } => {
                // Added to the existing jobs, so that importing can never lose any.
                let mut jobs = profile.jobs;
                self.update(|p| {
                    for j in &mut jobs {
                        while p.jobs.iter().any(|x| x.name.eq_ignore_ascii_case(&j.name)) {
                            j.name = text!("job.imported_name", name = j.name.as_str()).to_string();
                        }
                        p.jobs.push(j.clone());
                    }
                    p.groups.extend(profile.groups);
                    Ok(())
                })
            }
        }
    }

    // ------------------------------------------------------------ running

    /// From now on, jobs run only as long as the free edition works, or with OneSync Pro. Both
    /// programs begin with this. The tests and measurements of the engine do without it.
    pub fn respect_edition(&self) {
        self.limited.store(true, Relaxed);
    }

    pub fn edition(&self) -> Edition {
        if self.limited.load(Relaxed) {
            Edition::now(&self.dir)
        } else {
            Edition::Pro
        }
    }

    pub(crate) fn free_over(&self) {
        (self.sink)(Event::FreeOver);
    }

    /// From now on, this program works in the background.
    pub(crate) fn work_in_background(&self) {
        self.background.store(true, Relaxed);
        self.log.work_in_background();
    }

    pub fn is_background(&self) -> bool {
        self.background.load(Relaxed)
    }

    pub(crate) fn background_changed(&self) {
        (self.sink)(Event::Background);
    }

    pub fn session(&self, job: &str) -> Arc<Session> {
        self.sessions.lock().entry(job.to_string()).or_insert_with(|| Arc::new(Session::new(job))).clone()
    }

    pub fn start(self: &Arc<Self>, job: &str, goal: Goal, automatic: bool) -> Result<JoinHandle<bool>> {
        self.begin(job, goal, automatic, false)
    }

    /// Synchronize because files changed. This leaves out what is still being written or in use,
    /// for which it reports [`Session::end`] afterwards. The result of an analysis that nobody has
    /// worked on does not hold it back.
    pub fn start_for_changes(self: &Arc<Self>, job: &str) -> Result<JoinHandle<bool>> {
        self.begin(job, Goal::Synchronize, true, true)
    }

    fn begin(self: &Arc<Self>, job: &str, goal: Goal, automatic: bool, careful: bool) -> Result<JoinHandle<bool>> {
        let name = self.job(job).ok_or_else(|| Error::other(text!("error.job_gone")))?.name;
        // What is running already may finish, so that nothing is left half done.
        self.edition().check()?;
        if self.paused.load(Relaxed) {
            return Err(Error::other(text!("error.paused")));
        }
        let s = self.session(job);
        if automatic && self.is_reviewed(job, careful) {
            return Err(Error::other(text!("error.under_review")));
        }
        if !automatic && goal == Goal::Synchronize && s.state() == State::Analyzed && s.open_messages() > 0 {
            return Err(Error::other(text!("error.answer_first")));
        }
        // On the command line, such a job counts as failed, so that the others go on.
        let refuse = !self.headless || self.is_background();
        if refuse && !s.state().is_active() && self.is_elsewhere(job) {
            return Err(Error::other(text!("error.in_progress")));
        }
        if !s.begin(goal, automatic, careful, &self.limiter) {
            return Err(Error::other(text!("error.in_progress")));
        }
        // Here and not in the thread, so that jobs get in line in the order of their start.
        let turn = s.get_in_line(&self.queue, &name);
        self.changed(job);
        let (eng, session) = (self.clone(), s.clone());
        // Each job has a thread of its own, so that no other one has to wait for it.
        let run = std::thread::Builder::new().name(format!("job {name}")).spawn(move || {
            // Whatever goes wrong in one job, it must not look as if it were running for ever.
            let work = std::panic::AssertUnwindSafe(|| session.run(&eng, goal, turn));
            std::panic::catch_unwind(work).unwrap_or_else(|_| session.broke_down(&eng, automatic))
        });
        run.map_err(|e| {
            // The system has no room for another thread.
            let e = Error::io(e, &name);
            s.could_not_run(self, &e);
            e
        })
    }

    /// The user is looking at the plan of a job, or has changed it if `decided`, so that no
    /// automatic run may take its place. Also if this is in the window and the job runs elsewhere.
    pub(crate) fn is_reviewed(&self, job: &str, decided: bool) -> bool {
        let s = self.session(job);
        let here = if decided { s.is_being_decided() } else { s.is_under_review() };
        here || background::is_reviewed(self, job, decided)
    }

    /// Stop a running job, or clear the results of a finished one.
    pub fn stop(&self, job: &str) {
        let s = self.session(job);
        if !s.clear() {
            s.stop();
        }
        self.changed(job);
    }

    pub fn stop_all(&self) {
        let all: Vec<_> = self.sessions.lock().values().cloned().collect();
        all.iter().filter(|s| s.state().is_active()).for_each(|s| s.stop());
    }

    pub fn pause(&self, job: &str, on: bool) {
        self.session(job).control().set_paused(on);
        self.changed(job);
    }

    pub fn pause_all(&self, on: bool) {
        self.paused.store(on, Relaxed);
        if !self.headless {
            let mut wanted = self.pause_wanted.lock();
            if on && wanted.is_none() {
                *wanted = ProcessLock::acquire(&self.dir.locks(), background::PAUSED).ok();
            } else if !on {
                *wanted = None;
            }
        }
        self.log.add(LogLevel::Brief, if on { text!("log.all_paused") } else { text!("log.all_resumed") });
        let all: Vec<_> = self.sessions.lock().values().cloned().collect();
        for s in all {
            if s.state().is_active() {
                s.control().set_paused(on);
            }
        }
        (self.sink)(Event::Profile);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Relaxed)
    }

    pub fn any_active(&self) -> bool {
        self.sessions.lock().values().any(|s| s.state().is_active())
    }

    pub fn answer(&self, job: &str, message: u64, choice: Choice, for_all: bool) -> Result<()> {
        self.session(job).answer(message, choice, for_all)?;
        self.changed(job);
        Ok(())
    }

    pub fn choose(&self, job: &str, items: &[usize], action: Action) -> Result<usize> {
        self.session(job).choose(items, action)
    }

    /// Add an exclusion filter for an item. Takes effect with the next analysis.
    pub fn never_sync(&self, job: &str, item: usize, what: NeverSync) -> Result<Filter> {
        let filter = {
            let s = self.session(job);
            let guard = s.prepared.read();
            let i = guard
                .as_ref()
                .and_then(|p| p.plan.items.get(item))
                .ok_or_else(|| Error::other(text!("error.analyze_again")))?;
            let native = |rel: &str| format!("\\{}", rel.replace('/', "\\"));
            match what {
                NeverSync::Item => {
                    Filter::new(&native(&i.rel), if i.kind == Kind::Folder { ApplyTo::Folders } else { ApplyTo::Files })
                }
                NeverSync::Extension => {
                    let ext = file_name(&i.rel).rsplit_once('.').filter(|(stem, _)| !stem.is_empty());
                    let (_, ext) = ext.ok_or_else(|| Error::other(text!("error.no_extension")))?;
                    Filter::new(&format!("*.{ext}"), ApplyTo::Files)
                }
                NeverSync::Folder => {
                    let folder = crate::storage::parent(&i.rel);
                    if folder.is_empty() {
                        return Err(Error::other(text!("error.no_subfolder")));
                    }
                    Filter::new(&native(folder), ApplyTo::Folders)
                }
            }
        };
        self.ensure_idle(job)?;
        self.update(|p| {
            let j = p.jobs.iter_mut().find(|j| j.id == job).ok_or_else(|| Error::other(text!("error.job_gone")))?;
            if !j.exclude.contains(&filter) {
                j.exclude.push(filter.clone());
            }
            Ok(())
        })?;
        Ok(filter)
    }

    // ------------------------------------------------------------ views

    pub fn status(&self, job: &str) -> Status {
        let s = self.session(job);
        let c = s.counters.read().clone();
        let ctl = s.control();
        let bytes_done = ctl.bytes.load(Relaxed);
        let bytes_total = c.bytes_total.load(Relaxed);
        let rate = ctl.rate();
        let activity = s.activity.lock().clone();
        Status {
            job: job.into(),
            state: s.state(),
            automatic: s.is_automatic(),
            paused: ctl.is_paused(),
            activity,
            scanned: s.scanned.load(Relaxed),
            files_done: c.files_done.load(Relaxed),
            files_total: c.files_total.load(Relaxed),
            bytes_done,
            bytes_total,
            rate,
            seconds_left: (rate > 0).then(|| bytes_total.saturating_sub(bytes_done) / rate),
            failed: c.failed.load(Relaxed),
            revision: s.revision.load(Relaxed),
            open_messages: s.open_messages(),
            last_success: self.db.last_success(job).ok().flatten(),
        }
    }

    pub fn overview(&self, job: &str) -> Overview {
        let s = self.session(job);
        let mut o = Overview {
            revision: s.revision.load(Relaxed),
            messages: s.messages.lock().clone(),
            ..Default::default()
        };
        let guard = s.prepared.read();
        let Some(p) = guard.as_ref() else { return o };
        let n = p.job.roots.len();
        (o.incoming, o.outgoing) = (vec![0; n], vec![0; n]);
        o.roots = p.job.roots.iter().map(|r| r.location.display()).collect();
        o.undecided = p.plan.undecided();
        for i in &p.plan.items {
            for c in COLLECTIONS.iter().filter(|c| in_collection(i, c)) {
                *o.counts.entry(c).or_default() += 1;
            }
            for t in i.targets(&p.rules) {
                match i.action {
                    Action::CopyFrom(s) => o.incoming[t] += i.sides[s].entry.as_ref().map_or(0, |e| e.size),
                    _ => o.outgoing[t] += i.sides[t].entry.as_ref().map_or(0, |e| e.size),
                }
            }
        }
        o
    }

    /// Indices of the items in a view, in display order. Cached until something changes.
    pub fn view(&self, job: &str, key: &ViewKey) -> (u64, Arc<Vec<u32>>) {
        let s = self.session(job);
        let revision = s.revision.load(Relaxed);
        if let Some((r, k, v)) = self.views.lock().get(job) {
            if *r == revision && k == key {
                return (revision, v.clone());
            }
        }
        let guard = s.prepared.read();
        let items: &[Item] = guard.as_ref().map_or(&[], |p| &p.plan.items);
        let needle = Needle::new(&key.find);
        let mut v: Vec<u32> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| in_collection(i, &key.collection) && needle.matches(&i.rel))
            .map(|(n, _)| n as u32)
            .collect();
        fn largest<T: Ord>(i: &Item, of: fn(&Entry) -> T) -> Option<T> {
            i.sides.iter().filter_map(|s| s.entry.as_ref()).map(of).max()
        }
        fn direction(i: &Item) -> usize {
            match i.action {
                Action::Nothing => 0,
                Action::CopyFrom(s) => 1 + s,
                Action::DeleteAll => usize::MAX,
            }
        }
        let by: Option<Order> = match key.sort.as_str() {
            "name" => Some(|a, b| file_name(&a.key).cmp(file_name(&b.key))),
            "size" => Some(|a, b| largest(a, |e| e.size).cmp(&largest(b, |e| e.size))),
            "time" => Some(|a, b| largest(a, |e| e.mtime).cmp(&largest(b, |e| e.mtime))),
            "direction" => Some(|a, b| direction(a).cmp(&direction(b))),
            "status" => Some(|a, b| (a.status as u8).cmp(&(b.status as u8))),
            _ => None,
        };
        if let Some(by) = by {
            v.sort_by(|a, b| by(&items[*a as usize], &items[*b as usize]));
        }
        if key.descending {
            v.reverse();
        }
        let v = Arc::new(v);
        self.views.lock().insert(job.to_string(), (revision, key.clone(), v.clone()));
        (revision, v)
    }

    pub fn page(&self, job: &str, key: &ViewKey, offset: usize, limit: usize) -> Page {
        let (revision, view) = self.view(job, key);
        let s = self.session(job);
        let guard = s.prepared.read();
        let rows = match guard.as_ref() {
            None => vec![],
            Some(p) => view
                .iter()
                .skip(offset)
                .take(limit.min(1000))
                .filter_map(|n| p.plan.items.get(*n as usize).map(|i| row(*n as usize, i, i.targets(&p.rules))))
                .collect(),
        };
        Page { revision, total: view.len(), rows }
    }

    pub fn statistics(&self) -> Result<Vec<(Text, Totals)>> {
        let now = chrono::Utc::now().timestamp();
        Ok(vec![
            (text!("statistics.days", n = 7u64), self.db.totals_since(now - 7 * 86_400)?),
            (text!("statistics.days", n = 30u64), self.db.totals_since(now - 30 * 86_400)?),
            (text!("statistics.all"), self.db.totals_since(0)?),
        ])
    }

    pub fn history(&self, job: Option<&str>) -> Result<Vec<RunRecord>> {
        self.db.runs(job, 200)
    }
}

pub const COLLECTIONS: [&str; 9] =
    ["all", "new", "changed", "deleted", "unchanged", "excluded", "questionable", "overridden", "failed"];

fn in_collection(i: &Item, collection: &str) -> bool {
    match collection {
        "new" => i.status == ItemStatus::New,
        "changed" => i.status == ItemStatus::Changed,
        "deleted" => i.status == ItemStatus::Deleted || i.action == Action::DeleteAll,
        "unchanged" => i.status == ItemStatus::Unchanged,
        "excluded" => i.status == ItemStatus::Excluded,
        "questionable" => i.question.is_some() && i.status != ItemStatus::Excluded,
        "overridden" => i.overridden,
        "failed" => i.progress == Progress::Failed,
        _ => true,
    }
}

struct Needle {
    text: String,
    pattern: Option<crate::filter::FilterSet>,
}

impl Needle {
    fn new(find: &str) -> Self {
        let text = find.trim().replace('\\', "/").to_lowercase();
        let pattern = text.contains(['*', '?']).then(|| {
            crate::filter::FilterSet::new(&[Filter::new(find, ApplyTo::FilesAndFolders)], &[])
        });
        Self { text, pattern }
    }
    fn matches(&self, rel: &str) -> bool {
        match &self.pattern {
            Some(p) => p.matches_name(rel),
            None => self.text.is_empty() || rel.to_lowercase().contains(&self.text),
        }
    }
}

fn row(index: usize, i: &Item, targets: Vec<usize>) -> Row {
    Row {
        index,
        path: i.rel.clone(),
        folder: i.kind == Kind::Folder,
        status: i.status,
        question: i.question,
        dest_newer: i.dest_newer,
        action: i.action,
        proposed: i.proposed,
        targets,
        overridden: i.overridden,
        progress: i.progress,
        note: i.note.clone(),
        sides: i
            .sides
            .iter()
            .map(|s| RowSide {
                present: s.entry.is_some(),
                size: s.entry.as_ref().map_or(0, |e| e.size),
                time: s.entry.as_ref().map_or(0, |e| e.mtime.div_euclid(1_000_000)),
                state: s.state,
            })
            .collect(),
    }
}
