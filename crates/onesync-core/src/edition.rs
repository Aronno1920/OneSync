//! The free edition: without an activation key, OneSync works for ten days.
//!
//! The days count from the first start on this computer. When that was, and the latest moment seen
//! since then, is kept in the folder of the settings and in the registry, so that neither new
//! settings nor a clock that is set back begin the ten days anew. Without a server there is no
//! more certainty than that: whoever removes both begins again.

use crate::activation;
use crate::config::{write_atomic, DataDir};
use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::registry;
use crate::text;
use chrono::Local;
use std::path::PathBuf;

pub const DAYS: u32 = 10;
const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;

/// Where the registry keeps it. The copy for automated tests has a place of its own, so that it
/// does not use up the days of the computer that it runs on.
const KEY: &str = match option_env!("ONESYNC_TEST_COPY") {
    _ if cfg!(test) => r"Software\OneSync unit test",
    Some(_) => concat!(r"Software\", env!("CARGO_PKG_AUTHORS"), r"\OneSync test copy"),
    None => concat!(r"Software\", env!("CARGO_PKG_AUTHORS"), r"\OneSync free edition"),
};
const NAME: &str = "days";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    Pro,
    /// 0 when the time is over.
    Free { days_left: u32 },
}

impl Edition {
    /// For the free edition, the first call on a computer is the beginning of the ten days.
    pub fn now(dir: &DataDir) -> Self {
        if activation::is_active(dir) {
            return Self::Pro;
        }
        let places = Places { file: dir.free_edition(), key: KEY };
        Self::Free { days_left: places.days_left(Local::now().timestamp()) }
    }

    /// Whether jobs may run.
    pub fn check(self) -> Result<()> {
        match self {
            Self::Free { days_left: 0 } => Err(Error::other(over())),
            _ => Ok(()),
        }
    }
}

/// What to tell when the time is over.
pub fn over() -> Text {
    text!("activation.over", days = DAYS)
}

/// The free edition as if it had been started that many days ago, for tests of the finished
/// program. The content of [`DataDir::free_edition`].
pub fn started_before(days: u32) -> String {
    let now = Local::now().timestamp();
    Record { first: now - i64::from(days) * DAY, last: now }.seal(activation::hardware_id())
}

/// In seconds since 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Record {
    first: i64,
    last: i64,
}

impl Record {
    /// With a checksum, so that a changed record does not count, nor one from another computer.
    fn seal(self, id: &str) -> String {
        let Self { first, last } = self;
        let sum = blake3::derive_key("OneSync 2026-12-28 free edition", format!("{id} {first} {last}").as_bytes());
        let sum: String = sum[..8].iter().map(|b| format!("{b:02x}")).collect();
        format!("{first}-{last}-{sum}")
    }

    fn read(text: &str, id: &str) -> Option<Self> {
        let mut parts = text.trim().split('-');
        let record = Self { first: parts.next()?.parse().ok()?, last: parts.next()?.parse().ok()? };
        (record.seal(id) == text.trim()).then_some(record)
    }
}

struct Places {
    file: PathBuf,
    key: &'static str,
}

impl Places {
    fn days_left(&self, now: i64) -> u32 {
        let id = activation::hardware_id();
        let in_file = std::fs::read_to_string(&self.file).ok().and_then(|t| Record::read(&t, id));
        let in_registry = registry::of_user(self.key, NAME).and_then(|t| Record::read(&t, id));
        let known = || in_file.iter().chain(&in_registry);
        let first = known().map(|r| r.first).min().unwrap_or(now);
        let last = known().map(|r| r.last).max().unwrap_or(now).max(now);

        let record = Record { first, last };
        let outdated = |r: Option<Record>| r.is_none_or(|r| r.first != first || last - r.last >= HOUR);
        // A place that cannot be written is no reason to keep people from their work.
        if outdated(in_file) {
            let _ = write_atomic(&self.file, &record.seal(id));
        }
        if outdated(in_registry) {
            registry::set_of_user(self.key, NAME, &record.seal(id));
        }
        let left = first + i64::from(DAYS) * DAY - last;
        ((left.max(0) + DAY - 1) / DAY) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const START: i64 = 1_800_000_000;

    /// A folder and a place in the registry that vanish afterwards.
    struct Rig {
        places: Places,
        _tmp: tempfile::TempDir,
    }

    impl Rig {
        fn new(key: &'static str) -> Self {
            forget(key);
            let tmp = tempfile::tempdir().unwrap();
            Self { places: Places { file: tmp.path().join("free-edition.txt"), key }, _tmp: tmp }
        }
        fn after(&self, days: f64) -> u32 {
            self.places.days_left(START + (days * DAY as f64) as i64)
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            forget(self.places.key);
        }
    }

    fn forget(key: &str) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
            let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
            // SAFETY: the text is null-terminated and names a key that only these tests create.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        }
        #[cfg(not(windows))]
        let _ = key;
    }

    #[test]
    fn ten_days_from_the_first_start() {
        let rig = Rig::new(r"Software\OneSync unit test 1");
        for (days, left) in [(0.0, 10), (0.01, 10), (0.99, 10), (1.0, 9), (8.5, 2), (9.0, 1), (9.99, 1), (10.0, 0), (400.0, 0)] {
            assert_eq!(rig.after(days), left, "after {days} days");
        }
    }

