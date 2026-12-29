//! Working in the background: as a Windows service, or with `onesync-cli --daemon`.
//!
//! One program at a time starts jobs automatically. As long as one works in the background, a
//! window with the same settings leaves that to it and shows what it does.
//!
//! The programs share nothing but the folder of the settings. Locks in it say who is there and
//! what a window wants for as long as it is open, because the system releases them even if a
//! program is killed. The database passes on everything else.

use crate::config::DataDir;
use crate::db::Request;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::locks::ProcessLock;
use crate::model::{new_id, LogLevel};
use crate::schedule::Scheduler;
use crate::session::State;
use crate::shadow::{self, Shadow};
use crate::storage::Control;
use crate::text;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

/// Held by the program that works in the background.
const DUTY: &str = "background";
/// Held by a window as long as it wants all jobs to be paused.
pub(crate) const PAUSED: &str = "paused";
/// Held by a window as long as it is open.
const WINDOW: &str = "window";
/// How often the program in the background should call [`Worker::tick`].
pub const TICK: Duration = Duration::from_millis(500);

// What a window may ask for.
const STOP: &str = "stop";
const PAUSE: &str = "pause";
const RESUME: &str = "resume";
const SHADOW: &str = "shadow";

/// Whether a program works in the background with these settings.
pub fn is_taken(dir: &DataDir) -> bool {
    ProcessLock::is_held(&dir.locks(), DUTY)
}

/// Held by a window as long as the user is looking at the plan of a job, or has changed it.
fn review(job: &str, decided: bool) -> String {
    format!("{}-{job}", if decided { "decided" } else { "reviewed" })
}

/// Whether the user is doing that in a window, asked by the program in the background.
pub(crate) fn is_reviewed(eng: &Engine, job: &str, decided: bool) -> bool {
    eng.is_background() && ProcessLock::is_held(&eng.dir.locks(), &review(job, decided))
}

// ---------------------------------------------------------------- the program in the background

pub struct Worker {
    // Dropped in this order: the next one may begin only when everything has ended.
    scheduler: Option<Scheduler>,
    loans: HashMap<i64, Loan>,
    eng: Arc<Engine>,
    /// Time and size of the settings that are in use.
    settings: Option<(SystemTime, u64)>,
    all_paused: bool,
    /// Jobs that a window has paused. They go on when it is closed.
    paused: HashSet<String>,
    /// What the database says about the jobs.
    told: HashMap<String, String>,
    _duty: ProcessLock,
}

impl Worker {
    /// Fails if another program works in the background already. `light` leaves out the jobs that
    /// are set to run when the program starts.
    pub fn start(eng: Arc<Engine>, light: bool) -> Result<Self> {
        let duty = ProcessLock::acquire(&eng.dir.locks(), DUTY).map_err(|e| match is_taken(&eng.dir) {
            true => Error::other(text!("error.background_taken")),
            false => e,
        })?;
        eng.db.clear_background()?;
        eng.work_in_background();
        let settings = version(&eng.dir.settings());
        Ok(Self {
            scheduler: Some(Scheduler::start(eng.clone(), light)),
            loans: HashMap::new(),
            eng,
            settings,
            all_paused: false,
            paused: HashSet::new(),
            told: HashMap::new(),
            _duty: duty,
        })
    }

    pub fn tick(&mut self) {
        self.follow_settings();
        self.follow_requests();
        self.tell();
    }

    /// What a window has saved applies here as well.
    fn follow_settings(&mut self) {
        let now = version(&self.eng.dir.settings());
        if now.is_none() || now == self.settings {
            return;
        }
        self.settings = now;
        if let Err(e) = self.eng.reload() {
            self.eng.log.add(LogLevel::Error, e);
        }
    }

