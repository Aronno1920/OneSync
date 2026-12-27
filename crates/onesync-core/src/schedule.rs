//! Automatic synchronization: decides once per second which jobs are due.

use crate::engine::Engine;
use crate::i18n::Text;
use crate::model::{AtTime, Job, Location, LogLevel, Root};
use crate::session::Goal;
use crate::storage::{local, SERVICE_DIR, TEMP_SUFFIX};
use crate::text;
use crate::vars;
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone};
use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often to look for drives, and for folders that are missing or could not be watched.
const RECHECK: Duration = Duration::from_secs(10);
/// The same for servers: one that is switched off can block every look for many seconds.
const RECHECK_SERVER: Duration = Duration::from_secs(60);

pub struct Scheduler {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Scheduler {
    /// `light` suppresses jobs that are set to run when the program starts.
    pub fn start(eng: Arc<Engine>, light: bool) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let mut clock = Clock::new();
            if !light {
                for j in eng.profile().jobs.iter().filter(|j| j.automation.on_start) {
                    launch(&eng, j, "schedule.program_started");
                }
            }
            loop {
                clock.tick(&eng);
                if stopped.recv_timeout(Duration::from_secs(1)) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
        });
        Self { stop: Some(stop), thread: Some(thread) }
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Run all jobs that are set to run when the program ends, and wait for them.
pub fn run_exit_jobs(eng: &Arc<Engine>) {
    let runs: Vec<_> = eng
        .profile()
        .jobs
        .iter()
        .filter(|j| j.automation.on_exit)
        .filter_map(|j| eng.start(&j.id, Goal::Synchronize, true).ok())
        .collect();
    for r in runs {
        let _ = r.join();
    }
}

/// `why` is the key of the reason.
fn launch(eng: &Arc<Engine>, job: &Job, why: &'static str) -> bool {
    // Refusals are temporary (busy, paused, under review); the caller tries again.
    let ok = eng.start(&job.id, Goal::Synchronize, true).is_ok();
    if ok {
        eng.log.job(LogLevel::Brief, &job.name, text!("schedule.automatic", why = Text::key(why)));
    }
    ok
}

/// A folder of a job and where it is now.
#[derive(Clone, PartialEq)]
struct Place {
    root: String,
    path: PathBuf,
    /// Changes there start the job. Not so for the destinations of a one-way job.
    watched: bool,
}

struct Watch {
    places: Vec<Place>,
    /// Those that did not exist when last checked.
    missing: Vec<Place>,
    /// Kept alive to receive events. `None` when nothing could be watched.
    watcher: Option<notify::RecommendedWatcher>,
    checked: Instant,
    changed: Arc<Mutex<Option<Instant>>>,
    /// The log already says what the job is waiting for.
    told: bool,
}

impl Watch {
    fn needs_check(&self) -> bool {
        let incomplete = self.watcher.is_none() || !self.missing.is_empty();
        let on_server = self.places.iter().any(|p| p.path.to_string_lossy().starts_with(r"\\"));
        let wait = if on_server { RECHECK_SERVER } else { RECHECK };
        // A folder that disappears ends its notifications without an error.
        (incomplete && self.checked.elapsed() > wait)
            || self.places.iter().any(|p| !self.missing.contains(p) && !p.path.exists())
    }
}

struct Clock {
    last_tick: DateTime<Local>,
    /// Last start per job, for the periodic timer.
    last_run: HashMap<String, i64>,
    watches: HashMap<String, Watch>,
    idle_done: HashSet<String>,
    drive_mask: u32,
    /// Path of each connected drive by serial number.
    drives: HashMap<String, String>,
    drives_checked: Instant,
    /// Jobs that are due but could not start yet, with the key of the reason.
    due: HashMap<String, &'static str>,
}

impl Clock {
    fn new() -> Self {
        Self {
            last_tick: Local::now(),
            last_run: HashMap::new(),
            watches: HashMap::new(),
            idle_done: HashSet::new(),
            drive_mask: drive_mask(),
            drives: by_serial(&local::drives()),
            drives_checked: Instant::now(),
            due: HashMap::new(),
        }
    }

