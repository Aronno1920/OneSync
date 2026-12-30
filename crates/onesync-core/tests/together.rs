//! Several jobs at the same time: independent ones never wait for each other, a job never runs
//! twice at once, and jobs that use the same folder do not get in each other's way.

use onesync_core::config::DataDir;
use onesync_core::engine::{Engine, Event};
use onesync_core::model::*;
use onesync_core::schedule::Scheduler;
use onesync_core::session::{Goal, State};
use parking_lot::Mutex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Jobs "Job 1", "Job 2", ... from `<n>/from` to `<n>/to`, all on the same disk, that start
/// immediately when files change.
struct Rig {
    // Dropped in this order: everything lets go of the folders before they are removed.
    scheduler: Option<Scheduler>,
    eng: Arc<Engine>,
    events: Arc<Mutex<Vec<Event>>>,
    ids: Vec<String>,
    tmp: tempfile::TempDir,
}

fn folder(p: &Path) -> Location {
    Location::Folder { path: p.to_string_lossy().into(), login: String::new(), password: String::new() }
}

fn job(name: &str, from: &Path, to: &Path) -> Job {
    let mut j = Job { name: name.into(), roots: vec![], source: Some(0), ..Default::default() };
    j.roots = [from, to].map(|p| Root { location: folder(p), ..Default::default() }).into();
    j.propagate_deletions = true;
    j.automation.on_change_min = Some(0);
    j.automation.settle_sec = 1;
    j
}

/// All files of a folder with their sizes, without what OneSync itself keeps there.
fn files(dir: &Path) -> Vec<(String, u64)> {
    let all = fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().is_file());
    let mut out: Vec<_> = all.map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().len())).collect();
    out.retain(|(name, _)| !name.ends_with(".onesync-tmp"));
    out.sort();
    out
}

fn open(data: DataDir, events: &Arc<Mutex<Vec<Event>>>) -> Arc<Engine> {
    let kept = events.clone();
    Engine::open(data, false, Box::new(move |e| kept.lock().push(e))).unwrap()
}

impl Rig {
    fn new(jobs: usize) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        fs::write(data.settings(), r#"{"settings":{"language":"en"}}"#).unwrap();
        let events = Arc::default();
        let eng = open(data, &events);
        let mut r = Rig { scheduler: None, eng, events, ids: vec![], tmp };
        for n in 1..=jobs {
            let (from, to) = (r.at(&format!("{n}/from")), r.at(&format!("{n}/to")));
            r.add(&format!("Job {n}"), &from, &to);
        }
        r
    }

    fn add(&mut self, name: &str, from: &Path, to: &Path) -> String {
        fs::create_dir_all(from).unwrap();
        fs::create_dir_all(to).unwrap();
        let j = job(name, from, to);
        self.ids.push(j.id.clone());
        self.eng.save_job(j).unwrap();
        self.ids.last().unwrap().clone()
    }

    fn watch(&mut self) {
        const WATCHING: &str = "Watching for changes in";
        let before = self.logged(WATCHING).len();
        self.scheduler = Some(Scheduler::start(self.eng.clone(), false));
        self.until("all are watched", || self.logged(WATCHING).len() == before + self.ids.len());
        // The comparison at the beginning finds nothing.
        self.until("nothing goes on", || !self.eng.any_active());
    }