    #[test]
    fn a_clock_that_is_set_back_does_not_help() {
        let rig = Rig::new(r"Software\OneSync unit test 2");
        rig.after(0.0);
        assert_eq!(rig.after(7.0), 3);
        assert_eq!(rig.after(1.0), 3);
        assert_eq!(rig.after(-300.0), 3);
        assert_eq!(rig.after(12.0), 0);
        assert_eq!(rig.after(1.0), 0);
    }

    #[cfg(windows)]
    #[test]
    fn one_of_the_two_places_is_enough_and_brings_back_the_other() {
        let rig = Rig::new(r"Software\OneSync unit test 3");
        rig.after(0.0);
        fs::remove_file(&rig.places.file).unwrap();
        assert_eq!(rig.after(4.0), 6);
        assert!(rig.places.file.exists());
        forget(rig.places.key);
        assert_eq!(rig.after(5.0), 5);
        assert!(registry::of_user(rig.places.key, NAME).is_some());
        // Changed by hand: as if it were not there.
        fs::write(&rig.places.file, format!("{}-{}-0123456789abcdef", START + 5 * DAY, START + 5 * DAY)).unwrap();
        assert_eq!(rig.after(5.0), 5);
    }

    #[test]
    fn a_record_counts_only_on_its_own_computer() {
        let record = Record { first: START, last: START + 5 };
        let text = record.seal("6E6B15BE9194EA41");
        assert_eq!(Record::read(&format!("{text}\r\n"), "6E6B15BE9194EA41"), Some(record));
        assert_eq!(Record::read(&text, "6E6B15BE9194EA42"), None);
        assert_eq!(Record::read(&text.replace("1800000000", "1800000001"), "6E6B15BE9194EA41"), None);
        for damaged in ["", "-", "x-y-z", "1800000000", "1800000000-1800000005", "ছবি"] {
            assert_eq!(Record::read(damaged, "6E6B15BE9194EA41"), None, "{damaged}");
        }
    }

    #[test]
    fn only_the_end_of_the_free_edition_keeps_jobs_from_running() {
        assert!(Edition::Pro.check().is_ok());
        assert!(Edition::Free { days_left: 1 }.check().is_ok());
        assert!(Edition::Free { days_left: 0 }.check().unwrap_err().text().store().contains("activation.over"));
    }

    #[test]
    fn afterwards_no_job_starts_and_the_user_is_told_once() {
        use crate::engine::{Engine, Event};
        use crate::model::{Job, Location, Root};
        use crate::schedule::Scheduler;
        use crate::session::Goal;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use std::sync::Arc;

        forget(KEY);
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        let told = Arc::new(AtomicUsize::new(0));
        let count = told.clone();
        let sink = move |e| {
            if matches!(e, Event::FreeOver) {
                count.fetch_add(1, SeqCst);
            }
        };
        let eng = Engine::open(dir.clone(), true, Box::new(sink)).unwrap();
        let mut job = Job { name: "J".into(), roots: vec![], ..Default::default() };
        job.automation.on_change_min = Some(0);
        job.automation.on_start = true;
        for name in ["a", "b"] {
            let path = tmp.path().join(name);
            fs::create_dir(&path).unwrap();
            let location = Location::Folder { path: path.to_string_lossy().into(), login: String::new(), password: String::new() };
            job.roots.push(Root { location, ..Default::default() });
        }
        let id = job.id.clone();
        eng.save_job(job).unwrap();
        let run = |goal| eng.start(&id, goal, false).map(|r| r.join().unwrap()).map_err(|e| e.text().store());

        eng.respect_edition();
        assert_eq!(eng.edition(), Edition::Free { days_left: 10 });
        assert_eq!(run(Goal::Synchronize), Ok(true));

        fs::write(dir.free_edition(), started_before(10)).unwrap();
        assert_eq!(eng.edition(), Edition::Free { days_left: 0 });
        fs::write(tmp.path().join("a").join("late.txt"), "x").unwrap();
        for goal in [Goal::Analyze, Goal::Synchronize] {
            assert!(run(goal).unwrap_err().contains("activation.over"));
        }
        let scheduler = Scheduler::start(eng.clone(), false);
        std::thread::sleep(std::time::Duration::from_secs(3));
        drop(scheduler);
        assert!(!tmp.path().join("b").join("late.txt").exists());
        let log: Vec<_> = eng.log.since(0).into_iter().map(|l| l.text).collect();
        let times = |text: Text| log.iter().filter(|l| l.contains(&text.to_string())).count();
        assert_eq!((told.load(SeqCst), times(over())), (1, 1), "{log:?}");
        assert!(times(text!("schedule.hold.free_over")) <= 1, "{log:?}");
        forget(KEY);
    }

    #[test]
    fn a_place_that_cannot_be_written_stops_nobody() {
        let rig = Rig::new(r"Software\OneSync unit test 4");
        fs::create_dir(&rig.places.file).unwrap();
        assert_eq!(rig.after(0.0), 10);
        assert!(rig.places.file.is_dir());
    }
}