    fn tick(&mut self, eng: &Arc<Engine>) {
        let now = Local::now();
        let jobs = eng.profile().jobs;
        let arrived = self.arrived_drives(&jobs);
        let idle = idle_time();
        self.watches.retain(|id, _| jobs.iter().any(|j| j.id == *id && j.automation.on_change_min.is_some()));
        self.due.retain(|id, _| jobs.iter().any(|j| j.id == *id && j.automation.any()));

        for job in jobs.iter().filter(|j| j.automation.any()) {
            let a = &job.automation;
            if let Some(min) = a.every_min {
                let last = *self.last_run.entry(job.id.clone()).or_insert_with(|| {
                    let last = eng.db.runs(Some(&job.id), 1).ok().and_then(|r| r.first().map(|r| r.started));
                    // Do not start everything at once right after launch.
                    last.unwrap_or(now.timestamp())
                });
                if now.timestamp() - last >= (min.max(1) * 60) as i64 {
                    self.due.entry(job.id.clone()).or_insert("schedule.period");
                }
            }
            if let Some(t) = &a.at_time {
                if next_time(t, self.last_tick).is_some_and(|n| n <= now) {
                    self.due.entry(job.id.clone()).or_insert("schedule.time");
                }
            }
            if let Some(min) = a.on_change_min {
                if self.changed(eng, job, Duration::from_secs(min * 60)) {
                    self.due.entry(job.id.clone()).or_insert("schedule.files_changed");
                }
            }
            if let Some(min) = a.on_idle_min {
                if idle < Duration::from_secs(min.max(1) * 60) {
                    self.idle_done.remove(&job.id);
                } else if self.idle_done.insert(job.id.clone()) {
                    self.due.entry(job.id.clone()).or_insert("schedule.idle");
                }
            }
            if a.on_device && arrived.iter().any(|d| uses_drive(job, d)) {
                self.due.entry(job.id.clone()).or_insert("schedule.drive");
            }
            if let Some(why) = self.due.get(&job.id) {
                if launch(eng, job, why) {
                    self.due.remove(&job.id);
                    self.last_run.insert(job.id.clone(), now.timestamp());
                }
            }
        }
        self.last_tick = now;
    }

    fn arrived_drives(&mut self, jobs: &[Job]) -> Vec<local::Drive> {
        let mask = drive_mask();
        // A card reader keeps its letter without a card, and so does a drive that is locked.
        let look = self.drives_checked.elapsed() > RECHECK && jobs.iter().any(needs_drives);
        if mask == self.drive_mask && !look {
            return vec![];
        }
        self.drive_mask = mask;
        self.drives_checked = Instant::now();
        let now = local::drives();
        let is_new = |d: &&local::Drive| !d.network && !self.drives.contains_key(&d.serial.to_lowercase());
        let new = now.iter().filter(is_new).cloned().collect();
        self.drives = by_serial(&now);
        new
    }

    /// Whether files changed and then nothing happened for `quiet`.
    fn changed(&mut self, eng: &Engine, job: &Job, quiet: Duration) -> bool {
        let places = places(job, &self.drives);
        let old = self.watches.remove(&job.id);
        let first = old.is_none();
        let mut w = match old {
            Some(w) if w.places == places && !w.needs_check() => w,
            old => check(eng, job, places, old),
        };
        if first && w.watcher.is_none() && w.missing.is_empty() {
            eng.log.job(LogLevel::Warning, &job.name, text!("schedule.cannot_watch"));
        }
        let mut due = w.changed.lock().is_some_and(|t| t.elapsed() >= quiet);
        if due {
            // A folder that does not exist yet will be created. One that was synchronized
            // before is on a drive or share that is away, so wait for it instead of failing.
            let away = w.missing.iter().find(|p| eng.db.knows_root(&job.id, &p.root).unwrap_or(true));
            if let Some(p) = away {
                due = false;
                if !std::mem::replace(&mut w.told, true) {
                    let place = job.roots.iter().find(|r| r.id == p.root).map(|r| r.location.display());
                    let text = text!("schedule.waiting", place = place.unwrap_or_default());
                    eng.log.job(LogLevel::Warning, &job.name, text);
                }
            }
        }
        if due {
            // Changes made by the synchronization itself cause one more comparison, which
            // finds nothing. Ignoring them could miss simultaneous edits by the user.
            *w.changed.lock() = None;
        }
        self.watches.insert(job.id.clone(), w);
        due
    }
}

fn by_serial(drives: &[local::Drive]) -> HashMap<String, String> {
    let known = drives.iter().filter(|d| !d.serial.is_empty());
    known.map(|d| (d.serial.to_lowercase(), d.path.clone())).collect()
}

/// Look which folders exist, and watch those that are to be watched.
fn check(eng: &Engine, job: &Job, places: Vec<Place>, old: Option<Watch>) -> Watch {
    let missing: Vec<Place> = places.iter().filter(|p| !p.path.exists()).cloned().collect();
    let (again, waiting, told) = match old {
        Some(mut w) if w.watcher.is_some() && w.places == places && w.missing == missing => {
            w.checked = Instant::now();
            return w;
        }
        Some(w) => (true, *w.changed.lock(), w.told && w.missing == missing),
        None => (false, None, false),
    };
    let changed = Arc::new(Mutex::new(None));
    let target = changed.clone();
    let watcher = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
        let relevant = match e {
            // An overflow means many changes.
            Err(_) => true,
            Ok(e) if matches!(e.kind, notify::EventKind::Access(_)) => false,
            Ok(e) => e.paths.is_empty() || e.paths.iter().any(|p| !is_own_file(p)),
        };
        if relevant {
            *target.lock() = Some(Instant::now());
        }
    })
    .ok()
    .and_then(|mut w| {
        let present: Vec<_> = places.iter().filter(|p| p.watched && !missing.contains(p)).collect();
        present.iter().try_for_each(|p| w.watch(&p.path, RecursiveMode::Recursive)).ok()?;
        (!present.is_empty()).then_some(w)
    });
    if watcher.is_some() {
        let present = places.iter().filter(|p| p.watched && !missing.contains(p));
        let list: Vec<_> = present.map(|p| p.path.to_string_lossy()).collect();
        eng.log.job(LogLevel::Brief, &job.name, text!("schedule.watching", places = list.join(", ")));
    }
    // Nobody saw what happened until a folder came back, so compare once.
    let pending = waiting.or((again && watcher.is_some()).then(Instant::now));
    if pending.is_some() {
        *changed.lock() = pending;
    }
    Watch { places, missing, watcher, checked: Instant::now(), changed, told }
}

