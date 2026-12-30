//! One job at work: analyze, review, synchronize.

use crate::actions;
use crate::background::Borrowed;
use crate::check::{self, Checker, Verdict};
use crate::db::RunRecord;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::exec::{Counters, Executor, Host, OnFailure, Written};
use crate::filter::FilterSet;
use crate::i18n::{Long, Text};
use crate::locks;
use crate::once;
use crate::model::{ErrorClass, Job, KeepIn, Location, LogLevel, OnError, OnWarning, WarningClass};
use crate::plan::{self, Action, Item, ItemStatus, Plan, Progress, Question, Rules, SideState};
use crate::queue::{self, Needs, Queue, Rest, Turn, Use, Why};
use crate::scan::{self, Scan};
use crate::storage::{self, checksum, Caps, Control, Entry, Kind, SharedStorage, Storage};
use crate::text;
use crate::transfer::checkpoint::{version_of, Partial};
use crate::transfer::facts::Machine;
use crate::transfer::limit::Limiter;
use crate::transfer::retry;
use crate::transfer::select::Route;
use crate::transfer::sum::Sum;
use crate::vars;
use crate::versioning::Reason;
use crate::watch::system::is_being_written;
use chrono::{DateTime, Local};
use parking_lot::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Idle,
    /// Another job has to finish first. It goes on by itself, see `queue`.
    Queued,
    Analyzing,
    /// Plan ready for review.
    Analyzed,
    /// Like `Analyzed`, but synchronization follows once all questions are answered.
    Waiting,
    Synchronizing,
    /// Reading files to compare their contents.
    Checking,
    Finished,
    Failed,
}

impl State {
    pub fn is_active(self) -> bool {
        matches!(self, State::Queued | State::Analyzing | State::Waiting | State::Synchronizing | State::Checking)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    Analyze,
    Synchronize,
    /// Analyze, and then read the files that count as the same. Changes nothing.
    Check,
}

/// What a run has come to.
enum Outcome {
    Analyzed,
    Checked(Checked),
    Synchronized,
}

/// Files whose contents are not as they should be, or not known.
#[derive(Default)]
struct Checked {
    files: u64,
    different: u64,
    unread: u64,
    first_problem: Option<Error>,
}

impl Checked {
    fn is_good(&self) -> bool {
        self.different + self.unread == 0
    }
    fn summary(&self) -> Text {
        match self {
            c if c.different > 0 => text!("run.contents", n = c.different),
            c if c.unread > 0 => text!("run.unchecked", n = c.unread),
            c => text!("run.checked", n = c.files),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// Ignore the warning and go on.
    Proceed,
    /// Leave the affected items out and go on.
    Exclude,
    Retry,
    Skip,
    Stop,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: u64,
    /// Unix milliseconds.
    pub time: i64,
    pub level: LogLevel,
    pub text: Text,
    /// Collection that shows the affected items.
    pub collection: Option<&'static str>,
    /// Empty for messages that need no decision.
    pub choices: Vec<Choice>,
    pub answer: Option<Choice>,
    #[serde(skip)]
    warning: Option<WarningClass>,
}

impl Message {
    pub fn is_open(&self) -> bool {
        !self.choices.is_empty() && self.answer.is_none()
    }
}

/// How a run ended, for whoever may start the job again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Done,
    /// Somebody did not want it.
    Stopped,
    Failed {
        /// The reason may be gone after a while.
        passing: bool,
    },
}

/// A plan together with everything needed to carry it out.
pub struct Prepared {
    pub job: Job,
    pub plan: Plan,
    pub rules: Rules,
    roots: Vec<SharedStorage>,
    identities: Vec<(String, String)>,
    missing_roots: Vec<usize>,
    leftovers: Vec<(usize, String)>,
    now: DateTime<Local>,
}

pub struct Session {
    pub job_id: String,
    pub(crate) state: Mutex<State>,
    pub(crate) automatic: Mutex<bool>,
    pub prepared: RwLock<Option<Prepared>>,
    /// Changes whenever items or messages change. Views fetch both again only then.
    pub revision: AtomicU64,
    pub messages: Mutex<Vec<Message>>,
    answered: Condvar,
    ctl: RwLock<Arc<Control>>,
    pub counters: RwLock<Arc<Counters>>,
    pub scanned: AtomicUsize,
    pub activity: Mutex<Text>,
    pub sync_started: Mutex<Option<Instant>>,
    /// Last time the user looked at or changed the plan.
    reviewed: Mutex<Option<Instant>>,
    /// Last time the user made a choice of their own in the plan.
    decided: Mutex<Option<Instant>>,
    /// Files that are in use are left for later instead of waiting for them.
    careful: AtomicBool,
    /// Those files: the folder of the job and the path.
    later: Mutex<Vec<(usize, String)>>,
    /// Somebody has asked the job to stop.
    stopped: AtomicBool,
    /// Set by failures, with whether one of the reasons may be gone after a while.
    trouble: Mutex<Option<bool>>,
    end: Mutex<End>,
    /// Decisions made "for all" and error classes whose retries are used up.
    remembered: Mutex<HashMap<ErrorClass, OnFailure>>,
    asking: Mutex<()>,
    first_error_reported: Mutex<bool>,
    /// Messages whose answer applies to all later errors of the same class.
    for_all_requests: Mutex<HashSet<u64>>,
    /// How many things the job waits for that have nothing to do with its disks.
    resting: Arc<AtomicUsize>,
}

/// How long an open plan holds back automatic runs after the last interaction.
const REVIEW_TIME: Duration = Duration::from_secs(15 * 60);

/// A failure that has to do with something else going on right now.
fn may_pass(e: &Error) -> bool {
    matches!(e, Error::DeviceNotFound(_) | Error::Network(_) | Error::AccessDenied(_) | Error::Locked(_) | Error::DiskFull(_))
}

/// Somebody is working on the file: it is in use, has changed since the analysis or is gone.
fn is_in_flux(e: &Error) -> bool {
    matches!(e, Error::Locked(_) | Error::Stale(_) | Error::NotFound(_))
}

/// The file that is behind an item: the original, or the one whose deletion is passed on.
fn whose(i: &Item) -> (usize, String) {
    let root = match i.action {
        Action::CopyFrom(s) => s,
        _ => i.sides.iter().position(|s| s.state == SideState::Deleted).unwrap_or(0),
    };
    (root, i.sides[root].rel.clone().unwrap_or_else(|| i.rel.clone()))
}

/// Two files, each with the number of its folder.
type Pair = ((usize, String), (usize, String));

impl Session {
    pub fn new(job_id: &str) -> Self {
        Self {
            job_id: job_id.into(),
            state: Mutex::new(State::Idle),
            automatic: Mutex::new(false),
            prepared: RwLock::new(None),
            revision: AtomicU64::new(1),
            messages: Mutex::new(Vec::new()),
            answered: Condvar::new(),
            ctl: RwLock::new(Arc::new(Control::default())),
            counters: RwLock::new(Arc::new(Counters::default())),
            scanned: AtomicUsize::new(0),
            activity: Mutex::default(),
            sync_started: Mutex::new(None),
            reviewed: Mutex::new(None),
            decided: Mutex::new(None),
            careful: AtomicBool::new(false),
            later: Mutex::default(),
            stopped: AtomicBool::new(false),
            trouble: Mutex::new(None),
            end: Mutex::new(End::Done),
            remembered: Mutex::new(HashMap::new()),
            asking: Mutex::new(()),
            first_error_reported: Mutex::new(false),
            for_all_requests: Mutex::default(),
            resting: Arc::default(),
        }
    }

    pub fn state(&self) -> State {
        *self.state.lock()
    }
    /// A plan is on the screen and was made or changed recently.
    pub fn is_under_review(&self) -> bool {
        self.state() == State::Analyzed && self.reviewed.lock().is_some_and(|t| t.elapsed() < REVIEW_TIME)
    }
    /// The user has recently changed the plan on the screen but not carried it out. Another
    /// analysis would throw these choices away.
    pub fn is_being_decided(&self) -> bool {
        self.state() == State::Analyzed && self.decided.lock().is_some_and(|t| t.elapsed() < REVIEW_TIME)
    }
    /// How the last run ended, and the files that it left for later.
    pub fn end(&self) -> (End, Vec<(usize, String)>) {
        (*self.end.lock(), self.later.lock().clone())
    }
    pub fn is_automatic(&self) -> bool {
        *self.automatic.lock()
    }
    pub fn control(&self) -> Arc<Control> {
        self.ctl.read().clone()
    }
    fn touch(&self) {
        self.revision.fetch_add(1, Relaxed);
    }

