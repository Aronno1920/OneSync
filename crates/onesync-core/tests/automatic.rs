//! Jobs that start by themselves when files change: what is noticed, when the job starts, and
//! when it must not. Everything here goes through the scheduler and the real file system.

use onesync_core::config::DataDir;
use onesync_core::engine::Engine;
use onesync_core::model::*;
use onesync_core::plan::Action;
use onesync_core::schedule::Scheduler;
use onesync_core::session::{Goal, State};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A job from folder `a` to folder `b` that starts immediately when files change.
struct Rig {
    // Dropped in this order: everything lets go of the folders before they are removed.
    scheduler: Option<Scheduler>,
    eng: Arc<Engine>,
    id: String,
    tmp: tempfile::TempDir,
}

fn folder(p: &Path) -> Location {
    Location::Folder { path: p.to_string_lossy().into(), login: String::new(), password: String::new() }
}

fn job(name: &str, a: &Path, b: &Path) -> Job {
    let mut j = Job { name: name.into(), roots: vec![], source: Some(0), ..Default::default() };
    j.roots = [a, b].map(|p| Root { location: folder(p), ..Default::default() }).into();
    j.propagate_deletions = true;
    j.automation.on_change_min = Some(0);
    j.automation.settle_sec = 1;
    j
}

impl Rig {
    fn new(change: impl FnOnce(&mut Job)) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        fs::write(data.settings(), r#"{"settings":{"language":"en"}}"#).unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let eng = Engine::open(data, false, Box::new(|_| {})).unwrap();
        let mut j = job("Test", &a, &b);
        change(&mut j);
        let id = j.id.clone();
        eng.save_job(j).unwrap();
        Rig { scheduler: None, eng, id, tmp }
    }

    /// The same with some files that are synchronized already, and watching has begun.
    fn watching(change: impl FnOnce(&mut Job)) -> Self {
        let mut r = Rig::new(change);
        for f in ["one", "two", "three", "sub/four"] {
            r.put("a", f, f);
        }
        assert!(r.eng.start(&r.id, Goal::Synchronize, false).unwrap().join().unwrap());
        r.watch();
        r
    }