fn is_own_file(p: &std::path::Path) -> bool {
    p.to_string_lossy().ends_with(TEMP_SUFFIX)
        || p.components().any(|c| c.as_os_str().eq_ignore_ascii_case(SERVICE_DIR))
}

/// Where the folders of a job are now. Paths that contain the time cannot be watched.
fn places(job: &Job, drives: &HashMap<String, String>) -> Vec<Place> {
    let find = |r: &Root| match &r.location {
        Location::Folder { path, .. } if !vars::is_time_dependent(path) => {
            vars::expand_path(path, Local::now()).ok().map(PathBuf::from)
        }
        Location::Removable { path, serial, .. } if !vars::is_time_dependent(path) => {
            let inside = vars::expand_path(path, Local::now()).ok()?;
            // Without its drive this is a path that cannot exist.
            let drive = drives.get(&serial.to_lowercase()).map_or(r"?:\", String::as_str);
            Some(PathBuf::from(format!("{drive}{}", inside.trim_start_matches(['\\', '/']))))
        }
        _ => None,
    };
    job.roots
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            Some(Place { root: r.id.clone(), path: find(r)?, watched: job.source.is_none_or(|s| s == i) })
        })
        .collect()
}

/// Whether it matters to the job which drives are connected.
fn needs_drives(job: &Job) -> bool {
    let removable = |r: &Root| matches!(r.location, Location::Removable { .. });
    job.automation.on_device || (job.automation.on_change_min.is_some() && job.roots.iter().any(removable))
}

fn uses_drive(job: &Job, d: &local::Drive) -> bool {
    job.roots.iter().any(|r| match &r.location {
        Location::Removable { serial, .. } => serial.eq_ignore_ascii_case(&d.serial),
        Location::Folder { path, .. } => path.to_lowercase().starts_with(&d.path.to_lowercase()),
        _ => false,
    })
}

/// First occurrence of a clock time strictly after `after`.
pub fn next_time(t: &AtTime, after: DateTime<Local>) -> Option<DateTime<Local>> {
    let time = NaiveTime::from_hms_opt(t.hour, t.minute, 0)?;
    (0..=62u64).find_map(|n| {
        let day = after.date_naive().checked_add_days(Days::new(n))?;
        let weekday_ok = t.weekdays.is_empty() || t.weekdays.contains(&day.weekday().num_days_from_monday());
        let month_ok = t.month_day.is_none_or(|d| {
            let last = day.checked_add_days(Days::new(1)).is_none_or(|x| x.month() != day.month());
            day.day() == d || (last && d > day.day())
        });
        // Times skipped by a daylight saving switch run at the next valid day.
        let at = Local.from_local_datetime(&day.and_time(time)).earliest()?;
        (weekday_ok && month_ok && at > after).then_some(at)
    })
}

#[cfg(windows)]
fn drive_mask() -> u32 {
    // SAFETY: no arguments.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() }
}

#[cfg(windows)]
fn idle_time() -> Duration {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: `info` is valid and its size field is set.
    unsafe {
        if GetLastInputInfo(&mut info) == 0 {
            return Duration::ZERO;
        }
        // Both values wrap around together after 49 days.
        Duration::from_millis(GetTickCount().wrapping_sub(info.dwTime) as u64)
    }
}

