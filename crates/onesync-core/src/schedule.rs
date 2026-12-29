//! Automatic synchronization: decides once per second which jobs are due, and has the folders of
//! those watched that start when files change (see [`crate::watch`]).

use crate::background::Link;
use crate::engine::Engine;
use crate::i18n::Text;
use crate::model::{AtTime, Job, Location, LogLevel};
use crate::session::Goal;
use crate::storage::local;
use crate::text;
use crate::watch::Guard;
use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often to look for drives.
const RECHECK: Duration = Duration::from_secs(10);
/// How often to look whether the free edition still works.
const EDITION: Duration = Duration::from_secs(60);
/// How long the end of the program waits for guards. One may be waiting for a server.
const FAREWELL: Duration = Duration::from_secs(3);

pub struct Scheduler {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Scheduler {
    /// `light` suppresses jobs that are set to run when the program starts.
    pub fn start(eng: Arc<Engine>, light: bool) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            // First of all, so that no change is missed. Looking at the drives can take a while.
            let mut guards = Guards::default();
            // A window leaves everything to a program in the background as long as there is one.
            let mut link = (!eng.is_background()).then(|| Link::new(&eng));
            let mut on_duty = link.as_mut().is_none_or(|l| !l.follow(&eng));
            guards.follow(&eng, on_duty);
            let mut clock = Clock::new();
            let mut free = FreeEdition::default();
            free.follow(&eng);
            if !light && on_duty {
                for j in eng.profile().jobs.iter().filter(|j| j.automation.on_start) {
                    let _ = launch(&eng, j, "schedule.program_started");
                }
            }
            loop {
                on_duty = link.as_mut().is_none_or(|l| !l.follow(&eng));
                guards.follow(&eng, on_duty);
                free.follow(&eng);
                clock.tick(&eng, &guards, on_duty);
                if stopped.recv_timeout(Duration::from_secs(1)) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
            guards.end();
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

/// `why` is the key of the reason. Refusals are temporary, so the caller tries again. They come
/// with the key of what to say about them, unless the job is running, which everybody can see.
fn launch(eng: &Arc<Engine>, job: &Job, why: &'static str) -> Result<(), Option<&'static str>> {
    if eng.start(&job.id, Goal::Synchronize, true).is_ok() {
        eng.log.job(LogLevel::Brief, &job.name, text!("schedule.automatic", why = Text::key(why)));
        Ok(())
    } else if eng.edition().check().is_err() {
        Err(Some("schedule.hold.free_over"))
    } else if eng.is_paused() {
        Err(Some("schedule.hold.paused"))
    } else if eng.is_reviewed(&job.id, false) {
        Err(Some("schedule.hold.reviewed"))
    } else {
        Err(None)
    }
}

/// Tells the user once when the days of the free edition are over. Otherwise, people who never open
/// the window would not notice that their jobs no longer run.
#[derive(Default)]
struct FreeEdition {
    checked: Option<Instant>,
    over: bool,
}

impl FreeEdition {
    fn follow(&mut self, eng: &Engine) {
        if self.checked.is_some_and(|t| t.elapsed() < EDITION) {
            return;
        }
        self.checked = Some(Instant::now());
        let result = eng.edition().check();
        if let (Err(e), false) = (&result, self.over) {
            eng.log.add(LogLevel::Warning, e);
            eng.free_over();
        }
        self.over = result.is_err();
    }
}

/// The guards of all jobs that start when files change.
#[derive(Default)]
struct Guards {
    all: HashMap<String, Guard>,
    /// Those that ended by themselves, which must not happen, with the time.
    fallen: HashMap<String, Instant>,
}

impl Guards {
    /// Make the guards fit the jobs as they are now. There are none if another program does that.
    fn follow(&mut self, eng: &Arc<Engine>, on_duty: bool) {
        /// If it happens again and again, it must not take all the time of the computer.
        const PAUSE: Duration = Duration::from_secs(60);
        let jobs = if on_duty { eng.profile().jobs } else { vec![] };
        let job = |id: &str| jobs.iter().find(|j| j.id == id);
        self.fallen.retain(|_, t| t.elapsed() < PAUSE);
        self.all.retain(|id, g| {
            if !g.is_alive() {
                self.fallen.insert(id.clone(), Instant::now());
                return false;
            }
            job(id).is_some_and(|j| g.fits(j))
        });
        for j in &jobs {
            if !self.all.contains_key(&j.id) && !self.fallen.contains_key(&j.id) {
                self.all.extend(Guard::new(eng, j).map(|g| (j.id.clone(), g)));
            }
        }
    }

    fn last_start(&self, job: &str) -> i64 {
        self.all.get(job).map_or(0, Guard::last_start)
    }

    fn end(self) {
        self.all.values().for_each(Guard::stop);
        let until = Instant::now() + FAREWELL;
        self.all.values().for_each(|g| g.wait(until));
    }
}

struct Clock {
    last_tick: DateTime<Local>,
    /// Last start per job, for the periodic timer.
    last_run: HashMap<String, i64>,
    idle_done: HashSet<String>,
    drive_mask: u32,
    /// Path of each connected drive by serial number.
    drives: HashMap<String, String>,
    drives_checked: Instant,
    /// Jobs that are due but could not start yet, with the key of the reason.
    due: HashMap<String, &'static str>,
    /// What the log says about why they could not.
    held: HashMap<String, &'static str>,
}

impl Clock {
    fn new() -> Self {
        Self {
            last_tick: Local::now(),
            last_run: HashMap::new(),
            idle_done: HashSet::new(),
            drive_mask: drive_mask(),
            drives: by_serial(&local::drives()),
            drives_checked: Instant::now(),
            due: HashMap::new(),
            held: HashMap::new(),
        }
    }

    /// If another program is on duty, this only keeps up with the time, so that nothing is done
    /// twice or late when it takes over.
    fn tick(&mut self, eng: &Arc<Engine>, guards: &Guards, on_duty: bool) {
        let now = Local::now();
        let jobs = eng.profile().jobs;
        let arrived = self.arrived_drives(&jobs);
        let idle = idle_time();
        if !on_duty {
            self.due.clear();
            self.held.clear();
            self.last_run.clear();
            for (job, min) in jobs.iter().filter_map(|j| Some((j, j.automation.on_idle_min?))) {
                if idle < Duration::from_secs(min.max(1) * 60) {
                    self.idle_done.remove(&job.id);
                } else {
                    self.idle_done.insert(job.id.clone());
                }
            }
            self.last_tick = now;
            return;
        }
        self.due.retain(|id, _| jobs.iter().any(|j| j.id == *id && j.automation.any()));

        for job in jobs.iter().filter(|j| j.automation.any()) {
            let a = &job.automation;
            if let Some(min) = a.every_min {
                let last = *self.last_run.entry(job.id.clone()).or_insert_with(|| {
                    let last = eng.db.runs(Some(&job.id), 1).ok().and_then(|r| r.first().map(|r| r.started));
                    // Do not start everything at once right after launch.
                    last.unwrap_or(now.timestamp())
                });
                let last = last.max(guards.last_start(&job.id));
                if now.timestamp() - last >= (min.max(1) * 60) as i64 {
                    self.due.entry(job.id.clone()).or_insert("schedule.period");
                }
            }
            if let Some(t) = &a.at_time {
                if next_time(t, self.last_tick).is_some_and(|n| n <= now) {
                    self.due.entry(job.id.clone()).or_insert("schedule.time");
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
                match launch(eng, job, why) {
                    Ok(()) => {
                        self.due.remove(&job.id);
                        self.held.remove(&job.id);
                        self.last_run.insert(job.id.clone(), now.timestamp());
                    }
                    Err(Some(what)) if self.held.insert(job.id.clone(), what) != Some(what) => {
                        eng.log.job(LogLevel::Brief, &job.name, Text::key(what));
                    }
                    Err(_) => {}
                }
            }
        }
        self.last_tick = now;
    }

    fn arrived_drives(&mut self, jobs: &[Job]) -> Vec<local::Drive> {
        let mask = drive_mask();
        // A card reader keeps its letter without a card, and so does a drive that is locked.
        let look = self.drives_checked.elapsed() > RECHECK && jobs.iter().any(|j| j.automation.on_device);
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
}

fn by_serial(drives: &[local::Drive]) -> HashMap<String, String> {
    let known = drives.iter().filter(|d| !d.serial.is_empty());
    known.map(|d| (d.serial.to_lowercase(), d.path.clone())).collect()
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

/// How long nobody has used the computer.
#[cfg(windows)]
fn idle_time() -> Duration {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut session = 0;
    // SAFETY: the number of this process, and a place for the answer.
    let known = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } != 0;
    if known && session == 0 {
        // Services have a session of their own, in which there is never any input.
        return idle_time_of_all();
    }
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

/// The same for everybody who is logged on. Nobody at all counts as idle for ever. Windows does
/// not tell when somebody last used the screen and keyboard of the computer itself, so whoever
/// has logged on there counts as busy until the computer is locked.
#[cfg(windows)]
fn idle_time_of_all() -> Duration {
    use windows_sys::Win32::System::RemoteDesktop::*;
    let (mut all, mut n) = (std::ptr::null_mut(), 0);
    // SAFETY: Windows allocates the list and every answer, which are released again. An answer
    // counts only if it has the expected size.
    unsafe {
        if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut all, &mut n) == 0 {
            return Duration::ZERO;
        }
        let mut idle = Duration::MAX;
        for s in std::slice::from_raw_parts(all, n as usize).iter().filter(|s| s.State == WTSActive) {
            let (mut answer, mut size) = (std::ptr::null_mut(), 0);
            let ok = WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, s.SessionId, WTSSessionInfo, &mut answer, &mut size) != 0;
            let mut mine = Duration::ZERO;
            if ok && size as usize >= size_of::<WTSINFOW>() {
                let info = &*(answer as *const WTSINFOW);
                if info.LastInputTime > 0 {
                    // In units of 100 nanoseconds.
                    mine = Duration::from_micros((info.CurrentTime - info.LastInputTime).max(0) as u64 / 10);
                }
            }
            if ok {
                WTSFreeMemory(answer as _);
            }
            idle = idle.min(mine);
        }
        WTSFreeMemory(all as _);
        idle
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
    use crate::model::Root;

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
}