    /// Reserve the session for a run. `false` when it is busy.
    pub(crate) fn begin(&self, goal: Goal, automatic: bool, careful: bool, limiter: &Arc<Limiter>) -> bool {
        let mut state = self.state.lock();
        if state.is_active() {
            return false;
        }
        // Automatic runs never carry out a plan that somebody left on the screen.
        let fresh = goal != Goal::Synchronize || automatic || *state != State::Analyzed;
        *state = if fresh { State::Analyzing } else { State::Synchronizing };
        *self.automatic.lock() = automatic;
        self.careful.store(careful, Relaxed);
        self.stopped.store(false, Relaxed);
        self.later.lock().clear();
        *self.trouble.lock() = None;
        *self.decided.lock() = None;
        *self.ctl.write() = Arc::new(Control::limited(limiter.clone()));
        *self.counters.write() = Arc::new(Counters::default());
        self.remembered.lock().clear();
        *self.first_error_reported.lock() = false;
        if fresh {
            self.scanned.store(0, Relaxed);
            *self.prepared.write() = None;
            self.messages.lock().clear();
        }
        self.touch();
        true
    }

    /// Discard results. Returns `false` while running.
    pub fn clear(&self) -> bool {
        let mut state = self.state.lock();
        if state.is_active() {
            return false;
        }
        *state = State::Idle;
        *self.prepared.write() = None;
        self.messages.lock().clear();
        self.touch();
        true
    }

    pub fn stop(&self) {
        self.stopped.store(true, Relaxed);
        self.control().cancel();
        self.answered.notify_all();
    }

    // ------------------------------------------------------------ messages

    fn note(&self, eng: &Engine, level: LogLevel, text: impl Into<Text>) {
        let text = text.into();
        eng.log.job(level, &self.name(eng), text.clone());
        if level >= LogLevel::Warning {
            self.post(level, text, None, vec![], None);
        }
    }

    fn name(&self, eng: &Engine) -> String {
        eng.job(&self.job_id).map(|j| j.name).unwrap_or_default()
    }

    fn post(
        &self,
        level: LogLevel,
        text: Text,
        collection: Option<&'static str>,
        choices: Vec<Choice>,
        warning: Option<WarningClass>,
    ) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Relaxed);
        let mut all = self.messages.lock();
        // Thousands of identical failures must not exhaust memory; the log has them all.
        if all.len() >= 1000 && choices.is_empty() {
            return id;
        }
        all.push(Message {
            id,
            time: Local::now().timestamp_millis(),
            level,
            text,
            collection,
            choices,
            answer: None,
            warning,
        });
        drop(all);
        self.touch();
        id
    }

    pub fn open_messages(&self) -> usize {
        self.messages.lock().iter().filter(|m| m.is_open()).count()
    }

    /// Answer a message. `for_all` also applies to later errors of the same class.
    pub fn answer(&self, id: u64, choice: Choice, for_all: bool) -> Result<()> {
        let warning = {
            let mut all = self.messages.lock();
            let m = all.iter_mut().find(|m| m.id == id).ok_or_else(|| Error::other(text!("error.message_gone")))?;
            if let Some(given) = m.answer {
                // Repeating an answer, for example with a double click, changes nothing.
                return if given == choice { Ok(()) } else { Err(Error::other(text!("error.already_answered"))) };
            }
            if !m.choices.contains(&choice) {
                return Err(Error::other(text!("error.not_open")));
            }
            if for_all {
                self.for_all_requests.lock().insert(id);
            }
            m.answer = Some(choice);
            m.warning
        };
        self.touch();
        if self.state() == State::Analyzed {
            *self.decided.lock() = Some(Instant::now());
        }
        if let Some(class) = warning {
            if choice == Choice::Exclude {
                self.exclude(class);
            }
            if choice == Choice::Stop && !self.clear() {
                // Do not wait for the answers to other questions.
                self.stop();
            }
        }
        self.answered.notify_all();
        Ok(())
    }

    /// Block until a message is answered or the run is stopped.
    fn wait_answer(&self, id: u64) -> Result<Choice> {
        let _others_may_go_on = self.rest();
        let ctl = self.control();
        let mut all = self.messages.lock();
        loop {
            if ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            match all.iter().find(|m| m.id == id) {
                Some(Message { answer: Some(c), .. }) => return Ok(*c),
                Some(_) => {}
                None => return Err(Error::Cancelled),
            }
            self.answered.wait_for(&mut all, Duration::from_millis(250));
        }
    }

    // ------------------------------------------------------------ turns

    pub(crate) fn get_in_line(&self, queue: &Arc<Queue>, name: &str) -> Turn {
        queue.enter(name, &self.control(), &self.resting)
    }

    /// Wait until no other job is in the way of this one.
    fn take_turn(&self, eng: &Engine, job: &Job, goal: Goal, turn: &Turn) -> Result<()> {
        let next = self.state();
        let mut told = false;
        let result = turn.wait(needs(job, goal), |other, why| {
            let why = match why {
                Why::Folder => text!("activity.queued.folder", name = other),
                Why::Disk => text!("activity.queued", name = other),
                Why::Limit => text!("activity.queued.limit"),
            };
            *self.activity.lock() = why.clone();
            *self.state.lock() = State::Queued;
            if !std::mem::replace(&mut told, true) {
                eng.log.job(LogLevel::Brief, &job.name, why);
            }
            eng.changed(&self.job_id);
        });
        if told {
            *self.activity.lock() = Text::default();
            *self.state.lock() = next;
            eng.changed(&self.job_id);
        }
        result
    }