    fn follow_requests(&mut self) {
        let (eng, locks) = (&self.eng, self.eng.dir.locks());
        let all = ProcessLock::is_held(&locks, PAUSED);
        if all != std::mem::replace(&mut self.all_paused, all) {
            eng.pause_all(all);
        }
        for r in eng.db.requests().unwrap_or_default() {
            let id = r.id;
            match r.what.as_str() {
                SHADOW if self.loans.contains_key(&id) => continue,
                // Otherwise, whoever wanted it is gone.
                SHADOW if ProcessLock::is_held(&locks, &r.lock) => {
                    self.loans.insert(id, Loan::make(eng, r));
                    continue;
                }
                STOP => eng.stop(&r.about),
                PAUSE => {
                    eng.pause(&r.about, true);
                    self.paused.insert(r.about);
                }
                RESUME => {
                    eng.pause(&r.about, false);
                    self.paused.remove(&r.about);
                }
                _ => {}
            }
            let _ = eng.db.remove_request(id);
        }
        if !self.paused.is_empty() && !ProcessLock::is_held(&locks, WINDOW) {
            self.paused.drain().filter(|_| !all).for_each(|job| eng.pause(&job, false));
        }
        self.loans.retain(|id, loan| {
            let needed = !loan.maker.is_finished() || ProcessLock::is_held(&locks, &loan.lock);
            if !needed {
                let _ = eng.db.remove_request(*id);
            }
            needed
        });
    }

    /// Write down what the jobs are doing. Writes nothing as long as nothing happens.
    fn tell(&mut self) {
        let mut now = HashMap::new();
        for j in self.eng.profile().jobs {
            let status = self.eng.status(&j.id);
            if status.state != State::Idle {
                now.insert(j.id, serde_json::to_string(&status).unwrap_or_default());
            }
        }
        if now != self.told && self.eng.db.set_live(&now).is_ok() {
            self.told = now;
        }
    }
}

