//! A window and a program in the background with the same settings: who starts the jobs, what the
//! window shows of them, and what it can do about them.

use onesync_core::background::{self, Worker};
use onesync_core::config::DataDir;
use onesync_core::engine::{Engine, Event};
use onesync_core::model::*;
use onesync_core::schedule::Scheduler;
use onesync_core::session::{Goal, State};
use parking_lot::Mutex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What the service does, on a thread of this program.
struct Background {
    eng: Arc<Engine>,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Background {
    fn start(data: &DataDir) -> Self {
        let eng = Engine::open(data.clone(), true, Box::new(|_| {})).unwrap();
        let mut worker = Worker::start(eng.clone(), false).unwrap();
        let (stop, stopped) = channel();
        let thread = std::thread::spawn(move || {
            while stopped.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
                worker.tick();
            }
        });
        Self { eng, stop: Some(stop), thread: Some(thread) }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.stop = None;
        let ended = self.thread.take().unwrap().join();
        assert!(ended.is_ok() || std::thread::panicking());
    }
}

/// A window with one job from folder `a` to folder `b`.
struct Window {
    // Dropped in this order.
    scheduler: Option<Scheduler>,
    eng: Arc<Engine>,
    id: String,
    events: Arc<Mutex<Vec<Event>>>,
    tmp: tempfile::TempDir,
}

impl Window {
    fn new(change: impl FnOnce(&mut Job)) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        fs::write(data.settings(), r#"{"settings":{"language":"en"}}"#).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let kept = events.clone();
        let eng = Engine::open(data, false, Box::new(move |e| kept.lock().push(e))).unwrap();
        let mut j = Job { name: "Test".into(), roots: vec![], source: Some(0), ..Default::default() };
        j.roots = ["a", "b"]
            .map(|n| {
                fs::create_dir(tmp.path().join(n)).unwrap();
                let path = tmp.path().join(n).to_string_lossy().into();
                Root { location: Location::Folder { path, login: String::new(), password: String::new() }, ..Default::default() }
            })
            .into();
        j.automation.settle_sec = 1;
        change(&mut j);
        let id = j.id.clone();
        eng.save_job(j).unwrap();
        let scheduler = Some(Scheduler::start(eng.clone(), false));
        Window { scheduler, eng, id, events, tmp }
    }

    /// The job takes a while, about five seconds.
    fn slow(change: impl FnOnce(&mut Job)) -> Self {
        let w = Self::new(change);
        w.eng.update(|p| {
            p.settings.transfers.limit.on = true;
            p.settings.transfers.limit.kb_per_sec = 4096;
            Ok(())
        })
        .unwrap();
        fs::write(w.at("a").join("large"), vec![7; 10 << 20]).unwrap();
        w
    }