    /// Others may run in place of this job as long as this exists and no file is being copied.
    fn rest(&self) -> Rest<'_> {
        queue::rest(&self.resting)
    }

    // ------------------------------------------------------------ run

    /// Execute on the calling thread. Returns whether everything succeeded.
    pub(crate) fn run(&self, eng: &Engine, goal: Goal, turn: Turn) -> bool {
        let automatic = self.is_automatic();
        let Some(job) = eng.job(&self.job_id) else {
            *self.state.lock() = State::Failed;
            return false;
        };
        let _guard = match locks::ProcessLock::acquire(&eng.dir.locks(), &job.id) {
            Ok(g) => g,
            Err(e) => {
                self.note(eng, LogLevel::Error, e);
                *self.end.lock() = End::Failed { passing: true };
                self.finish(eng, State::Failed);
                return false;
            }
        };
        let ready = self.take_turn(eng, &job, goal, &turn);
        let _logons = storage::Logons::of(job.roots.iter().map(|r| &r.location));
        // Not before, because paths may contain the date, and the history shows how long it took.
        let started = Local::now();
        let result = ready.and_then(|()| self.run_inner(eng, &job, goal, started, turn));
        *self.activity.lock() = Text::default();
        *self.sync_started.lock() = None;

        let failed = self.counters.read().failed.load(Relaxed);
        let (state, success) = match &result {
            Ok(Outcome::Analyzed) => (State::Analyzed, true),
            // Without a window, nobody will look at the plan. It must not hold back other runs.
            Ok(Outcome::Checked(c)) => (if eng.headless { State::Finished } else { State::Analyzed }, c.is_good()),
            Ok(Outcome::Synchronized) if failed == 0 => (State::Finished, true),
            Ok(Outcome::Synchronized) => (State::Finished, false),
            Err(Error::Cancelled) => (State::Idle, false),
            Err(e) => {
                self.report_first_error(eng, &job, &e.text());
                self.note(eng, LogLevel::Error, e);
                (State::Failed, false)
            }
        };
        let trouble = *self.trouble.lock();
        *self.end.lock() = match &result {
            Ok(_) if failed == 0 => End::Done,
            Err(Error::Cancelled) if self.stopped.load(Relaxed) => End::Stopped,
            Ok(_) | Err(Error::Cancelled) => End::Failed { passing: trouble.unwrap_or(false) },
            Err(e) => End::Failed { passing: may_pass(e) },
        };
        if matches!(result, Ok(Outcome::Analyzed)) {
            self.finish(eng, state);
            return success;
        }

        let c = self.counters.read().clone();
        let bytes = self.control().bytes.load(Relaxed);
        let copied = c.files_copied.load(Relaxed);
        let processed = self.prepared.read().as_ref().map_or(0, |p| {
            p.plan.items.iter().filter(|i| i.kind == Kind::File).count() as u64
        });
        let bytes_processed = self.prepared.read().as_ref().map_or(0, |p| {
            p.plan
                .items
                .iter()
                .filter_map(|i| i.sides.iter().filter_map(|s| s.entry.as_ref()).map(|e| e.size).max())
                .sum()
        });
        // Nothing is copied, and what was processed is what was read.
        let checked = goal == Goal::Check;
        let (processed, copied) = if checked { (c.files_done.load(Relaxed), 0) } else { (processed, copied) };
        let (bytes_processed, bytes) = if checked { (bytes, 0) } else { (bytes_processed, bytes) };
        let undecided = self.prepared.read().as_ref().map_or(0, |p| if checked { 0 } else { p.plan.undecided() });
        let later = self.later.lock().len();
        let summary = match &result {
            Err(e) => e.text(),
            Ok(Outcome::Checked(c)) => c.summary(),
            Ok(_) if failed > 0 => text!("run.problems", n = failed),
            Ok(_) if undecided > 0 => text!("run.unresolved", n = undecided),
            Ok(_) if later > 0 => text!("run.later", n = later),
            Ok(_) => text!("run.success"),
        };
        let finished = Local::now();
        let line = if checked {
            text!("log.check_finished", job = job.name.as_str(), files = Long(processed), bytes = Long(bytes_processed))
        } else {
            text!(
                "log.finished",
                job = job.name.as_str(),
                processed = Long(processed),
                copied = Long(copied),
                bytes_processed = Long(bytes_processed),
                bytes = Long(bytes),
            )
        };
        if success && undecided == 0 && later == 0 {
            eng.log.add(LogLevel::Brief, line);
        } else {
            let level = if success { LogLevel::Brief } else { LogLevel::Warning };
            eng.log.add(level, text!("log.finished_result", summary = line, result = summary.clone()));
        }
        let run = RunRecord {
            job: job.id.clone(),
            job_name: job.name.clone(),
            started: started.timestamp(),
            finished: finished.timestamp(),
            automatic,
            checked,
            success,
            summary: summary.clone(),
            files_processed: processed,
            files_copied: copied,
            bytes_processed,
            bytes_copied: bytes,
        };
        if let Err(e) = eng.db.add_run(&run).and_then(|()| eng.forget_once(&job.id, success)) {
            eng.log.add(LogLevel::Warning, e);
        }
        if checked {
            if !success {
                self.report_first_error(eng, &job, &summary);
            }
            self.finish(eng, state);
            eng.finished(&job, automatic, success, summary);
            return success;
        }
        let mut vars = self.variables(eng, &job, started, if success { None } else { Some(&summary) });
        let f = "%Y-%m-%d %H:%M:%S";
        vars.insert("ets", finished.format(f).to_string());
        for (n, v) in [("ipn", processed), ("icn", copied), ("bpn", bytes_processed), ("bcn", bytes)] {
            vars.insert(n, v.to_string());
        }
        for (n, v, d) in [
            ("mbpn", bytes_processed, 1u64 << 20),
            ("mbcn", bytes, 1 << 20),
            ("gbpn", bytes_processed, 1 << 30),
            ("gbcn", bytes, 1 << 30),
        ] {
            vars.insert(n, format!("{:.2}", v as f64 / d as f64));
        }
        self.custom_action(eng, &job, |a| &a.after, &vars);
        self.finish(eng, state);
        eng.finished(&job, automatic, success, summary);
        success
    }

    /// The thread of a run has ended in the middle, because of an error in the program.
    pub(crate) fn broke_down(&self, eng: &Engine, automatic: bool) -> bool {
        let e = Error::other(text!("error.internal"));
        self.could_not_run(eng, &e);
        if let Some(job) = eng.job(&self.job_id) {
            eng.finished(&job, automatic, false, e.text());
        }
        false
    }

    /// End a run that has begun but cannot go on.
    pub(crate) fn could_not_run(&self, eng: &Engine, e: &Error) {
        *self.activity.lock() = Text::default();
        *self.sync_started.lock() = None;
        *self.end.lock() = End::Failed { passing: may_pass(e) };
        self.note(eng, LogLevel::Error, e);
        self.finish(eng, State::Failed);
    }

    fn finish(&self, eng: &Engine, state: State) {
        if state != State::Analyzed {
            // Nobody waits for these answers any more.
            self.messages.lock().iter_mut().filter(|m| m.is_open()).for_each(|m| m.choices.clear());
        }
        *self.reviewed.lock() = Some(Instant::now());
        *self.state.lock() = state;
        self.touch();
        eng.changed(&self.job_id);
    }

    fn run_inner(&self, eng: &Engine, job: &Job, goal: Goal, started: DateTime<Local>, mut turn: Turn) -> Result<Outcome> {
        if self.state() == State::Analyzing {
            let vars = self.variables(eng, job, started, None);
            self.custom_action(eng, job, |a| &a.before, &vars);
            eng.log.add(LogLevel::Brief, text!("log.analysis_started", job = job.name.as_str()));
            let prepared = self.analyze(eng, job, started)?;
            eng.log.add(LogLevel::Brief, text!("log.analysis_finished", job = job.name.as_str()));
            *self.prepared.write() = Some(prepared);
            self.touch();
            if goal == Goal::Check {
                let found = self.check_contents(eng, job)?;
                if !eng.headless {
                    // The plan stays on the screen, and somebody may carry it out.
                    self.raise_warnings(eng, job, goal)?;
                }
                return Ok(Outcome::Checked(found));
            }
            self.raise_warnings(eng, job, goal)?;
            self.control().check()?;
            eng.changed(&self.job_id);
            if goal == Goal::Analyze {
                return Ok(Outcome::Analyzed);
            }
            // Give the user the chance to answer, then continue without another click.
            let open: Vec<u64> = self.messages.lock().iter().filter(|m| m.is_open()).map(|m| m.id).collect();
            let asked = !open.is_empty();
            if asked {
                *self.state.lock() = State::Waiting;
                eng.changed(&self.job_id);
                eng.attention(job);
            }
            if asked {
                // Nothing has been changed yet, and the answers may take days. Every file is
                // looked at again before it is changed.
                drop(turn);
                for id in open {
                    if self.wait_answer(id)? == Choice::Stop {
                        return Err(Error::Cancelled);
                    }
                }
                turn = self.get_in_line(&eng.queue, &job.name);
            }
            *self.state.lock() = State::Synchronizing;
            if asked {
                self.take_turn(eng, job, goal, &turn)?;
            }
        }
        eng.log.add(LogLevel::Brief, text!("log.sync_started", job = job.name.as_str()));
        *self.sync_started.lock() = Some(Instant::now());
        eng.changed(&self.job_id);
        let result = self.synchronize(eng);
        drop(turn);
        eng.log.add(LogLevel::Brief, text!("log.sync_finished", job = job.name.as_str()));
        result.map(|()| Outcome::Synchronized)
    }

    // ------------------------------------------------------------ analysis

    /// Repeat `op` according to the error policy, for problems with a whole folder.
    fn persist<T>(&self, eng: &Engine, job: &Job, mut op: impl FnMut() -> Result<T>) -> Result<T> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let e = match op() {
                Ok(v) => return Ok(v),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => e,
            };
            if self.on_failure(eng, job, None, &e, attempt) != OnFailure::Retry {
                return Err(e);
            }
        }
    }

    fn analyze(&self, eng: &Engine, job: &Job, now: DateTime<Local>) -> Result<Prepared> {
        let ctl = self.control();
        if job.roots.len() < 2 || job.roots.iter().any(|r| !r.location.is_configured()) {
            return Err(Error::other(text!("error.two_folders")));
        }
        if job.source.is_some_and(|s| s >= job.roots.len()) {
            return Err(Error::other(text!("error.source_again")));
        }
        let mut roots: Vec<SharedStorage> = Vec::new();
        let mut identities = Vec::new();
        for r in &job.roots {
            *self.activity.lock() = text!("activity.connecting", place = r.location.display());
            let (st, identity) = self.persist(eng, job, || storage::open(&r.location, now))?;
            identities.push((r.id.clone(), identity));
            roots.push(st);
        }
        check_overlap(&roots, job)?;

        let records = eng.db.load(&job.id, &identities)?;
        let mut missing_roots = Vec::new();
        for (i, st) in roots.iter().enumerate() {
            let known = records.values().any(|r| r[i].is_some());
            self.persist(eng, job, || {
                if st.root_exists()? {
                    return Ok(());
                }
                if known {
                    // Never mistake a missing folder for a folder whose files were deleted.
                    return Err(Error::DeviceNotFound(text!("error.folder_missing", path = st.display())));
                }
                if job.source == Some(i) {
                    return Err(Error::NotFound(text!("error.source_folder", path = st.display())));
                }
                missing_roots.push(i);
                Ok(())
            })?;
        }
        if missing_roots.len() == roots.len() {
            return Err(Error::other(text!("error.no_folder_exists")));
        }

        let caps: Vec<Caps> = roots.iter().map(|r| r.caps()).collect();
        let fold = caps.iter().any(|c| c.case_insensitive);
        let filters = FilterSet::new(&job.include, &job.exclude);
        let open_files = eng.db.open_files(&job.id)?;
        let seen: Vec<AtomicUsize> = roots.iter().map(|_| AtomicUsize::new(0)).collect();
        let mut scans: Vec<Scan> = std::thread::scope(|scope| {
            let handles: Vec<_> = roots
                .iter()
                .enumerate()
                .map(|(i, st)| {
                    let (ctl, filters, seen, missing) = (&ctl, &filters, &seen, missing_roots.contains(&i));
                    let open = open_files.iter().filter(move |(root, _)| *root == job.roots[i].id).map(|(_, key)| key);
                    scope.spawn(move || {
                        if missing {
                            return Ok(Scan::default());
                        }
                        let mut scan = self.persist(eng, job, || {
                            scan::scan(&**st, filters, fold, ctl, &|dir, n| {
                                seen[i].store(n, Relaxed);
                                self.scanned.store(seen.iter().map(|s| s.load(Relaxed)).sum(), Relaxed);
                                *self.activity.lock() = text!("activity.reading", place = st.display(), folder = dir);
                            })
                        })?;
                        scan::look_again(&**st, &mut scan, open);
                        eng.log.add(LogLevel::Brief, text!("log.metadata", place = st.display()));
                        Ok(scan)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err(Error::other(text!("error.internal")))))
                .collect::<Result<_>>()
        })?;
        *self.activity.lock() = text!("activity.comparing");
        for (st, s) in roots.iter().zip(&scans) {
            self.report_scan_errors(eng, job, &st.display(), s)?;
        }

        let rules = Rules {
            source: job.source,
            propagate_deletions: job.propagate_deletions,
            propagate_modifications: job.propagate_modifications,
            ignore_dst: job.rules.ignore_dst,
        };
        // Storages that do not keep times leave questions open that only the contents can
        // answer. They are collected first, to be answered several at a time.
        let questions: Mutex<Vec<Pair>> = Mutex::default();
        let ask = |i: usize, a: &str, j: usize, b: &str| {
            questions.lock().push(((i, a.to_string()), (j, b.to_string())));
            None
        };
        let mut plan = plan::build(&scans, &records, &caps, &rules, &filters, &ask);
        let questions = questions.into_inner();
        if !questions.is_empty() {
            let answers = self.compare_contents(questions, &roots, &scans, fold, &ctl);
            ctl.check()?;
            let same = |i: usize, a: &str, j: usize, b: &str| answers.get(&((i, a.to_string()), (j, b.to_string()))).copied();
            plan = plan::build(&scans, &records, &caps, &rules, &filters, &same);
            if self.find_times(&plan, &roots, &mut scans, &ctl) {
                // Now the proposals are about the times of the originals.
                plan = plan::build(&scans, &records, &caps, &rules, &filters, &same);
            }
        } else if self.find_times(&plan, &roots, &mut scans, &ctl) {
            plan = plan::build(&scans, &records, &caps, &rules, &filters, &|_, _, _, _| None);
        }
        ctl.check()?;
        if self.careful.load(Relaxed) {
            self.set_aside(&mut plan, &roots, &ctl);
        }
        let leftovers = scans
            .iter()
            .enumerate()
            .flat_map(|(i, s)| s.leftovers.iter().map(move |(rel, e)| (i, rel, e)))
            .filter(|(i, rel, e)| is_abandoned(&job.id, &*roots[*i], rel, e))
            .map(|(i, rel, _)| (i, rel.clone()))
            .collect();
        Ok(Prepared { job: job.clone(), plan, rules, roots, identities, missing_roots, leftovers, now })
    }

    /// Take files out of the plan that programs are still writing. A copy would be incomplete,
    /// even if it is made without an error.
    fn set_aside(&self, plan: &mut Plan, roots: &[SharedStorage], ctl: &Control) {
        let from = |i: &Item| match i.action {
            Action::CopyFrom(s) if i.kind == Kind::File => Some((s, i.sides[s].rel.clone()?)),
            _ => None,
        };
        let copies: Vec<(usize, (usize, String))> =
            plan.items.iter().enumerate().filter_map(|(n, i)| Some((n, from(i)?))).collect();
        let found = Mutex::new(Vec::new());
        at_once(&copies, roots, |(n, (s, rel))| {
            let path = roots[*s].local_path(rel).filter(|_| ctl.check().is_ok());
            if path.is_some_and(|p| is_being_written(&p)) {
                found.lock().push((*n, (*s, rel.clone())));
            }
        });
        for (n, file) in found.into_inner() {
            let i = &mut plan.items[n];
            (i.action, i.proposed) = (Action::Nothing, Action::Nothing);
            (i.question, i.dest_newer) = (None, false);
            i.status = ItemStatus::Excluded;
            i.note = Some(text!("note.being_written"));
            self.later.lock().push(file);
        }
    }

    /// Find out which files with equal sizes have equal contents. No answer means that nobody
    /// knows.
    fn compare_contents(
        &self,
        questions: Vec<Pair>,
        roots: &[SharedStorage],
        scans: &[Scan],
        fold: bool,
        ctl: &Control,
    ) -> HashMap<Pair, bool> {
        let answers: Mutex<HashMap<Pair, bool>> = Mutex::default();
        let same = |((i, a), (j, b)): &Pair| -> Result<bool> {
            // Some storages know the time of the original, but listings do not show it.
            let time = |i: usize, rel: &str| -> Result<i64> {
                if roots[i].caps().keeps_mtime {
                    if let Some(f) = scans[i].items.get(&scan::key(rel, fold)) {
                        return Ok(f.entry.mtime);
                    }
                }
                Ok(roots[i].stat(rel)?.ok_or_else(|| Error::NotFound(rel.into()))?.mtime)
            };
            if plan::same_time(time(*i, a)?, time(*j, b)?) {
                return Ok(true);
            }
            let hash = |i: usize, rel: &str| retry::persist(ctl, || checksum(&*roots[i], rel, ctl));
            Ok(hash(*i, a)? == hash(*j, b)?)
        };
        at_once(&questions, roots, |q| {
            if ctl.check().is_err() {
                return;
            }
            *self.activity.lock() = text!("activity.comparing_content", path = q.0 .1.as_str());
            if let Ok(answer) = same(q) {
                answers.lock().insert(q.clone(), answer);
            }
        });
        answers.into_inner()
    }

    /// Different versions of a file are proposed by age. Where listings only show when a file
    /// was sent, the storage may still know the time of the original. Returns `true` if
    /// something was found out.
    fn find_times(&self, plan: &Plan, roots: &[SharedStorage], scans: &mut [Scan], ctl: &Control) -> bool {
        let mut unsure: Vec<(usize, &str, &str)> = Vec::new();
        for item in plan.items.iter().filter(|i| i.question == Some(Question::ModifiedTwice)) {
            for (i, side) in item.sides.iter().enumerate().filter(|(i, _)| !roots[*i].caps().keeps_mtime) {
                unsure.extend(side.rel.as_deref().map(|rel| (i, item.key.as_str(), rel)));
            }
        }
        let found = Mutex::new(Vec::new());
        at_once(&unsure, roots, |(i, key, rel)| {
            if let Ok(Some(now)) = ctl.check().and_then(|()| roots[*i].stat(rel)) {
                found.lock().push((*i, *key, now));
            }
        });
        let mut news = false;
        for (i, key, now) in found.into_inner() {
            if let Some(f) = scans[i].items.get_mut(key).filter(|f| f.entry.same_version(&now)) {
                news |= std::mem::replace(&mut f.entry.mtime, now.mtime) != now.mtime;
            }
        }
        news
    }

    fn report_scan_errors(&self, eng: &Engine, job: &Job, place: &str, s: &Scan) -> Result<()> {
        let Some((_, first)) = s.errors.first() else { return Ok(()) };
        for (rel, e) in &s.errors {
            let item = text!("log.item", path = rel.as_str(), text = e);
            eng.log.job(LogLevel::Warning, &job.name, text!("log.item", path = place, text = item));
        }
        let text = text!("warning.unreadable", n = s.errors.len(), place = place, error = first);
        match job.handling.error(first.class(), self.is_automatic()) {
            OnError::Stop => Err(Error::other(text)),
            OnError::Alert if !eng.headless => {
                self.post(LogLevel::Error, text, Some("excluded"), vec![Choice::Proceed, Choice::Stop], Some(WarningClass::Other));
                Ok(())
            }
            _ => {
                self.post(LogLevel::Warning, text, Some("excluded"), vec![], None);
                Ok(())
            }
        }
    }

    /// Read all files that count as the same, and mark those whose contents are not.
    fn check_contents(&self, eng: &Engine, job: &Job) -> Result<Checked> {
        let ctl = self.control();
        let known = eng.db.sums(&job.id)?;
        // The files with their positions in the plan, their keys and the versions on record.
        let (mut files, mut which) = (Vec::new(), Vec::new());
        let roots = {
            let guard = self.prepared.read();
            let p = guard.as_ref().ok_or_else(|| Error::other(text!("error.analyze_first")))?;
            let same = |i: &Item| i.kind == Kind::File && i.status != ItemStatus::Excluded && i.in_sync();
            for (n, i) in p.plan.items.iter().enumerate().filter(|(_, i)| same(i)) {
                let sides = i.sides.iter().map(|s| s.rel.clone().zip(s.entry.clone())).collect::<Option<Vec<_>>>();
                let Some(sides) = sides else { continue };
                let version = i.recorded();
                let known = known.get(&i.key).filter(|(v, _)| Some(*v) == version).map(|(_, sum)| *sum);
                files.push(check::File { sides, known });
                which.push((n, i.key.clone(), version));
            }
            p.roots.clone()
        };
        eng.log.add(LogLevel::Brief, text!("log.check_started", job = job.name.as_str()));
        *self.state.lock() = State::Checking;
        eng.changed(&self.job_id);

        let mark = |n: usize, change: &dyn Fn(&mut Item)| {
            if let Some(p) = self.prepared.write().as_mut() {
                change(&mut p.plan.items[n]);
            }
            self.touch();
        };
        let found = Mutex::new(Checked::default());
        let sums: Mutex<Vec<(String, i64, Sum)>> = Mutex::default();
        let save = |all: Vec<(String, i64, Sum)>| {
            if let Err(e) = eng.db.save_sums(&job.id, &all) {
                eng.log.add(LogLevel::Warning, e);
            }
        };
        let begins = |f: usize| *self.activity.lock() = text!("activity.checking", path = files[f].sides[0].0.as_str());
        let ends = |f: usize, verdict: Verdict| {
            let (n, key, version) = &which[f];
            let mut now = found.lock();
            now.files += !matches!(verdict, Verdict::Moved | Verdict::Unread(..)) as u64;
            match verdict {
                Verdict::Same(sum) => {
                    drop(now);
                    if let Some(v) = version.filter(|_| files[f].known != Some(sum)) {
                        let mut some = sums.lock();
                        some.push((key.clone(), v, sum));
                        if some.len() >= 2000 {
                            save(std::mem::take(&mut *some));
                        }
                    }
                }
                Verdict::Different { groups, changed, error } => {
                    now.different += 1;
                    drop(now);
                    // Taking parts over from a damaged version would keep the damage.
                    let _ = eng.db.forget_parts(&job.id, key);
                    let where_ = changed.iter().map(|i| Text::Plain(roots[*i].display())).reduce(|a, b| text!("warning.list", a = a, b = b));
                    let note = match (where_, error) {
                        (Some(places), Some(e)) => text!("note.contents_unreadable", places = places, error = e),
                        (Some(places), None) => text!("note.contents_changed", places = places),
                        (None, _) => text!("note.contents_differ"),
                    };
                    let path = std::path::MAIN_SEPARATOR_STR;
                    let path = format!("{path}{}", files[f].sides[0].0.replace('/', path));
                    eng.log.job(LogLevel::Error, &job.name, text!("log.item", path = path, text = note.clone()));
                    mark(*n, &|i| i.found_different(&groups, note.clone()));
                    eng.changed(&self.job_id);
                }
                Verdict::Unread(_, e) => {
                    now.unread += 1;
                    now.first_problem.get_or_insert(e.clone());
                    drop(now);
                    eng.log.job(LogLevel::Warning, &job.name, e.text());
                    mark(*n, &|i| i.note = Some(e.text()));
                }
                // The next synchronization looks after it.
                Verdict::Moved => {}
            }
        };
        let (machine, wish) = (Machine::now(), eng.profile().settings.transfers);
        let route = |r: &SharedStorage| Route { from: r.place(), to: r.place(), machine, wish: wish.clone(), verify: false };
        let counters = self.counters.read().clone();
        let checker = Checker { roots: &roots, ctl: &ctl, counters: &counters, routes: roots.iter().map(route).collect() };
        let result = checker.run(&files, &begins, &ends);
        save(sums.into_inner());
        let found = found.into_inner();
        // What was found before somebody has stopped it is still true.
        result.or_else(|e| if found.different > 0 { Ok(()) } else { Err(e) })?;
        if found.files + found.unread < files.len() as u64 && !ctl.is_cancelled() {
            // Without the folder, everything in it looks as if it had been changed.
            for st in &roots {
                if !st.root_exists()? {
                    return Err(Error::DeviceNotFound(text!("error.folder_missing", path = st.display())));
                }
            }
        }
        if found.different > 0 {
            self.post(LogLevel::Error, text!("warning.contents", n = found.different), Some("questionable"), vec![], None);
        }
        if let Some(e) = &found.first_problem {
            self.post(LogLevel::Warning, text!("warning.unchecked", n = found.unread, error = e), None, vec![], None);
        }
        if found.is_good() {
            self.post(LogLevel::Brief, found.summary(), None, vec![], None);
        }
        Ok(found)
    }

    fn raise_warnings(&self, eng: &Engine, job: &Job, goal: Goal) -> Result<()> {
        let found = {
            let guard = self.prepared.read();
            let Some(p) = guard.as_ref() else { return Ok(()) };
            find_warnings(p)
        };
        for (class, text, collection) in found {
            match job.handling.warning(class, self.is_automatic()) {
                // Checking files is of use in any case. The question comes before synchronizing.
                OnWarning::Stop if goal != Goal::Check => return Err(Error::other(text!("error.warning", text = text))),
                OnWarning::Alert if eng.headless => {
                    return Err(Error::other(text!("error.needs_decision", text = text)));
                }
                OnWarning::Alert | OnWarning::Stop => {
                    eng.log.job(LogLevel::Warning, &job.name, text.clone());
                    let mut choices = vec![Choice::Proceed, Choice::Exclude, Choice::Stop];
                    if class == WarningClass::SubstantialDifference {
                        choices.remove(1);
                    }
                    self.post(LogLevel::Warning, text, Some(collection), choices, Some(class));
                }
                OnWarning::Ignore => self.log_ignored(eng, job, class, text),
                OnWarning::Exclude => {
                    self.exclude(class);
                    let text = text!("warning.excluded", text = text);
                    self.post(LogLevel::Warning, text, Some("excluded"), vec![], None);
                }
            }
        }
        Ok(())
    }

    /// Nobody will be asked, so the log says which items the warning was about.
    fn log_ignored(&self, eng: &Engine, job: &Job, class: WarningClass, text: Text) {
        let ignored = |text: Text, what: String| {
            eng.log.add(LogLevel::Warning, text!("warning.ignored", text = text, what = what));
        };
        if matches!(class, WarningClass::SubstantialDifference | WarningClass::MassDeletion) {
            ignored(text, job.name.clone());
        }
        let guard = self.prepared.read();
        for i in guard.iter().flat_map(|p| &p.plan.items).filter(|i| concerns(i, class)) {
            let path = std::path::MAIN_SEPARATOR_STR;
            ignored(about_item(i, class), format!("{path}{}", i.rel.replace('/', path)));
        }
    }

    /// Take the items behind a warning out of the plan.
    fn exclude(&self, class: WarningClass) {
        if let Some(p) = self.prepared.write().as_mut() {
            for i in p.plan.items.iter_mut().filter(|i| concerns(i, class)) {
                i.action = Action::Nothing;
                i.overridden = false;
                i.status = ItemStatus::Excluded;
                i.note = Some(text!("note.warning"));
            }
        }
        self.touch();
    }

    /// Apply a user's choice to items and, for folders, to everything inside them. Returns how
    /// many items were left as they are because the choice is not possible for them.
    pub fn choose(&self, items: &[usize], action: Action) -> Result<usize> {
        // Held until the plan is changed, so that synchronization cannot start in between.
        let state = self.state.lock();
        if !matches!(*state, State::Analyzed | State::Waiting) {
            return Err(Error::other(text!("error.not_now")));
        }
        let mut guard = self.prepared.write();
        let Some(p) = guard.as_mut() else { return Ok(0) };
        let list = &mut p.plan.items;
        let mut chosen: HashSet<usize> = items.iter().copied().filter(|i| *i < list.len()).collect();
        for i in chosen.clone().into_iter().filter(|i| list[*i].kind == Kind::Folder) {
            let prefix = format!("{}/", list[i].key);
            let start = list.partition_point(|x| x.key.as_str() < prefix.as_str());
            chosen.extend((start..list.len()).take_while(|j| list[*j].key.starts_with(&prefix)));
        }
        let refused = chosen.iter().filter(|i| !list[**i].choose(action)).count();
        drop(guard);
        drop(state);
        *self.reviewed.lock() = Some(Instant::now());
        *self.decided.lock() = Some(Instant::now());
        self.touch();
        Ok(refused)
    }

    // ------------------------------------------------------------ synchronization

    fn synchronize(&self, eng: &Engine) -> Result<()> {
        // Taken out so that workers can report results without waiting for the plan lock.
        let guard = self.prepared.read();
        let p = guard.as_ref().ok_or_else(|| Error::other(text!("error.analyze_first")))?;
        let ctl = self.control();
        let job = p.job.clone();
        let (roots, missing) = (p.roots.clone(), p.missing_roots.clone());
        let items = p.plan.items.clone();
        let (identities, leftovers) = (p.identities.clone(), p.leftovers.clone());
        let forgotten = p.plan.forgotten.clone();
        let (rules, started) = (p.rules, p.now);
        drop(guard);

        for i in missing {
            self.persist(eng, &job, || roots[i].create_root())?;
        }
        let _locks = if job.handling.use_locks {
            *self.activity.lock() = text!("activity.waiting_for_lock");
            let _others_may_go_on = self.rest();
            Some(self.persist(eng, &job, || {
                locks::FolderLocks::acquire(&roots, job.handling.lock_check_sec, job.handling.lock_max_sec, &ctl)
            })?)
        } else {
            None
        };
        eng.db.bind_roots(&job.id, &identities)?;
        let mut transfers = eng.profile().settings.transfers;
        if job.rules.files > 0 {
            transfers.files = job.rules.files;
        }
        // As long as somebody works with a file, it changes all the time. A run that reacts to
        // changes waits until it is closed instead of copying it again and again.
        transfers.shadow &= !self.careful.load(Relaxed);
        let mut partials = eng.db.partials(&job.id)?;
        partials.retain(|p| {
            let useful = transfers.resume && can_continue(p, &job, &items, &rules);
            if !useful {
                let root = job.roots.iter().position(|r| r.id == p.root);
                let gone = root.is_none_or(|r| !matches!(roots[r].discard(&p.temp, &p.token), Err(e) if retry::is_passing(&e)));
                if gone {
                    let _ = eng.db.remove_partial(&job.id, &p.root, &p.key);
                }
            }
            useful
        });
        for (i, rel) in leftovers {
            if partials.iter().any(|p| p.root == job.roots[i].id && p.temp == rel) {
                continue;
            }
            if roots[i].delete_file(&rel).is_ok() {
                eng.log.job(LogLevel::Verbose, &job.name, text!("log.leftover_removed", path = rel));
            }
        }
        let counters = self.counters.read().clone();
        let host = Running { session: self, eng, job: &job, roots: &roots };
        let exec = Executor {
            job: &job,
            rules,
            transfers,
            roots: &roots,
            db: &eng.db,
            ctl: &ctl,
            host: &host,
            counters: &counters,
            partials,
            started,
            version: eng.db.next_version(&job.id)?,
            locks: eng.dir.locks(),
        };
        let result = exec.run(&items);
        if result.is_ok() {
            eng.db.forget(&job.id, forgotten.iter().map(String::as_str))?;
            for (policy, why) in
                [(&job.versioning.deleted, Reason::Deleted), (&job.versioning.modified, Reason::Modified)]
            {
                for st in &roots {
                    if let Err(e) = exec.archive(policy, why).clean(&**st, Local::now()) {
                        eng.log.job(LogLevel::Warning, &job.name, text!("log.cleaning_failed", error = e));
                    }
                    if policy.keep == KeepIn::Custom {
                        break;
                    }
                }
            }
        }
        result
    }

    /// Decide what happens after an error, asking the user or waiting where configured. An item
    /// comes with its line for the log, which has room for whole paths.
    fn on_failure(&self, eng: &Engine, job: &Job, item: Option<(&Item, Text)>, e: &Error, attempt: u32) -> OnFailure {
        let what = item.as_ref().map_or_else(|| e.text(), |(i, _)| text!("log.item", path = i.rel.as_str(), text = e));
        let (item, line) = match item {
            Some((i, line)) => (Some(i), line),
            None => (None, text!("log.job", job = job.name.as_str(), text = e)),
        };
        let ctl = self.control();
        let one_at_a_time = self.asking.lock();
        if ctl.is_cancelled() {
            return OnFailure::Stop;
        }
        if let Some(i) = item.filter(|_| self.careful.load(Relaxed) && is_in_flux(e)) {
            // Waiting here would hold up all other files.
            self.later.lock().push(whose(i));
            return OnFailure::Later;
        }
        if item.is_none() && self.careful.load(Relaxed) && matches!(e, Error::DeviceNotFound(_) | Error::NotFound(_)) {
            // Whoever has started the job also notices when the folder is back.
            return OnFailure::Skip;
        }
        let decision = self.decide(eng, job, item, line, what, e, attempt, one_at_a_time);
        if matches!(decision, OnFailure::Skip | OnFailure::Stop) {
            let mut trouble = self.trouble.lock();
            *trouble = Some(trouble.unwrap_or(false) || may_pass(e));
        }
        decision
    }

    #[allow(clippy::too_many_arguments)]
    fn decide(
        &self,
        eng: &Engine,
        job: &Job,
        item: Option<&Item>,
        line: Text,
        what: Text,
        e: &Error,
        attempt: u32,
        one_at_a_time: parking_lot::MutexGuard<()>,
    ) -> OnFailure {
        let ctl = self.control();
        let note = |what: Text| {
            eng.log.add(LogLevel::Error, line.clone());
            self.post(LogLevel::Error, what, None, vec![], None);
        };
        if item.is_some() {
            if let Some(d) = self.remembered.lock().get(&e.class()).copied() {
                if d != OnFailure::Retry || attempt <= 1 {
                    note(what);
                    return d;
                }
            }
        }
        self.report_first_error(eng, job, &what);
        let mut policy = job.handling.error(e.class(), self.is_automatic());
        if policy == OnError::Alert && eng.headless {
            policy = OnError::Stop;
        }
        let max = job.handling.retry_count;
        if policy == OnError::AutoRetry {
            if !e.is_permanent() && (max == 0 || attempt <= max) {
                let wait = retry::file_delay(job.handling.retry_delay_sec, attempt);
                let retry = text!("log.retry", text = line.clone(), attempt = attempt, seconds = wait);
                eng.log.add(LogLevel::Warning, retry);
                *self.activity.lock() = text!("activity.retry", seconds = wait, text = what);
                drop(one_at_a_time);
                let _others_may_go_on = self.rest();
                let until = Instant::now() + Duration::from_secs(wait);
                while Instant::now() < until {
                    if ctl.check().is_err() {
                        return OnFailure::Stop;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                return OnFailure::Retry;
            }
            // Retrying did not help. Do not wait as long again for every further file.
            if item.is_some() && !e.is_permanent() {
                self.remembered.lock().insert(e.class(), OnFailure::Skip);
            }
            policy = if self.is_automatic() || eng.headless { OnError::Skip } else { OnError::Alert };
        }
        // A problem with a whole folder ends the run, which then reports it.
        let report = |what| {
            if item.is_some() {
                note(what);
            }
        };
        match policy {
            OnError::Stop => {
                report(what);
                OnFailure::Stop
            }
            OnError::Alert => {
                eng.log.add(LogLevel::Error, line.clone());
                let choices = match item {
                    Some(_) if e.is_permanent() => vec![Choice::Skip, Choice::Stop],
                    Some(_) => vec![Choice::Retry, Choice::Skip, Choice::Stop],
                    None => vec![Choice::Retry, Choice::Stop],
                };
                let id = self.post(LogLevel::Error, what, None, choices, None);
                eng.attention(job);
                let decision = match self.wait_answer(id) {
                    Ok(Choice::Retry) => OnFailure::Retry,
                    Ok(Choice::Skip) => OnFailure::Skip,
                    _ => OnFailure::Stop,
                };
                if self.for_all_requests.lock().remove(&id) {
                    self.remembered.lock().insert(e.class(), decision);
                }
                decision
            }
            _ => {
                report(what);
                OnFailure::Skip
            }
        }
    }

    // ------------------------------------------------------------ custom actions

    fn report_first_error(&self, eng: &Engine, job: &Job, text: &Text) {
        if std::mem::replace(&mut *self.first_error_reported.lock(), true) {
            return;
        }
        let vars = self.variables(eng, job, Local::now(), Some(text));
        self.custom_action(eng, job, |a| &a.on_error, &vars);
    }

    fn variables(&self, eng: &Engine, job: &Job, started: DateTime<Local>, error: Option<&Text>) -> HashMap<&'static str, String> {
        let f = "%Y-%m-%d %H:%M:%S";
        HashMap::from([
            ("ps", eng.profile().name),
            ("js", job.name.clone()),
            ("jn", job.id.clone()),
            ("cts", Local::now().format(f).to_string()),
            ("bts", started.format(f).to_string()),
            ("ver", env!("CARGO_PKG_VERSION").to_string()),
            ("errs", error.map_or_else(|| text!("run.no_error").to_string(), Text::to_string)),
        ])
    }

    fn custom_action(
        &self,
        eng: &Engine,
        job: &Job,
        which: impl Fn(&crate::model::CustomActions) -> &String,
        vars: &HashMap<&'static str, String>,
    ) {
        let general = eng.profile().settings.actions;
        let list = [job.use_general_actions.then_some(&general), Some(&job.actions)];
        for command in list.into_iter().flatten().map(which).filter(|c| !c.trim().is_empty()) {
            eng.log.job(LogLevel::Brief, &job.name, text!("log.action_started", command = command.as_str()));
            match actions::run(command, vars) {
                Ok(Some(0)) | Ok(None) => {}
                Ok(Some(code)) => eng.log.job(
                    LogLevel::Warning,
                    &job.name,
                    text!("log.action_code", code = code.to_string(), command = command.as_str()),
                ),
                Err(e) => {
                    eng.log.job(LogLevel::Error, &job.name, text!("log.action_failed", error = e.to_string()));
                }
            }
        }
    }
}

/// The folders, disks and file servers that a job uses, as far as they can be found out at once.
/// This says nothing about whether the folders can be reached; the analysis finds that out.
fn needs(job: &Job, goal: Goal) -> Needs {
    let mut out = Needs::default();
    let now = Local::now();
    let expand = |path: &str| vars::expand_path(path, now).unwrap_or_else(|_| path.into());
    let is_server = |path: &str| path.starts_with(r"\\") && !path.starts_with(r"\\?\") && !path.starts_with(r"\\.\");
    for (i, r) in job.roots.iter().enumerate().filter(|(_, r)| r.location.is_configured()) {
        let (folder, disk) = match &r.location {
            // Looking at a server that is switched off can take very long, and its name is known.
            Location::Folder { path, .. } if is_server(path) => {
                (normal(&expand(path)), path.split('\\').nth(2).map(str::to_lowercase))
            }
            Location::Folder { .. } | Location::Removable { .. } => {
                // A drive that is not there keeps nobody from anything.
                let Ok((st, _)) = storage::open(&r.location, now) else { continue };
                let behind = st.display();
                let folder = if is_server(&behind) { normal(&behind) } else { real_path(&st) };
                (folder, st.place().shared().map(String::from))
            }
            // Below the folder of the login, unless the path begins at the top.
            Location::Sftp { host, port, path, .. } if path.starts_with('/') => (normal(&format!("sftp://{host}:{port}{}", expand(path))), None),
            Location::S3 { endpoint, .. } => (normal(&format!("{endpoint}|{}", expand(&r.location.display()))), None),
            other => (normal(&expand(&other.display())), None),
        };
        let changes = goal == Goal::Synchronize && job.source != Some(i);
        out.folders.push((folder, if changes { Use::Changes } else { Use::Reads }));
        out.logons.extend(storage::logon(&r.location));
        out.disks.extend(disk.filter(|n| !n.is_empty() && !out.disks.contains(n)));
    }
    for p in [&job.versioning.deleted, &job.versioning.modified] {
        if goal == Goal::Synchronize && p.keep == KeepIn::Custom && !p.folder.trim().is_empty() {
            // Looking at a server before the logon would connect to it with the wrong account.
            let there = if is_server(p.folder.trim()) { None } else { on_disk(Path::new(&p.folder)) };
            let folder = there.unwrap_or_else(|| normal(&p.folder));
            out.folders.push((folder, Use::Keeps));
        }
    }
    out
}

/// Do something with all of these, several at a time if one of the storages is far away.
fn at_once<T: Sync>(all: &[T], roots: &[SharedStorage], work: impl Fn(&T) + Sync) {
    if all.is_empty() {
        return;
    }
    let next = AtomicUsize::new(0);
    let most = roots.iter().map(|r| r.place().connections).max().unwrap_or(1).clamp(1, 8);
    std::thread::scope(|s| {
        for _ in 0..most.min(all.len()) {
            s.spawn(|| {
                while let Some(one) = all.get(next.fetch_add(1, Relaxed)) {
                    work(one);
                }
            });
        }
    });
}

struct Running<'a> {
    session: &'a Session,
    eng: &'a Engine,
    job: &'a Job,
    roots: &'a [SharedStorage],
}

impl Running<'_> {
    fn full_path(&self, (root, rel): (usize, &str)) -> String {
        full_path(&*self.roots[root], rel)
    }
}

impl Host for Running<'_> {
    fn failed(&self, item: &Item, target: usize, error: &Error, attempt: u32) -> OnFailure {
        let path = |i: usize| self.full_path((i, item.sides[i].rel.as_deref().unwrap_or(&item.rel)));
        let line = match item.action {
            Action::CopyFrom(s) if item.kind == Kind::File => {
                text!("log.copy_failed", from = path(s), to = path(target), error = error)
            }
            Action::DeleteAll => text!("log.delete_failed", path = path(target), error = error),
            _ => text!("log.folder_failed", path = path(target), error = error),
        };
        self.session.on_failure(self.eng, self.job, Some((item, line)), error, attempt)
    }
    fn copied(&self, from: (usize, &str), to: (usize, &str)) {
        let line = text!("log.copied", from = self.full_path(from), to = self.full_path(to));
        self.eng.log.add(LogLevel::Brief, line);
    }
    fn deleted(&self, root: usize, rel: &str) {
        self.eng.log.add(LogLevel::Brief, text!("log.deleted", path = self.full_path((root, rel))));
    }
    fn started(&self, _index: usize, item: &Item) {
        let path = item.rel.as_str();
        let text = if item.action == Action::DeleteAll {
            text!("activity.deleting", path = path)
        } else {
            text!("activity.copying", path = path)
        };
        *self.session.activity.lock() = text.clone();
        self.eng.log.job(LogLevel::Verbose, &self.job.name, text);
    }
    fn finished(&self, index: usize, progress: Progress, note: Option<Text>, written: &[Written]) {
        if let Some(p) = self.session.prepared.write().as_mut() {
            let i = &mut p.plan.items[index];
            i.progress = progress;
            if note.is_some() {
                i.note = note;
            }
            for w in written {
                let side = &mut i.sides[w.root];
                (side.rel, side.entry, side.state) = (Some(w.rel.clone()), Some(w.entry.clone()), SideState::Synced);
            }
        }
        self.session.touch();
    }
    fn log(&self, text: Text) {
        self.eng.log.job(LogLevel::Brief, &self.job.name, text);
    }
    fn detail(&self, text: Text) {
        self.eng.log.job(LogLevel::Verbose, &self.job.name, text);
    }
    fn borrow_shadow(&self, volume: &str) -> Result<Option<std::result::Result<Borrowed, Text>>> {
        Borrowed::ask(self.eng, volume, &self.session.control())
    }
}