    fn watch(&mut self) {
        let before = self.logged("Watching for changes in").len();
        self.scheduler = Some(Scheduler::start(self.eng.clone(), false));
        self.until("watching", || self.logged("Watching for changes in").len() > before);
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }
    fn put(&self, root: &str, rel: &str, text: &str) {
        let p = self.at(root).join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn get(&self, root: &str, rel: &str) -> Option<String> {
        fs::read_to_string(self.at(root).join(rel)).ok()
    }
    fn edit(&self, change: impl FnOnce(&mut Job)) {
        let mut j = self.eng.job(&self.id).unwrap();
        change(&mut j);
        self.eng.save_job(j).unwrap();
    }

    fn logged(&self, text: &str) -> Vec<String> {
        self.eng.log.since(0).into_iter().map(|l| l.text).filter(|t| t.contains(text)).collect()
    }
    fn runs(&self) -> usize {
        self.eng.history(Some(&self.id)).unwrap().len()
    }
    fn until(&self, what: &str, is_so: impl Fn() -> bool) {
        self.within(40, what, is_so);
    }
    fn within(&self, seconds: u64, what: &str, is_so: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(seconds);
        while !is_so() {
            assert!(Instant::now() < end, "not within {seconds} s: {what}. The log: {:#?}", self.logged(""));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    /// The folders are equal and nothing goes on any more.
    fn until_same(&self) {
        self.until("both folders are equal", || !self.eng.any_active() && tree(&self.at("a")) == tree(&self.at("b")));
    }
    /// Long enough for a start that must not happen.
    fn nothing_happens(&self, what: &str) {
        let before = self.runs();
        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(self.runs(), before, "{what}. The log: {:#?}", self.logged(""));
        assert!(!self.eng.any_active(), "{what}");
    }
    /// What `change` does leads to exactly one synchronization, after which both are equal.
    fn one_run(&self, what: &str, change: impl FnOnce()) {
        let before = self.runs();
        change();
        self.until(what, || self.runs() > before);
        self.until_same();
        self.nothing_happens(what);
        assert_eq!(self.runs(), before + 1, "{what}. The log: {:#?}", self.logged(""));
    }
}

/// Relative paths and contents, without what OneSync itself keeps there.
fn tree(base: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let rel = e.path().strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if rel == "_ONESYNC" || rel.ends_with(".onesync-tmp") {
                continue;
            }
            if e.path().is_dir() {
                out.push((rel, None));
                walk(base, &e.path(), out);
            } else {
                out.push((rel, fs::read(e.path()).ok()));
            }
        }
    }
    let mut out = vec![];
    walk(base, base, &mut out);
    out.sort();
    out
}

// ---------------------------------------------------------------- what is noticed

#[test]
fn every_kind_of_change_starts_the_job_once() {
    let r = Rig::watching(|_| {});
    let a = r.at("a");
    r.one_run("a new file", || r.put("a", "new.txt", "1"));
    r.one_run("a changed file", || r.put("a", "new.txt", "second"));
    r.one_run("a renamed file", || fs::rename(a.join("new.txt"), a.join("other.txt")).unwrap());
    r.one_run("a deleted file", || fs::remove_file(a.join("other.txt")).unwrap());
    r.one_run("a new folder", || fs::create_dir(a.join("empty")).unwrap());
    r.one_run("a renamed folder", || fs::rename(a.join("sub"), a.join("renamed")).unwrap());
    r.one_run("a deleted folder", || fs::remove_dir(a.join("empty")).unwrap());
    // Everything went through the source; nothing else is a reason. The comparison at the beginning
    // may notice the first change before the report of it is judged.
    let unnoticed = r.logged("because files had changed unnoticed").len();
    assert!(unnoticed <= 1 && r.logged("because files changed").len() + unnoticed == 7, "{:#?}", r.logged(""));
}

#[test]
fn changes_deep_inside_are_noticed() {
    let r = Rig::watching(|_| {});
    let deep = "l1/l2/l3/l4/l5/file.txt";
    r.one_run("created", || r.put("a", deep, "1"));
    r.one_run("changed", || r.put("a", deep, "22"));
    r.one_run("deleted", || fs::remove_file(r.at("a").join(deep)).unwrap());
    // A path that is longer than programs used to be able to handle.
    let long = ["a folder with quite a long name of its own"; 8].join("/");
    let base = PathBuf::from(format!(r"{}{}", if cfg!(windows) { r"\\?\" } else { "" }, r.at("a").display()));
    let dir = long.split('/').fold(base, |d, n| d.join(n));
    r.one_run("a long path", || {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("file"), "x").unwrap();
    });
}

/// The system only reports the folder, not the files that came with it.
#[test]
fn folders_that_arrive_with_their_contents_are_noticed() {
    let r = Rig::watching(|_| {});
    for f in ["x", "y/z"] {
        r.put("elsewhere/box", f, f);
    }
    r.one_run("moved in", || fs::rename(r.at("elsewhere/box"), r.at("a/box")).unwrap());
    r.one_run("moved within", || fs::rename(r.at("a/box/y"), r.at("a/sub/y")).unwrap());
    // Another folder takes the name of one that is known.
    r.put("elsewhere/box", "different", "1");
    r.one_run("exchanged", || {
        fs::rename(r.at("a/box"), r.at("elsewhere/old")).unwrap();
        fs::rename(r.at("elsewhere/box"), r.at("a/box")).unwrap();
    });
    r.one_run("moved away", || fs::rename(r.at("a/sub"), r.at("elsewhere/sub")).unwrap());
}

/// In both directions, and the job's own writes must not start it again.
#[test]
fn an_all_way_job_starts_from_both_sides_and_not_by_itself() {
    let r = Rig::watching(|j| j.source = None);
    r.one_run("in the first", || r.put("a", "from a/1", "1"));
    r.one_run("in the second", || r.put("b", "from b/deep/2", "2"));
    r.one_run("many", || (0..200).for_each(|n| r.put("b", &format!("many/{}/{n}", n % 7), "x")));
}

// ---------------------------------------------------------------- when it starts

#[test]
fn many_changes_in_a_row_lead_to_one_run() {
    let r = Rig::watching(|_| {});
    r.one_run("300 files, edited again and again", || {
        for round in 0..3 {
            for n in 0..300 {
                r.put("a", &format!("d{}/f{n}", n % 10), &format!("{round}"));
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
}

/// The pause is counted from the last change, not from the first.
#[test]
fn the_pause_before_the_start_can_be_set() {
    let r = Rig::watching(|j| j.automation.settle_sec = 4);
    let before = r.runs();
    for n in 0..4 {
        r.put("a", "one", &format!("{n}"));
        std::thread::sleep(Duration::from_secs(2));
    }
    assert_eq!(r.runs(), before, "it never paused for four seconds");
    r.until("started", || r.runs() == before + 1);
    assert_eq!(r.get("b", "one").as_deref(), Some("3"));
}

/// Something that never comes to rest must not keep everything else from being synchronized.
#[test]
fn changes_without_a_pause_do_not_prevent_the_start() {
    let r = Rig::watching(|_| {});
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            // A log that its program keeps open.
            let mut f = OpenOptions::new().append(true).create(true).open(r.at("a/busy.log")).unwrap();
            while !stop.load(Relaxed) {
                writeln!(f, "line").unwrap();
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        r.put("a", "document", "finished");
        // The limit is half a minute.
        let end = Instant::now() + Duration::from_secs(50);
        while r.get("b", "document").is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let arrived = r.get("b", "document");
        let log = r.get("b", "busy.log");
        stop.store(true, Relaxed);
        assert!(arrived.is_some(), "{:#?}", r.logged(""));
        if cfg!(windows) {
            assert_eq!(log, None, "it is still being written");
        }
    });
    // It follows once its program has closed it.
    r.until_same();
}

#[test]
fn what_makes_no_difference_does_not_start_the_job() {
    let r = Rig::watching(|j| {
        j.exclude = vec![Filter::new("*.bak", ApplyTo::Files), Filter::new("cache", ApplyTo::Folders)];
        j.source = None;
    });
    let a = r.at("a");
    // The comparison at the beginning notices even what exists only for a moment. Nothing is left
    // of it after a run.
    r.one_run("a real change", || r.put("a", "two", "changed"));
    let before = r.runs();
    // Temporary files that come and go.
    for n in 0..20 {
        fs::write(a.join(format!("~{n}.tmp")), "x").unwrap();
        fs::remove_file(a.join(format!("~{n}.tmp"))).unwrap();
    }
    // The same contents and time.
    let time = fs::metadata(a.join("one")).unwrap().modified().unwrap();
    fs::write(a.join("one"), "one").unwrap();
    File::options().write(true).open(a.join("one")).unwrap().set_modified(time).unwrap();
    // Filters.
    r.put("a", "sub/old.bak", "x");
    r.put("a", "sub/cache/deep/file", "x");
    r.nothing_happens("nothing of this takes part");
    assert_eq!(r.runs(), before, "{:#?}", r.logged(""));
    // While what does take part still starts it.
    r.put("a", "sub/real", "x");
    r.until("the real one", || r.get("b", "sub/real").is_some());
}

// ---------------------------------------------------------------- incomplete files

/// The copy must never be smaller than the original, however slowly that arrives.
#[cfg(windows)]
#[test]
fn a_file_that_arrives_slowly_is_copied_when_it_is_complete() {
    const PART: usize = 1 << 20;
    let r = Rig::watching(|_| {});
    let (from, to) = (r.at("a/large.bin"), r.at("b/large.bin"));
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut f = File::create(&from).unwrap();
            for n in 0..6u8 {
                f.write_all(&vec![n; PART]).unwrap();
                // Longer than the pause before the start.
                std::thread::sleep(Duration::from_millis(2500));
            }
        });
        std::thread::sleep(Duration::from_secs(3));
        // The others need not wait for it.
        r.put("a", "small", "x");
        r.within(12, "the small file", || r.get("b", "small").is_some());
        assert!(!writer.is_finished());
        while !writer.is_finished() {
            assert!(!to.exists(), "copied too early");
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    r.until("copied", || to.exists());
    assert_eq!(fs::read(&from).unwrap(), fs::read(&to).unwrap());
    assert_eq!(r.logged("in use and will be copied later").len(), 1, "{:#?}", r.logged(""));
    r.until_same();
}

/// A program keeps a file for itself, as Explorer does while it copies one.
#[cfg(windows)]
#[test]
fn a_locked_file_does_not_hold_up_the_others() {
    use std::os::windows::fs::OpenOptionsExt;
    let r = Rig::watching(|_| {});
    let mut f = OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(r.at("a/locked")).unwrap();
    f.write_all(b"half").unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(9999)).unwrap();
    r.put("a", "first", "1");
    r.within(10, "the first", || r.get("b", "first").is_some());
    r.put("a", "second", "2");
    r.within(10, "the second", || r.get("b", "second").is_some());
    f.write_all(b" and half").unwrap();
    drop(f);
    r.within(15, "the locked one", || r.get("b", "locked").as_deref() == Some("half and half"));
    assert_eq!(r.eng.history(Some(&r.id)).unwrap().iter().filter(|h| !h.success).count(), 0);
    r.until_same();
}

/// Where nobody reports that the file is free again: in the destination.
#[cfg(windows)]
#[test]
fn a_file_that_is_in_use_in_the_destination_is_tried_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let r = Rig::watching(|_| {});
    let reader = OpenOptions::new().read(true).share_mode(1).open(r.at("b/one")).unwrap();
    r.put("a", "one", "changed");
    r.put("a", "two", "changed too");
    r.within(10, "the other file", || r.get("b", "two").as_deref() == Some("changed too"));
    r.until("told", || !r.logged("in use and will be copied later").is_empty());
    assert_eq!(r.get("b", "one").as_deref(), Some("one"));
    drop(reader);
    r.until("the file", || r.get("b", "one").as_deref() == Some("changed"));
    r.until_same();
}

#[test]
fn changes_during_a_run_are_not_lost() {
    let r = Rig::watching(|_| {});
    // Slow enough to be in the middle of it.
    r.eng
        .update(|p| {
            p.settings.transfers.limit = SpeedLimit { on: true, kb_per_sec: 4000, hours: None };
            Ok(())
        })
        .unwrap();
    fs::write(r.at("a/large"), vec![1u8; 16 << 20]).unwrap();
    let copying = || r.eng.session(&r.id).state() == State::Synchronizing;
    r.until("copying", copying);
    r.put("a", "meanwhile", "1");
    r.put("a", "sub/four", "changed meanwhile");
    fs::remove_file(r.at("a/three")).unwrap();
    assert!(copying(), "finished too early");
    r.until_same();
    r.nothing_happens("everything is done");
    // One run after the other, and only as many as needed.
    let mut all = r.eng.history(Some(&r.id)).unwrap();
    all.reverse();
    assert!(all.len() <= 3, "{:#?}", r.logged(""));
    assert!(all.windows(2).all(|w| w[0].finished <= w[1].started), "two at the same time");
}

// ---------------------------------------------------------------- the user at the same time

/// The reason of the bug: looking at a job switched its automatic start off for 15 minutes,
/// and nothing said so.
#[test]
fn an_analysis_does_not_hold_back_the_start() {
    let r = Rig::watching(|_| {});
    assert!(r.eng.start(&r.id, Goal::Analyze, false).unwrap().join().unwrap());
    assert_eq!(r.eng.session(&r.id).state(), State::Analyzed);
    r.put("a", "after the analysis", "1");
    r.within(10, "synchronized", || r.get("b", "after the analysis").is_some());
    // A clock is not a reason to take the list away.
    r.until("finished", || !r.eng.any_active());
    assert!(r.eng.start(&r.id, Goal::Analyze, false).unwrap().join().unwrap());
    assert!(r.eng.start(&r.id, Goal::Synchronize, true).is_err());
}

#[test]
fn choices_of_the_user_are_not_thrown_away() {
    let mut r = Rig::watching(|_| {});
    r.scheduler = None;
    r.put("a", "one", "changed");
    assert!(r.eng.start(&r.id, Goal::Analyze, false).unwrap().join().unwrap());
    assert_eq!(r.eng.choose(&r.id, &[0], Action::Nothing).unwrap(), 0);
    r.watch();
    r.put("a", "two", "changed");
    r.until("the log says why", || !r.logged("you have made your own choices").is_empty());
    r.nothing_happens("the user decides");
    assert_eq!(r.logged("you have made your own choices").len(), 1);
    // Clearing the list is a decision too.
    r.eng.stop(&r.id);
    r.within(10, "synchronized", || r.get("b", "two").as_deref() == Some("changed"));
    r.until_same();
}

#[test]
fn a_pause_postpones_the_start() {
    let r = Rig::watching(|_| {});
    r.eng.pause_all(true);
    r.put("a", "one", "changed");
    r.until("the log says why", || !r.logged("until the jobs are resumed").is_empty());
    r.nothing_happens("paused");
    assert_eq!(r.logged("until the jobs are resumed").len(), 1);
    r.eng.pause_all(false);
    r.within(10, "synchronized", || r.get("b", "one").as_deref() == Some("changed"));
}

/// Synchronizing by hand does what was wanted. There is no need to do it again.
#[test]
fn a_run_by_hand_replaces_one_that_was_due() {
    let r = Rig::watching(|j| j.automation.settle_sec = 3);
    r.put("a", "one", "changed");
    assert!(r.eng.start(&r.id, Goal::Synchronize, false).unwrap().join().unwrap());
    assert_eq!(r.get("b", "one").as_deref(), Some("changed"));
    let runs = r.runs();
    std::thread::sleep(Duration::from_secs(4));
    r.nothing_happens("already done");
    assert_eq!(r.runs(), runs, "The log: {:#?}", r.logged(""));
}

// ---------------------------------------------------------------- the life of the watch

#[test]
fn changes_are_found_after_a_restart() {
    let mut r = Rig::watching(|_| {});
    r.scheduler = None;
    r.put("a", "one", "changed while nobody was watching");
    fs::remove_file(r.at("a/two")).unwrap();
    r.nothing_happens("nobody is watching");
    r.watch();
    r.until_same();
    assert_eq!(r.logged("because files had changed unnoticed").len(), 1);

    // Nothing has changed, so nothing starts. New changes are noticed again.
    r.scheduler = None;
    let runs = r.runs();
    r.watch();
    r.nothing_happens("nothing has changed");
    assert_eq!(r.runs(), runs);
    r.one_run("after the restart", || r.put("a", "one", "again"));
}

/// The first synchronization of a job takes a change or a click, not just a setting.
#[test]
fn a_new_job_does_not_start_before_something_changes() {
    let mut r = Rig::new(|_| {});
    r.put("a", "was there", "1");
    r.watch();
    r.nothing_happens("no change yet");
    r.put("a", "new", "2");
    r.until_same();
    assert_eq!(r.runs(), 1);
}

/// The handle of the watcher follows a renamed folder and ends with a deleted one. Neither is
/// an error.
#[test]
fn a_source_folder_that_is_replaced_is_watched_again() {
    let r = Rig::watching(|j| j.propagate_deletions = false);
    fs::rename(r.at("a"), r.at("old a")).unwrap();
    r.put("a", "in the new folder", "1");
    r.until("the contents of the new folder", || r.get("b", "in the new folder").is_some());
    r.put("a", "later", "2");
    r.until("later changes", || r.get("b", "later").is_some());
    // The old one is none of its business any more.
    r.put("old a", "wrong", "x");

    r.until("finished", || !r.eng.any_active());
    let watched = r.logged("Watching for changes in").len();
    fs::remove_dir_all(r.at("a")).unwrap();
    r.until("noticed", || !r.logged("waits until this folder is available again").is_empty());
    r.put("a", "third", "3");
    r.until("watched again", || r.logged("Watching for changes in").len() > watched);
    r.until("the third folder", || r.get("b", "third").is_some());
    r.put("a", "fourth", "4");
    r.until("changes in it", || r.get("b", "fourth").is_some());
    assert!(r.get("b", "wrong").is_none());
}

/// As with a drive that is not connected when the computer starts.
#[test]
fn a_source_folder_may_be_missing_at_first() {
    let mut r = Rig::new(|_| {});
    fs::remove_dir(r.at("a")).unwrap();
    r.scheduler = Some(Scheduler::start(r.eng.clone(), false));
    r.until("the log says so", || !r.logged("waits until this folder is available again").is_empty());
    r.nothing_happens("there is nothing to synchronize");
    r.put("a", "arrived", "1");
    r.until("synchronized", || r.get("b", "arrived").is_some());
    r.put("a", "more", "2");
    r.until("watched", || r.get("b", "more").is_some());
    assert_eq!(r.logged("waits until this folder is available again").len(), 1);
}

#[test]
fn a_destination_that_is_away_is_waited_for() {
    let r = Rig::watching(|_| {});
    fs::rename(r.at("b"), r.at("b away")).unwrap();
    let runs = r.runs();
    r.put("a", "one", "changed");
    fs::remove_file(r.at("a/two")).unwrap();
    r.until("the log says so", || !r.logged("waits until this folder is available again").is_empty());
    r.nothing_happens("it would fail");
    assert!(!r.at("b").exists(), "not created anew");
    fs::rename(r.at("b away"), r.at("b")).unwrap();
    r.until_same();
    assert_eq!((r.runs(), r.logged("waits until").len()), (runs + 1, 1));
}

#[test]
fn new_settings_apply_at_once() {
    let r = Rig::watching(|j| j.exclude = vec![Filter::new("*.txt", ApplyTo::Files)]);
    r.put("a", "x.txt", "1");
    r.nothing_happens("excluded");
    let watching = || r.logged("Watching for changes in").len();

    // A filter that was removed.
    let before = watching();
    r.edit(|j| j.exclude.clear());
    r.until("watching again", || watching() > before);
    r.until("found by comparing", || r.get("b", "x.txt").is_some());

    // Another source folder.
    r.until("finished", || !r.eng.any_active());
    r.put("c", "in c", "1");
    let before = watching();
    r.edit(|j| {
        j.roots[0].location = folder(&r.at("c"));
        j.propagate_deletions = false;
    });
    r.until("watching c", || watching() > before);
    r.put("a", "in a", "1");
    r.nothing_happens("no longer a folder of the job, and the new one did not change");
    r.put("c", "new in c", "2");
    r.until("synchronized", || r.get("b", "new in c").is_some() && r.get("b", "in c").is_some());
    assert!(r.get("b", "in a").is_none());

    // Switched off.
    r.until("finished", || !r.eng.any_active());
    r.edit(|j| j.automation.on_change_min = None);
    std::thread::sleep(Duration::from_millis(1500));
    r.put("c", "too late", "3");
    r.nothing_happens("switched off");
}

/// More at once than the system can report. It only says that there was something.
#[test]
fn a_flood_of_changes_is_not_lost() {
    let r = Rig::watching(|_| {});
    let name = "x".repeat(180);
    std::thread::scope(|s| {
        for t in 0..8 {
            let (r, name) = (&r, &name);
            s.spawn(move || (0..500).for_each(|n| r.put("a", &format!("{t}/{n}-{name}"), "1")));
        }
    });
    fs::remove_dir_all(r.at("a/0")).unwrap();
    r.within(120, "everything", || !r.eng.any_active() && tree(&r.at("a")) == tree(&r.at("b")));
}

/// A server that does not answer blocks every look at it for a long time.
#[cfg(windows)]
#[test]
fn jobs_do_not_wait_for_each_other() {
    let mut r = Rig::new(|_| {});
    for n in 1..=2 {
        let server = PathBuf::from(format!(r"\\192.0.2.{n}\share"));
        r.eng.save_job(job(&format!("Server {n}"), &server, &r.at("elsewhere"))).unwrap();
    }
    let (c, d) = (r.at("c"), r.at("d"));
    fs::create_dir(&c).unwrap();
    r.eng.save_job(job("Second", &c, &d)).unwrap();
    r.scheduler = Some(Scheduler::start(r.eng.clone(), false));
    r.within(10, "both are watched", || r.logged("Watching for changes in").len() == 2);
    r.put("a", "x", "1");
    r.put("c", "y", "2");
    r.within(10, "both are synchronized", || r.get("b", "x").is_some() && r.get("d", "y").is_some());
    // Nor does the program wait for the server when it ends.
    let start = Instant::now();
    r.scheduler = None;
    assert!(start.elapsed() < Duration::from_secs(6), "{:?}", start.elapsed());
}

/// Nothing reports what happens at a path that contains the time, or on most servers.
#[test]
fn folders_that_cannot_be_watched_are_compared() {
    let mut r = Rig::new(|j| j.automation.compare_min = Some(1));
    let year = chrono::Local::now().format("%Y").to_string();
    r.edit(|j| j.roots[0].location = folder(&r.at("a").join("<year>")));
    r.put("a", &format!("{year}/first"), "1");
    assert!(r.eng.start(&r.id, Goal::Synchronize, false).unwrap().join().unwrap());
    assert!(r.get("b", "first").is_some());
    r.scheduler = Some(Scheduler::start(r.eng.clone(), false));
    r.until("the log says so", || !r.logged("cannot be noticed immediately").is_empty());
    std::thread::sleep(Duration::from_secs(3));
    r.put("a", &format!("{year}/second"), "2");
    r.within(90, "found by comparing", || r.get("b", "second").is_some());
}