    fn at(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }
    fn has(&self, file: &str) -> bool {
        self.at("b").join(file).exists()
    }
    /// What the window shows about the job.
    fn shown(&self) -> serde_json::Value {
        background::status_all(&self.eng).remove(0)
    }
    fn is_shown(&self, state: &str) -> bool {
        let s = self.shown();
        s["state"] == state && s["background"] == true
    }
    fn logged(&self, text: &str) -> usize {
        self.eng.log.since(0).iter().filter(|l| l.text.contains(text)).count()
    }
    /// The window has noticed the program in the background and leaves the work to it.
    fn until_it_knows(&self) {
        self.until("the window knows", || self.events.lock().iter().any(|e| matches!(e, Event::Background)));
    }
    fn runs(&self) -> usize {
        self.eng.history(Some(&self.id)).unwrap().len()
    }
    fn until(&self, what: &str, is_so: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !is_so() {
            let log: Vec<_> = self.eng.log.since(0).into_iter().map(|l| l.text).collect();
            assert!(Instant::now() < end, "{what}: {} {log:#?}", self.shown());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn put(folder: &Path, name: &str) {
    fs::write(folder.join(name), name).unwrap();
}

#[test]
fn only_one_program_starts_the_jobs() {
    let w = Window::new(|j| j.automation.on_change_min = Some(0));
    w.until("the window watches", || w.logged("Watching for changes in") > 0);
    let b = Background::start(&w.eng.dir);
    w.until("the background watches", || b.eng.log.since(0).iter().any(|l| l.text.contains("Watching for changes in")));
    w.until_it_knows();

    put(&w.at("a"), "one");
    w.until("copied", || w.has("one") && w.runs() == 1);
    w.until("the window shows it", || w.is_shown("finished"));
    assert_eq!(w.eng.session(&w.id).state(), State::Idle, "it did not run in the window");
    w.until("its log lines are there", || w.logged("File copied") == 1 && w.logged("Summary") == 1);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(w.runs(), 1, "nobody does it again");

    drop(b);
    w.until("the window shows that it is gone", || w.shown()["state"] == "idle");
    // It takes over the watch within a second.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(w.runs(), 1, "and does nothing twice");
    put(&w.at("a"), "two");
    w.until("the window does it", || w.has("two") && w.eng.session(&w.id).state() == State::Finished);
    assert_eq!(w.runs(), 2);
}

#[test]
fn there_is_only_one_in_the_background() {
    let w = Window::new(|_| {});
    let b = Background::start(&w.eng.dir);
    let second = Engine::open(w.eng.dir.clone(), true, Box::new(|_| {})).unwrap();
    let refused = Worker::start(second.clone(), false).err().unwrap().to_string();
    assert_eq!(refused, "OneSync already works in the background with these settings");
    assert!(background::is_taken(&w.eng.dir));
    drop(b);
    assert!(!background::is_taken(&w.eng.dir));
    drop(Worker::start(second, false).unwrap());
}

#[test]
fn a_window_controls_what_runs_in_the_background() {
    let mut w = Window::slow(|_| {});
    let b = Background::start(&w.eng.dir);
    let run = || b.eng.start(&w.id, Goal::Synchronize, true).unwrap();
    let first = run();
    w.until("the window shows it", || w.is_shown("synchronizing") && w.shown()["bytes_done"].as_u64() > Some(0));

    // Nobody can get in its way.
    let error = |r: onesync_core::Result<()>| r.unwrap_err().to_string();
    assert_eq!(error(w.eng.start(&w.id, Goal::Synchronize, false).map(|_| ())), "The job is already in progress");
    assert_eq!(error(w.eng.save_job(w.eng.job(&w.id).unwrap())), "Stop the job before changing it");
    assert_eq!(error(w.eng.remove_job(&w.id)), "Stop the job before changing it");

    background::pause(&w.eng, &w.id, true).unwrap();
    w.until("paused", || w.shown()["paused"] == true);
    background::pause(&w.eng, &w.id, false).unwrap();
    w.until("resumed", || w.shown()["paused"] == false);
    background::stop(&w.eng, &w.id).unwrap();
    assert!(!first.join().unwrap());
    w.until("stopped", || w.shown()["state"] == "idle");
    assert!(!w.has("large"));

    // Once the window is closed, nobody could let it go on.
    let second = run();
    w.until("the window shows it", || w.is_shown("synchronizing"));
    background::pause(&w.eng, &w.id, true).unwrap();
    w.until("paused", || w.shown()["paused"] == true);
    w.scheduler = None;
    assert!(second.join().unwrap() && w.has("large"));
    w.until("the result is shown", || w.is_shown("finished"));
    background::stop(&w.eng, &w.id).unwrap();
    w.until("cleared", || w.shown()["state"] == "idle");
}

#[test]
fn pausing_all_jobs_lasts_as_long_as_the_window() {
    let w = Window::new(|_| {});
    let b = Background::start(&w.eng.dir);
    w.eng.pause_all(true);
    w.eng.pause_all(true);
    w.until("paused", || b.eng.is_paused());
    w.eng.pause_all(false);
    w.until("resumed", || !b.eng.is_paused());
    w.eng.pause_all(true);
    w.until("paused", || b.eng.is_paused());
    let Window { scheduler, eng, tmp, .. } = w;
    drop(scheduler);
    drop(eng);
    let end = Instant::now() + Duration::from_secs(10);
    while b.eng.is_paused() {
        assert!(Instant::now() < end, "resumed");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(b);
    drop(tmp);
}

#[test]
fn what_the_window_saves_applies_in_the_background() {
    let w = Window::new(|_| {});
    let b = Background::start(&w.eng.dir);
    b.eng.start(&w.id, Goal::Synchronize, true).unwrap().join().unwrap();
    w.until("shown", || w.is_shown("finished"));
    let mut j = w.eng.job(&w.id).unwrap();
    j.name = "Renamed".into();
    w.eng.save_job(j).unwrap();
    w.until("known there", || b.eng.job(&w.id).unwrap().name == "Renamed");
    assert_eq!(b.eng.session(&w.id).state(), State::Idle, "the results belong to the job as it was");
    w.eng.remove_job(&w.id).unwrap();
    w.until("gone there", || b.eng.job(&w.id).is_none());
}

/// An automatic run would take its place, wherever it runs.
#[test]
fn a_plan_in_the_window_holds_back_the_background() {
    let w = Window::new(|j| j.automation.on_change_min = Some(0));
    let b = Background::start(&w.eng.dir);
    w.until("the background watches", || b.eng.log.since(0).iter().any(|l| l.text.contains("Watching for changes in")));
    w.until_it_knows();
    put(&w.at("a"), "one");
    w.until("copied", || w.has("one") && w.is_shown("finished"));
    w.eng.start(&w.id, Goal::Analyze, false).unwrap().join().unwrap();
    assert_eq!(w.shown()["state"], "analyzed", "the plan in the window counts");
    let refusal = || b.eng.start(&w.id, Goal::Synchronize, true).err().map(|e| e.to_string());
    w.until("refused", || refusal().is_some_and(|e| e.contains("review")));
    w.eng.stop(&w.id);
    w.until("allowed", || refusal().is_none());
}

#[test]
fn the_window_tells_how_a_job_in_the_background_ended() {
    let w = Window::new(|j| j.handling.retry_delay_sec = 0);
    let b = Background::start(&w.eng.dir);
    // A run of its own, whose results are out of date afterwards.
    w.eng.start(&w.id, Goal::Synchronize, false).unwrap().join().unwrap();
    w.until_it_knows();
    w.events.lock().clear();
    fs::remove_dir(w.at("a")).unwrap();
    assert!(!b.eng.start(&w.id, Goal::Synchronize, true).unwrap().join().unwrap());
    let told = || w.events.lock().iter().any(|e| matches!(e, Event::Finished { automatic: true, success: false, .. }));
    w.until("told", told);
    assert_eq!(w.eng.session(&w.id).state(), State::Idle);
    assert!(w.is_shown("failed"));
    w.until("with the reason", || w.logged("Result: Not found") == 1);
}

#[test]
fn what_a_killed_program_was_doing_is_not_shown() {
    let w = Window::new(|_| {});
    let status = serde_json::json!({ "state": "synchronizing" }).to_string();
    w.eng.db.set_live(&[(w.id.clone(), status)].into()).unwrap();
    w.eng.db.add_request("stop", &w.id, "").unwrap();
    assert_eq!(w.shown()["state"], "idle");
    let b = Background::start(&w.eng.dir);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.shown()["state"], "idle");
    drop(b);
    assert!(w.eng.db.requests().unwrap().is_empty() && w.eng.db.live().unwrap().is_empty());
}