/// Where an item is, for people: `\\server\share\folder\file.txt` or `sftp://server/folder/file.txt`.
fn full_path(st: &dyn Storage, rel: &str) -> String {
    let separator = if st.local_path("").is_some() { std::path::MAIN_SEPARATOR_STR } else { "/" };
    let root = st.display();
    format!("{}{separator}{}", root.trim_end_matches(['/', '\\']), rel.replace('/', separator))
}

/// What a warning says about one of the items behind it.
fn about_item(i: &Item, class: WarningClass) -> Text {
    match class {
        WarningClass::Questionable => match i.question {
            Some(Question::ModifiedAndDeleted) => text!("warning.item.changed_and_deleted"),
            Some(Question::KindMismatch) => text!("warning.item.file_and_folder"),
            _ if was_never_synchronized(i) => text!("warning.item.never_synchronized"),
            _ => text!("warning.item.changed_twice"),
        },
        WarningClass::Other => text!("warning.item.destination_newer"),
        _ if i.kind == Kind::Folder => text!("warning.item.folder_deleted"),
        _ => text!("warning.item.deleted"),
    }
}

fn was_never_synchronized(i: &Item) -> bool {
    i.sides.iter().all(|s| matches!(s.state, SideState::New | SideState::Absent))
}

fn concerns(i: &Item, class: WarningClass) -> bool {
    i.status != ItemStatus::Excluded
        && match class {
            // A check of the contents reports these itself.
            WarningClass::Questionable => i.question.is_some_and(|q| q != Question::Contents),
            WarningClass::Deletion | WarningClass::MassDeletion => i.action == Action::DeleteAll,
            WarningClass::Other => i.dest_newer,
            WarningClass::SubstantialDifference => false,
        }
}