#[cfg(not(windows))]
fn drive_mask() -> u32 {
    0
}
#[cfg(not(windows))]
fn idle_time() -> Duration {
    Duration::ZERO
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn clock_times() {
        let mut t = AtTime { hour: 14, minute: 30, weekdays: vec![], month_day: None };
        assert_eq!(next_time(&t, at(2026, 1, 5, 14, 29)), Some(at(2026, 1, 5, 14, 30)));
        assert_eq!(next_time(&t, at(2026, 1, 5, 14, 30)), Some(at(2026, 1, 6, 14, 30)));
        // 5 January 2026 is a Monday.
        t.weekdays = vec![0, 4];
        assert_eq!(next_time(&t, at(2026, 1, 5, 15, 0)), Some(at(2026, 1, 9, 14, 30)));
        t.weekdays.clear();
        t.month_day = Some(31);
        assert_eq!(next_time(&t, at(2026, 1, 31, 15, 0)), Some(at(2026, 2, 28, 14, 30)));
        t.month_day = Some(15);
        assert_eq!(next_time(&t, at(2026, 1, 15, 15, 0)), Some(at(2026, 2, 15, 14, 30)));
        t.hour = 99;
        assert_eq!(next_time(&t, at(2026, 1, 15, 15, 0)), None);
    }

    /// Nor does the letter change when an encrypted drive is unlocked.
    #[cfg(windows)]
    #[test]
    fn a_card_in_a_reader_is_noticed() {
        let drive = local::drives().into_iter().find(|d| !d.network && !d.serial.is_empty()).unwrap();
        let mut job = Job::default();
        job.automation.on_device = true;
        let place = Location::Removable { serial: drive.serial.clone(), label: String::new(), path: "x".into() };
        job.roots.push(Root { location: place, ..Default::default() });
        let jobs = [job];
        let mut c = Clock::new();
        assert!(c.arrived_drives(&jobs).is_empty(), "it was there from the start");
        c.drives.clear();
        assert!(c.arrived_drives(&jobs).is_empty(), "not looked again yet");
        c.drives_checked -= RECHECK * 2;
        let arrived = c.arrived_drives(&jobs);
        assert!(arrived.iter().any(|d| d.serial == drive.serial && uses_drive(&jobs[0], d)));
        assert_eq!(c.drives.get(&drive.serial.to_lowercase()), Some(&drive.path));
    }

    #[test]
    fn waiting_for_a_folder_is_reported_once() {
        let tmp = tempfile::tempdir().unwrap();
        let data = crate::config::DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        std::fs::write(data.settings(), r#"{"settings":{"language":"en"}}"#).unwrap();
        let eng = Engine::open(data, true, Box::new(|_| {})).unwrap();
        let mut job = Job { name: "J".into(), roots: vec![], ..Default::default() };
        job.automation.on_change_min = Some(0);
        for n in ["a", "b"] {
            let path = tmp.path().join(n);
            std::fs::create_dir(&path).unwrap();
            let path = path.to_string_lossy().into_owned();
            let location = Location::Folder { path, login: String::new(), password: String::new() };
            job.roots.push(Root { location, ..Default::default() });
        }
        std::fs::write(tmp.path().join("a/f"), "x").unwrap();
        eng.save_job(job.clone()).unwrap();
        assert!(eng.start(&job.id, Goal::Synchronize, false).unwrap().join().unwrap());

        let mut c = Clock::new();
        assert!(!c.changed(&eng, &job, Duration::ZERO));
        for n in ["a", "b"] {
            std::fs::rename(tmp.path().join(n), tmp.path().join(format!("{n} away"))).unwrap();
        }
        *c.watches[&job.id].changed.lock() = Some(Instant::now());
        for _ in 0..3 {
            c.watches.get_mut(&job.id).unwrap().checked -= RECHECK * 2;
            assert!(!c.changed(&eng, &job, Duration::ZERO));
        }
        let told = eng.log.since(0).iter().filter(|l| l.text.contains("waits until")).count();
        assert_eq!(told, 1);
        for n in ["a", "b"] {
            std::fs::rename(tmp.path().join(format!("{n} away")), tmp.path().join(n)).unwrap();
        }
        c.watches.get_mut(&job.id).unwrap().checked -= RECHECK * 2;
        assert!(c.changed(&eng, &job, Duration::ZERO), "both are back");
    }

    #[test]
    fn own_files_do_not_count_as_changes() {
        assert!(is_own_file(std::path::Path::new("/x/_ONESYNC/lock.json")));
        assert!(is_own_file(std::path::Path::new("/x/abc.onesync-tmp")));
        assert!(!is_own_file(std::path::Path::new("/x/a.txt")));
    }
}