impl Drop for Worker {
    /// Stops what is running. The next start goes on with it.
    fn drop(&mut self) {
        self.scheduler = None;
        self.eng.stop_all();
        while self.eng.any_active() {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.loans.clear();
        let _ = self.eng.db.clear_background();
        self.eng.log.flush();
    }
}

fn version(settings: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(settings).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// A shadow copy for a window that may not make one itself. It is given back with this.
struct Loan {
    /// Held by the window as long as it needs the shadow copy.
    lock: String,
    /// Windows needs some seconds, so it is made on a thread of its own.
    maker: JoinHandle<()>,
    _made: Arc<Mutex<Option<Shadow>>>,
}

impl Loan {
    fn make(eng: &Arc<Engine>, r: Request) -> Self {
        let made = Arc::new(Mutex::new(None));
        let (eng, place, volume) = (eng.clone(), made.clone(), r.about);
        let maker = std::thread::spawn(move || {
            let shadow = match shadow::is_volume(&volume) {
                true => Shadow::make(&volume, &eng.dir.locks(), &Control::default()),
                false => Err(Error::other(text!("error.internal"))),
            };
            let answer = match shadow {
                Ok(Ok(s)) => {
                    let device = format!("+{}", s.device());
                    *place.lock() = Some(s);
                    device
                }
                Ok(Err(refused)) => format!("-{}", refused.why),
                Err(e) => format!("-{e}"),
            };
            let _ = eng.db.answer(r.id, &answer);
        });
        Self { lock: r.lock, maker, _made: made }
    }
}

// ---------------------------------------------------------------- the window

/// What the program in the background does, by job.
fn live(eng: &Engine) -> HashMap<String, Value> {
    if !is_taken(&eng.dir) {
        // What the database says then is from a program that was killed.
        return HashMap::new();
    }
    let all = eng.db.live().unwrap_or_default().into_iter();
    all.filter_map(|(job, status)| Some((job, serde_json::from_str(&status).ok()?))).collect()
}

fn is_active(status: &Value) -> bool {
    matches!(status["state"].as_str(), Some("queued" | "analyzing" | "waiting" | "synchronizing" | "checking"))
}

/// Whether the state of a job in the background says more than the one here.
fn is_newer(eng: &Engine, job: &str, there: &Value) -> bool {
    let here = eng.session(job).state();
    here == State::Idle || !here.is_active() && is_active(there)
}

/// What all jobs are doing, here or in the background. The latter are marked.
pub fn status_all(eng: &Engine) -> Vec<Value> {
    let mut there = live(eng);
    let status = |id: &str| {
        let here = serde_json::to_value(eng.status(id)).unwrap_or_default();
        match there.remove(id).filter(|s| is_newer(eng, id, s)) {
            Some(mut s) => {
                // The plan and the messages in the window are its own.
                for k in ["revision", "last_success", "open_messages"] {
                    s[k] = here[k].clone();
                }
                s["background"] = true.into();
                s
            }
            None => here,
        }
    };
    eng.profile().jobs.iter().map(|j| j.id.as_str()).map(status).collect()
}

/// Stop a job or clear its results, wherever it runs.
pub fn stop(eng: &Engine, job: &str) -> Result<()> {
    match live(eng).get(job) {
        Some(s) if is_newer(eng, job, s) => eng.db.add_request(STOP, job, "").map(|_| ()),
        _ => {
            eng.stop(job);
            Ok(())
        }
    }
}

pub fn stop_all(eng: &Engine) -> Result<()> {
    eng.stop_all();
    live(eng).iter().filter(|(_, s)| is_active(s)).try_for_each(|(job, _)| eng.db.add_request(STOP, job, "").map(|_| ()))
}

pub fn pause(eng: &Engine, job: &str, on: bool) -> Result<()> {
    match live(eng).get(job) {
        Some(s) if is_newer(eng, job, s) => eng.db.add_request(if on { PAUSE } else { RESUME }, job, "").map(|_| ()),
        _ => {
            eng.pause(job, on);
            Ok(())
        }
    }
}

/// Follows the program in the background, on the thread of the scheduler in the window.
pub(crate) struct Link {
    _open: Option<ProcessLock>,
    reviews: HashMap<String, ProcessLock>,
    /// What it did the last time. `None` if there was no such program.
    seen: Option<HashMap<String, Value>>,
}

impl Link {
    pub fn new(eng: &Engine) -> Self {
        Self { _open: ProcessLock::acquire(&eng.dir.locks(), WINDOW).ok(), reviews: HashMap::new(), seen: None }
    }

    /// Returns whether another program starts the jobs. Called once per second.
    pub fn follow(&mut self, eng: &Engine) -> bool {
        self.show_reviews(eng);
        if !is_taken(&eng.dir) {
            if let Some(seen) = self.seen.take() {
                eng.log.follow_background();
                eng.log.stop_following();
                seen.keys().for_each(|job| eng.changed(job));
                eng.background_changed();
            }
            return false;
        }
        let (told, now) = (eng.log.follow_background(), live(eng));
        let Some(before) = self.seen.replace(now.clone()) else {
            eng.background_changed();
            return true;
        };
        for (job, status) in now.iter().filter(|(job, status)| before.get(*job) != Some(*status)) {
            Self::news(eng, job, before.get(job), status);
        }
        before.keys().filter(|job| !now.contains_key(*job)).for_each(|job| eng.changed(job));
        if told {
            eng.background_changed();
        }
        true
    }

    fn news(eng: &Engine, job: &str, before: Option<&Value>, now: &Value) {
        let ended = matches!(now["state"].as_str(), Some("finished" | "failed"));
        let ended = ended && before.is_none_or(|b| b["revision"] != now["revision"] || b["state"] != now["state"]);
        let session = eng.session(job);
        if (ended || is_active(now)) && matches!(session.state(), State::Finished | State::Failed) {
            // The results of an earlier run, as if the job had run here.
            session.clear();
        }
        eng.changed(job);
        if let (true, Some(j)) = (ended, eng.job(job)) {
            if let Some(run) = eng.db.runs(Some(job), 1).unwrap_or_default().pop() {
                eng.finished(&j, run.automatic, run.success, run.summary);
            }
        }
    }

    /// Automatic runs do not take the place of a plan that somebody is working on.
    fn show_reviews(&mut self, eng: &Engine) {
        let locks = eng.dir.locks();
        let mut wanted = HashSet::new();
        for j in eng.profile().jobs {
            let s = eng.session(&j.id);
            wanted.extend(s.is_under_review().then(|| review(&j.id, false)));
            wanted.extend(s.is_being_decided().then(|| review(&j.id, true)));
        }
        self.reviews.retain(|name, _| wanted.remove(name));
        for name in wanted {
            if let Ok(lock) = ProcessLock::acquire(&locks, &name) {
                self.reviews.insert(name, lock);
            }
        }
    }
}

/// A shadow copy that the program in the background has made, as long as this exists.
pub struct Borrowed {
    device: String,
    lock: Option<ProcessLock>,
    file: PathBuf,
}

impl Borrowed {
    pub fn device(&self) -> &str {
        &self.device
    }

    /// Ask for one. The inner error says why there is none, `None` that there is nobody to ask.
    pub fn ask(eng: &Engine, volume: &str, ctl: &Control) -> Result<Option<std::result::Result<Self, Text>>> {
        if eng.is_background() || !is_taken(&eng.dir) {
            return Ok(None);
        }
        let (locks, name) = (eng.dir.locks(), format!("request-{}", new_id()));
        let lock = ProcessLock::acquire(&locks, &name)?;
        // From here on, it is given back in any case.
        let mut out = Self { device: String::new(), lock: Some(lock), file: locks.join(format!("{name}.lock")) };
        let id = eng.db.add_request(SHADOW, volume, &name)?;
        while is_taken(&eng.dir) {
            ctl.check()?;
            match eng.db.answer_to(id)? {
                Some(Some(a)) => {
                    return Ok(Some(match a.strip_prefix('+') {
                        Some(device) => {
                            out.device = device.into();
                            Ok(out)
                        }
                        None => Err(Text::Plain(a.trim_start_matches('-').into())),
                    }));
                }
                Some(None) => std::thread::sleep(Duration::from_millis(50)),
                // It has started anew.
                None => break,
            }
        }
        Ok(None)
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        self.lock = None;
        let _ = std::fs::remove_file(&self.file);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Without administrator rights, this can only test that the reason is passed on.
    #[test]
    fn the_program_in_the_background_lends_shadow_copies() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("file"), "before").unwrap();
        let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        let window = Engine::open(data.clone(), false, Box::new(|_| {})).unwrap();
        let (volume, rest) = shadow::locate(tmp.path()).unwrap();
        let ctl = Control::default();
        assert!(Borrowed::ask(&window, &volume, &ctl).unwrap().is_none(), "there is nobody to ask");

        let other = Engine::open(data.clone(), true, Box::new(|_| {})).unwrap();
        let mut worker = Worker::start(other.clone(), true).unwrap();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            while stopped.recv_timeout(Duration::from_millis(20)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                worker.tick();
            }
        });
        assert!(Borrowed::ask(&other, &volume, &ctl).unwrap().is_none(), "nobody asks themselves");
        assert!(matches!(Borrowed::ask(&window, r"C:\", &ctl), Ok(Some(Err(_)))), "not a volume");
        match Borrowed::ask(&window, &volume, &ctl).unwrap().unwrap() {
            Ok(b) => {
                std::fs::write(tmp.path().join("file"), "after").unwrap();
                let there = PathBuf::from(format!(r"{}\{rest}\file", b.device()));
                assert_eq!(std::fs::read_to_string(&there).unwrap(), "before");
                drop(b);
                let end = std::time::Instant::now() + Duration::from_secs(20);
                while there.exists() {
                    assert!(std::time::Instant::now() < end, "it is given back");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Err(why) => assert_eq!(why.to_string(), text!("error.shadow_rights").to_string()),
        }
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !window.db.requests().unwrap().is_empty() {
            assert!(std::time::Instant::now() < end, "nothing is left over");
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(stop);
        thread.join().unwrap();
        let left: Vec<_> = std::fs::read_dir(data.locks()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["background.lock"]);
    }
}