fn find_warnings(p: &Prepared) -> Vec<(WarningClass, Text, &'static str)> {
    let mut out = Vec::new();
    let count = |c| p.plan.items.iter().filter(|i| concerns(i, c)).count();
    let mass = p.plan.mass_deletion();
    if mass {
        let why = match p.plan.emptied_roots.first() {
            Some(i) => text!("warning.emptied", path = p.roots[*i].display()),
            None => text!("warning.more_than_half"),
        };
        let text = text!("warning.mass_deletion", n = p.plan.deletions(), why = why);
        out.push((WarningClass::MassDeletion, text, "deleted"));
    }
    let (mut twice, mut unknown, mut deleted, mut kind) = (0, 0, 0, 0);
    for i in p.plan.items.iter() {
        match i.question {
            Some(Question::ModifiedTwice) if was_never_synchronized(i) => unknown += 1,
            Some(Question::ModifiedTwice) => twice += 1,
            Some(Question::ModifiedAndDeleted) => deleted += 1,
            Some(Question::KindMismatch) => kind += 1,
            Some(Question::Contents) | None => {}
        }
    }
    let what = [
        (twice, text!("warning.changed_twice", n = twice)),
        (unknown, text!("warning.never_synchronized", n = unknown)),
        (deleted, text!("warning.changed_and_deleted", n = deleted)),
        (kind, text!("warning.file_and_folder", n = kind)),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(_, t)| t)
    .reduce(|a, b| text!("warning.list", a = a, b = b));
    if let Some(what) = what {
        let undecided = p.plan.undecided();
        let proposal = if undecided == 0 {
            text!("warning.newest")
        } else if undecided == twice + unknown + deleted + kind {
            text!("warning.unclear")
        } else {
            text!("warning.partly_clear")
        };
        let text = text!("warning.questionable", what = what, proposal = proposal);
        out.push((WarningClass::Questionable, text, "questionable"));
    }
    let deletions = count(WarningClass::Deletion);
    if deletions > 0 && !mass {
        out.push((WarningClass::Deletion, text!("warning.deletion", n = deletions), "deleted"));
    }
    let newer = count(WarningClass::Other);
    if newer > 0 {
        out.push((WarningClass::Other, text!("warning.destination_newer", n = newer), "changed"));
    }
    if p.plan.substantial_difference() {
        out.push((WarningClass::SubstantialDifference, text!("warning.substantial_difference"), "all"));
    }
    for (t, st) in p.roots.iter().enumerate() {
        let need: u64 = p
            .plan
            .items
            .iter()
            .filter(|i| i.targets(&p.rules).contains(&t))
            .filter_map(|i| match i.action {
                Action::CopyFrom(s) => i.sides[s].entry.as_ref().map(|e| e.size),
                _ => None,
            })
            .sum();
        if st.free_space().is_some_and(|free| free < need) {
            let text = text!("warning.free_space", path = st.display(), megabytes = need >> 20);
            out.push((WarningClass::SubstantialDifference, text, "all"));
        }
    }
    out
}