    /// All copying together is this slow, so that jobs with a megabyte take seconds.
    fn slow(&self, kb_per_sec: u64) {
        self.settings(|t| t.limit = SpeedLimit { on: true, kb_per_sec, hours: None });
    }
    fn settings(&self, change: impl FnOnce(&mut Transfers)) {
        self.eng.update(|p| { change(&mut p.settings.transfers); Ok(()) }).unwrap();
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }
    fn put(&self, path: &str, size: usize) {
        fs::write(self.at(path), vec![7u8; size]).unwrap();
    }
    /// As if it had started by itself, so that it asks no questions.
    fn start(&self, n: usize) -> std::thread::JoinHandle<bool> {
        self.eng.start(&self.ids[n - 1], Goal::Synchronize, true).unwrap()
    }
    fn edit(&self, n: usize, change: impl FnOnce(&mut Job)) {
        let mut j = self.eng.job(&self.ids[n - 1]).unwrap();
        change(&mut j);
        self.eng.save_job(j).unwrap();
    }
    fn activity(&self, n: usize) -> String {
        self.eng.status(&self.ids[n - 1]).activity.to_string()
    }
    fn is_same(&self, n: usize) -> bool {
        files(&self.at(&format!("{n}/from"))) == files(&self.at(&format!("{n}/to")))
    }
    fn state(&self, n: usize) -> State {
        self.eng.session(&self.ids[n - 1]).state()
    }
    /// It is copying right now.
    fn copies(&self, n: usize) -> bool {
        self.state(n) == State::Synchronizing && self.eng.status(&self.ids[n - 1]).bytes_done > 0
    }
    fn runs(&self, n: usize) -> usize {
        self.eng.history(Some(&self.ids[n - 1])).unwrap().len()
    }
    fn logged(&self, text: &str) -> Vec<String> {
        self.eng.log.since(0).into_iter().map(|l| l.text).filter(|t| t.contains(text)).collect()
    }
    fn until(&self, what: &str, is_so: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(40);
        while !is_so() {
            assert!(Instant::now() < end, "never: {what}. The log: {:#?}", self.logged(""));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn two_jobs_on_one_disk_that_start_with_changes_run_at_the_same_time() {
    let mut r = Rig::new(2);
    r.slow(2000);
    r.watch();
    r.put("1/from/large", 5 << 20);
    r.until("the first copies", || r.copies(1));
    r.put("2/from/large", 5 << 20);
    r.until("both copy at once", || r.copies(1) && r.copies(2));
    r.until("both are done", || r.at("1/to/large").exists() && r.at("2/to/large").exists() && !r.eng.any_active());
    assert_eq!(r.logged("Waiting for"), Vec::<String>::new());
}

#[test]
fn many_jobs_run_at_the_same_time_up_to_the_limit() {
    let mut r = Rig::new(6);
    r.settings(|t| t.jobs = 5);
    r.slow(4000);
    r.watch();
    (1..=6).for_each(|n| r.put(&format!("{n}/from/large"), 3 << 20));
    let copying = || (1..=6).filter(|n| r.copies(*n)).count();
    r.until("five copy at once", || copying() == 5);
    r.until("the sixth waits", || (1..=6).any(|n| r.state(n) == State::Queued));
    let waiting = (1..=6).find(|n| r.state(*n) == State::Queued).unwrap();
    assert_eq!(r.activity(waiting), "Waiting until one of the running jobs has finished");
    r.until("all are done", || {
        assert!(copying() <= 5);
        !r.eng.any_active() && (1..=6).all(|n| r.is_same(n))
    });
    assert!((1..=6).all(|n| r.runs(n) == 1), "{:#?}", r.logged(""));

    // A higher limit applies at once.
    r.settings(|t| t.jobs = 1);
    (1..=2).for_each(|n| r.put(&format!("{n}/from/second"), 6 << 20));
    r.until("one waits", || (1..=2).any(|n| r.copies(n)) && (1..=2).any(|n| r.state(n) == State::Queued));
    r.settings(|t| t.jobs = 0);
    r.until("both copy", || r.copies(1) && r.copies(2));
}

#[test]
fn a_small_job_does_not_wait_for_a_large_one() {
    let mut r = Rig::new(2);
    r.slow(1000);
    r.watch();
    r.put("1/from/large", 12 << 20);
    r.until("the large one copies", || r.copies(1));
    for n in 0..5 {
        r.put(&format!("2/from/{n}"), 100);
    }
    r.until("the small one is done", || r.runs(2) == 1 && r.is_same(2));
    assert!(r.copies(1) && r.runs(1) == 0, "the large one still copies");
    // What is shown about one has nothing to do with the other.
    let status = |n: usize| r.eng.status(&r.ids[n - 1]);
    assert_eq!((status(1).files_total, status(1).bytes_total), (1, 12 << 20));
    assert_eq!((status(2).files_done, status(2).files_total, status(2).bytes_total), (5, 5, 500));
    r.eng.stop_all();
    r.until("it is stopped", || !r.eng.any_active());
}

#[test]
fn changes_during_a_run_lead_to_one_more_run_and_never_to_two_at_once() {
    let mut r = Rig::new(2);
    r.slow(2000);
    r.watch();
    r.put("1/from/large", 6 << 20);
    r.until("it copies", || r.copies(1));
    for n in 0..20 {
        r.put(&format!("1/from/{n}"), 10 + n);
        assert!(r.eng.start_for_changes(&r.ids[0]).is_err(), "it is running already");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(r.copies(1) && r.runs(1) == 0, "all of this happened during the run");
    r.until("everything is there", || r.is_same(1) && !r.eng.any_active());
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!((r.runs(1), r.runs(2)), (2, 0), "{:#?}", r.logged(""));
}

#[test]
fn a_job_that_fails_or_is_stopped_does_not_concern_the_others() {
    let r = Rig::new(4);
    r.slow(3000);
    (1..=4).for_each(|n| r.put(&format!("{n}/from/large"), 5 << 20));
    fs::remove_dir_all(r.at("2/from")).unwrap();
    r.edit(2, |j| j.handling.other_error.auto = OnError::Stop);
    let mut runs: Vec<_> = (1..=4).map(|n| r.start(n)).collect();
    r.until("the others copy", || r.state(2) == State::Failed && [1, 3, 4].iter().all(|n| r.copies(*n)));
    r.eng.stop(&r.ids[2]);
    let results: Vec<bool> = runs.drain(..).map(|run| run.join().unwrap()).collect();
    assert_eq!(results, [true, false, false, true], "{:#?}", r.logged(""));
    assert!(r.is_same(1) && r.is_same(4) && !r.at("3/to/large").exists());
    assert_eq!([1, 2, 3, 4].map(|n| r.state(n)), [State::Finished, State::Failed, State::Idle, State::Finished]);
    // Each has its own messages, and everybody hears how each one ended.
    let messages = |n: usize| r.eng.overview(&r.ids[n - 1]).messages.len();
    assert!(messages(2) > 0 && messages(1) == 0 && messages(4) == 0);
    let told = |n: usize| r.events.lock().iter().filter_map(|e| match e {
        Event::Finished { job, success, .. } if *job == r.ids[n - 1] => Some(*success),
        _ => None,
    }).collect::<Vec<_>>();
    assert_eq!((told(1), told(2), told(4)), (vec![true], vec![false], vec![true]));
}

/// An error in the program ends one job. It must neither look as if it ran for ever nor keep its
/// folders from others.
#[test]
fn a_job_that_breaks_down_can_be_started_again() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let tmp = tempfile::tempdir().unwrap();
    let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
    let broken = AtomicBool::new(false);
    let sink = move |_| {
        let in_a_job = std::thread::current().name().is_some_and(|n| n.starts_with("job "));
        if in_a_job && !broken.swap(true, SeqCst) {
            panic!("on purpose");
        }
    };
    let eng = Engine::open(data, false, Box::new(sink)).unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    fs::create_dir(&from).unwrap();
    fs::write(from.join("x"), "1").unwrap();
    let j = job("Test", &from, &to);
    let id = j.id.clone();
    eng.save_job(j).unwrap();
    assert!(!eng.start(&id, Goal::Synchronize, false).unwrap().join().unwrap());
    assert_eq!((eng.session(&id).state(), eng.any_active()), (State::Failed, false));
    assert!(eng.start(&id, Goal::Synchronize, false).unwrap().join().unwrap() && to.join("x").exists());
}

#[test]
fn jobs_that_change_the_same_folder_run_one_after_the_other() {
    let mut r = Rig::new(3);
    // Both bring files into the same folder: the second into a part of it.
    fs::create_dir(r.at("1/to/inside")).unwrap();
    let inside = folder(&r.at("1/to/inside"));
    r.edit(2, |j| (j.roots[1].location, j.propagate_deletions) = (inside, false));
    r.edit(1, |j| j.propagate_deletions = false);
    r.slow(2000);
    r.watch();
    r.put("1/from/large", 6 << 20);
    r.until("the first copies", || r.copies(1));
    r.put("2/from/two", 100);
    r.put("3/from/three", 100);
    r.until("the second waits", || r.state(2) == State::Queued);
    assert_eq!(r.activity(2), "Waiting for \"Job 1\", which uses the same folder");
    r.until("the third has nothing to do with it", || r.is_same(3) && r.runs(3) == 1);
    assert_eq!((r.copies(1), r.state(2), r.at("1/to/inside/two").exists()), (true, State::Queued, false));
    // Not even while the first one does nothing: it has half of its work before it.
    r.eng.pause(&r.ids[0], true);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(r.state(2), State::Queued);
    r.eng.pause(&r.ids[0], false);
    r.until("both are there", || r.at("1/to/inside/two").exists() && r.at("1/to/large").exists() && !r.eng.any_active());
    let run = |n: usize| r.eng.history(Some(&r.ids[n - 1])).unwrap().pop().unwrap();
    assert!(run(1).success && run(2).success && run(2).started >= run(1).finished);
}

/// The second job passes on what the first one brings.
#[test]
fn jobs_that_are_started_together_pass_files_on_in_their_order() {
    let mut r = Rig::new(1);
    let (middle, end) = (r.at("1/to"), r.at("end"));
    r.add("Job 2", &middle, &end);
    r.slow(4000);
    r.put("1/from/large", 3 << 20);
    let runs = [r.start(1), r.start(2)];
    assert_eq!(runs.map(|run| run.join().unwrap()), [true, true]);
    assert_eq!(files(&end), files(&r.at("1/from")));
}

#[test]
fn after_a_restart_all_jobs_are_watched_and_run_at_the_same_time() {
    let mut r = Rig::new(3);
    r.watch();
    (1..=3).for_each(|n| r.put(&format!("{n}/from/first"), 10));
    r.until("they are synchronized", || (1..=3).all(|n| r.is_same(n)) && !r.eng.any_active());
    r.scheduler = None;
    r.slow(3000);
    // One change happens while the program is not running.
    r.put("1/from/large", 5 << 20);
    let data = r.eng.dir.clone();
    r.eng = open(data, &r.events);
    r.scheduler = Some(Scheduler::start(r.eng.clone(), false));
    r.until("all are watched", || r.logged("Watching for changes in").len() >= 3);
    (2..=3).for_each(|n| r.put(&format!("{n}/from/large"), 5 << 20));
    r.until("all copy at once", || (1..=3).all(|n| r.copies(n)));
    r.until("all are done", || (1..=3).all(|n| r.is_same(n)) && !r.eng.any_active());
}