/// An unfinished transfer still fits what is to be done now.
fn can_continue(p: &Partial, job: &Job, items: &[Item], rules: &Rules) -> bool {
    let Ok(i) = items.binary_search_by(|i| i.key.as_str().cmp(&p.key)) else { return false };
    let Action::CopyFrom(s) = items[i].action else { return false };
    let source = items[i].sides[s].entry.as_ref().map(|e| version_of(&job.roots[s].id, e));
    source.as_ref() == Some(&p.source) && items[i].targets(rules).iter().any(|t| job.roots[*t].id == p.root)
}

/// An unfinished copy that nobody works on any more. The job's own ones are from an earlier
/// run, because a job never runs twice at the same time. Others get a day to finish.
fn is_abandoned(job: &str, st: &dyn Storage, rel: &str, e: &Entry) -> bool {
    if storage::file_name(rel).starts_with(&storage::temp_prefix(job)) {
        return true;
    }
    let day = Duration::from_secs(86_400);
    // Not the modification time: a copy takes that over from its original.
    match st.local_path(rel).and_then(|p| std::fs::metadata(p).ok()?.created().ok()) {
        Some(made) => made.elapsed().is_ok_and(|age| age > day),
        None => e.mtime < (Local::now().timestamp() - day.as_secs() as i64) * 1_000_000_000,
    }
}

/// The path without links and short names, also if only a folder above it exists so far.
fn resolved(path: &Path) -> Option<std::path::PathBuf> {
    let (above, real) = path.ancestors().find_map(|a| Some((a, std::fs::canonicalize(a).ok()?)))?;
    Some(real.join(path.strip_prefix(above).ok()?))
}

/// A way of writing a folder so that everything inside it begins with it.
fn normal(path: &str) -> String {
    let path = path.replace('\\', "/").to_lowercase();
    format!("{}/", path.trim_end_matches('/'))
}

/// The same for the place that a path really leads to.
fn on_disk(path: &Path) -> Option<String> {
    let real = resolved(path)?;
    let real = real.to_string_lossy();
    Some(match real.strip_prefix(r"\\?\UNC\") {
        Some(share) => normal(&format!(r"\\{share}")),
        None => normal(real.trim_start_matches(r"\\?\")),
    })
}

fn real_path(st: &SharedStorage) -> String {
    st.local_path("").and_then(|p| on_disk(&p)).unwrap_or_else(|| normal(&st.display()))
}

/// Roots inside one another would copy files into themselves. A single file cannot do that.
fn check_overlap(roots: &[SharedStorage], job: &Job) -> Result<()> {
    let paths: Vec<String> = roots.iter().map(real_path).collect();
    for (i, a) in paths.iter().enumerate() {
        for (j, b) in paths.iter().enumerate() {
            let harmless = a != b && once::is_single_file(job);
            if i != j && a.starts_with(b.as_str()) && !harmless {
                let (a, b) = (roots[i].display(), roots[j].display());
                return Err(Error::other(text!("error.overlap", a = a, b = b)));
            }
        }
    }
    for p in [&job.versioning.deleted, &job.versioning.modified] {
        if p.keep == KeepIn::Custom {
            let folders = [Some(normal(&p.folder)), on_disk(Path::new(&p.folder))];
            let displayed = roots.iter().map(|r| normal(&r.display()));
            if p.folder.trim().is_empty() {
                return Err(Error::other(text!("error.version_folder")));
            }
            if paths.iter().cloned().chain(displayed).any(|r| folders.iter().flatten().any(|f| f.starts_with(&r))) {
                return Err(Error::other(text!("error.version_folder_inside")));
            }
        }
    }
    Ok(())
}
