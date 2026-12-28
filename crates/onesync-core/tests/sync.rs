//! End-to-end synchronization in temporary folders. Test names state the behaviour that
//! `docs/02-architecture-and-roadmap.md` promises.

use onesync_core::config::DataDir;
use onesync_core::engine::{Engine, NeverSync, ViewKey};
use onesync_core::filter::{try_path, Verdict};
use onesync_core::model::*;
use onesync_core::plan::Action;
use onesync_core::session::{Choice, Goal, State};
use onesync_core::storage::Kind;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

struct Rig {
    // Dropped in this order: the engine lets go of its files before the folder is removed.
    eng: Arc<Engine>,
    tmp: tempfile::TempDir,
    id: String,
    n: usize,
}

fn folder(p: &Path) -> Location {
    Location::Folder { path: p.to_string_lossy().into(), login: String::new(), password: String::new() }
}

impl Rig {
    fn new(change: impl FnOnce(&mut Job)) -> Self {
        Self::with(2, false, change)
    }

    fn with(n: usize, headless: bool, change: impl FnOnce(&mut Job)) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
        // The tests read messages, whatever the language of this computer.
        fs::write(data.settings(), r#"{"settings":{"language":"en"}}"#).unwrap();
        let eng = Engine::open(data, headless, Box::new(|_| {})).unwrap();
        let mut job = Job { name: "Test".into(), roots: vec![], ..Default::default() };
        for i in 0..n {
            let p = tmp.path().join(format!("r{i}"));
            fs::create_dir(&p).unwrap();
            job.roots.push(Root { location: folder(&p), ..Default::default() });
        }
        // Tests decide themselves which warnings to look at.
        for p in [&mut job.handling.questionable, &mut job.handling.substantial_difference, &mut job.handling.other_warning] {
            p.manual = OnWarning::Ignore;
        }
        for p in [&mut job.handling.device_not_found, &mut job.handling.network, &mut job.handling.access_denied, &mut job.handling.other_error] {
            p.manual = OnError::Skip;
        }
        job.handling.retry_delay_sec = 0;
        change(&mut job);
        let id = job.id.clone();
        eng.save_job(job).unwrap();
        Rig { tmp, eng, id, n }
    }

    fn path(&self, root: usize, rel: &str) -> PathBuf {
        self.tmp.path().join(format!("r{root}")).join(rel)
    }

    /// Every write gets a later time than the one before, as real edits would.
    fn put(&self, root: usize, rel: &str, text: &str) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TICK: AtomicU64 = AtomicU64::new(0);
        let p = self.path(root, rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut f = File::create(&p).unwrap();
        f.write_all(text.as_bytes()).unwrap();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + 10 * TICK.fetch_add(1, Ordering::SeqCst));
        f.set_modified(t).unwrap();
    }

    fn get(&self, root: usize, rel: &str) -> Option<String> {
        fs::read_to_string(self.path(root, rel)).ok()
    }

    fn edit(&self, change: impl FnOnce(&mut Job)) {
        let mut j = self.eng.job(&self.id).unwrap();
        change(&mut j);
        self.eng.save_job(j).unwrap();
    }

    fn analyze(&self) -> bool {
        self.finish(self.eng.start(&self.id, Goal::Analyze, false).unwrap())
    }
    fn sync(&self) -> bool {
        self.finish(self.eng.start(&self.id, Goal::Synchronize, false).unwrap())
    }
    fn sync_auto(&self) -> bool {
        self.finish(self.eng.start(&self.id, Goal::Synchronize, true).unwrap())
    }
    /// A question that the test did not expect fails it instead of blocking it forever.
    fn finish(&self, run: std::thread::JoinHandle<bool>) -> bool {
        let end = Instant::now() + Duration::from_secs(60);
        while !run.is_finished() {
            if Instant::now() > end {
                let messages = self.eng.overview(&self.id).messages;
                let open: Vec<_> = messages.into_iter().filter(|m| m.is_open()).map(|m| m.text).collect();
                panic!("the job does not finish; open questions: {open:?}");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        run.join().unwrap()
    }
    fn state(&self) -> State {
        self.eng.session(&self.id).state()
    }

    /// Wait until something is true. The log explains a failure.
    fn until(&self, what: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(40);
        while !what() {
            assert!(Instant::now() < end, "timed out: {:#?}", self.logged(""));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn logged(&self, text: &str) -> Vec<String> {
        self.eng.log.since(0).into_iter().map(|l| l.text).filter(|t| t.contains(text)).collect()
    }
    fn until_watching(&self) {
        self.until(|| !self.logged("Watching for changes in").is_empty());
    }

    /// Relative paths and contents of a root, without the service folder.
    fn tree(&self, root: usize) -> Vec<(String, Option<String>)> {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Option<String>)>) {
            for e in fs::read_dir(dir).unwrap().map(Result::unwrap) {
                let rel = e.path().strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                if rel == "_ONESYNC" {
                    continue;
                }
                if e.file_type().unwrap().is_dir() {
                    out.push((rel, None));
                    walk(base, &e.path(), out);
                } else {
                    out.push((rel, Some(String::from_utf8_lossy(&fs::read(e.path()).unwrap()).into())));
                }
            }
        }
        let base = self.path(root, "");
        let mut out = vec![];
        walk(&base, &base, &mut out);
        out.sort();
        out
    }

    fn assert_same(&self) {
        for i in 1..self.n {
            assert_eq!(self.tree(0), self.tree(i), "roots 0 and {i} differ");
        }
    }

    fn rows(&self, collection: &str) -> Vec<onesync_core::engine::Row> {
        let key = ViewKey { collection: collection.into(), ..Default::default() };
        self.eng.page(&self.id, &key, 0, 1000).rows
    }

    /// Old versions kept in a root, as path without the time folder.
    fn versions(&self, root: usize, why: &str) -> Vec<(String, String)> {
        let base = self.path(root, "_ONESYNC/Versioning").join(why);
        let mut out = vec![];
        for run in fs::read_dir(base).into_iter().flatten().map(Result::unwrap) {
            let mut stack = vec![run.path()];
            while let Some(p) = stack.pop() {
                if p.is_dir() {
                    stack.extend(fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                } else {
                    let rel = p.strip_prefix(run.path()).unwrap().to_string_lossy().replace('\\', "/");
                    out.push((rel, fs::read_to_string(&p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    /// Wait for a question the way the window does: messages are fetched again only after the
    /// revision has changed.
    fn wait_for_message(&self) -> onesync_core::session::Message {
        let end = Instant::now() + Duration::from_secs(10);
        let mut seen = 0;
        loop {
            if self.eng.status(&self.id).revision != seen {
                let o = self.eng.overview(&self.id);
                seen = o.revision;
                if let Some(m) = o.messages.into_iter().find(|m| m.is_open()) {
                    return m;
                }
            }
            assert!(Instant::now() < end, "no message appeared");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn the_log_tells_what_happened_to_every_file() {
    let r = Rig::new(|j| {
        j.name = "40.70".into();
        j.handling.deletion.manual = OnWarning::Ignore;
    });
    let full = |root: usize, rel: &str| r.path(root, "").join(rel).display().to_string();
    // Only the lines since the last call.
    let seen = std::cell::Cell::new(0);
    let news = || -> Vec<String> {
        let lines = r.eng.log.since(seen.get());
        seen.set(lines.last().map_or(seen.get(), |l| l.id));
        lines.into_iter().map(|l| l.text).collect()
    };
    let begin = |mut lines: Vec<String>| -> Vec<String> {
        assert_eq!(lines[0], "Analyzing started, job: \"40.70\"");
        // Both folders are read at the same time.
        let mut read: Vec<String> = lines.drain(1..3).collect();
        read.sort();
        let folder = |i| r.path(i, "").display().to_string().trim_end_matches(['/', '\\']).to_string();
        assert_eq!(read, [0, 1].map(|i| format!("Metadata parts obtained for \"{}\" device", folder(i))));
        assert_eq!(lines[1], "Analyzing finished, job: \"40.70\"");
        lines.split_off(2)
    };
    news();

    let sub = std::path::Path::new("sub").join("b.bak").display().to_string();
    r.put(0, "sub/b.bak", &"b".repeat(1234));
    assert!(r.sync());
    assert_eq!(begin(news()), [
        "Synchronizing started, job: \"40.70\"".to_string(),
        format!("File copied: \"{}\" to \"{}\"", full(0, &sub), full(1, &sub)),
        "Synchronizing finished, job: \"40.70\"".into(),
        "Summary: job \"40.70\"; Files processed: 1; Files copied: 1; Bytes processed: 1,234; Bytes copied: 1,234.".into(),
    ]);

    fs::remove_file(r.path(0, "sub/b.bak")).unwrap();
    r.put(0, "a.txt", "a");
    assert!(r.sync());
    let lines = begin(news());
    let sep = std::path::MAIN_SEPARATOR;
    let warning = "The file was deleted in one of synchronizing directories. Manual review is recommended.";
    assert!(lines.contains(&format!("Warning \"{warning}\" for \"{sep}{sub}\" has been ignored by warning-handling system")), "{lines:#?}");
    assert!(lines.contains(&format!("File or folder deleted: \"{}\"", full(1, &sub))), "{lines:#?}");
    assert!(!lines.iter().any(|l| l.contains("deleted") && l.contains(&full(0, &sub))), "it was gone there already: {lines:#?}");

    // Analysis alone says nothing about synchronizing.
    assert!(r.analyze());
    assert!(begin(news()).is_empty());
}

#[test]
fn the_way_of_copying_is_a_detail_and_told_once() {
    let r = Rig::new(|_| {});
    let both_ways = |name: &str| {
        r.put(0, &format!("{name}0.txt"), "x");
        r.put(1, &format!("{name}1.txt"), "y");
        assert!(r.sync());
        r.assert_same();
    };
    both_ways("a");
    assert_eq!(r.logged("File copied").len(), 2);
    assert!(r.logged("Files at the same time").is_empty(), "{:#?}", r.logged(""));

    // Both folders are on the same disk, so the two directions have the same description.
    r.eng.log.configure(&AppSettings { log_level: LogLevel::Verbose, ..Default::default() });
    both_ways("b");
    assert_eq!(r.logged("File copied").len(), 4);
    assert_eq!(r.logged("Files at the same time").len(), 1, "{:#?}", r.logged(""));
}

#[cfg(windows)]
#[test]
fn the_log_tells_which_copy_failed() {
    use std::os::windows::fs::OpenOptionsExt;
    let r = Rig::new(|j| j.name = "40.70".into());
    r.put(0, "used.rar", "x");
    let used = File::options().read(true).write(true).share_mode(0).open(r.path(0, "used.rar")).unwrap();
    assert!(!r.sync());
    let (from, to) = (r.path(0, "used.rar"), r.path(1, "used.rar"));
    let failed = r.logged(&format!("Error while copying \"{}\" to \"{}\", The file is in use", from.display(), to.display()));
    assert_eq!(failed.len(), 1, "{:#?}", r.logged(""));
    let end = r.logged("Files copied: 0;");
    assert!(end.len() == 1 && end[0].ends_with(" Result: Finished with 1 problem"), "{end:?}");
    assert!(r.logged("File copied").is_empty());

    drop(used);
    assert!(r.sync());
    assert_eq!(r.logged("File copied").len(), 1);
}

/// The list shows size and time of a copy as soon as it is there, without another analysis.
#[test]
fn copies_have_their_size_and_time_in_the_list() {
    let r = Rig::with(3, false, |_| {});
    r.put(0, "d/new.txt", "12345");
    r.put(0, "changed.txt", "old");
    r.put(0, "same.txt", "same");
    assert!(r.sync());
    r.put(1, "changed.txt", "much longer than before");
    r.put(0, "d/later.txt", "later");
    fs::remove_file(r.path(2, "same.txt")).unwrap();
    assert!(r.analyze());
    let row = |path: &str| r.rows("all").into_iter().find(|x| x.path == path).unwrap();
    let present = |path: &str| row(path).sides.iter().map(|s| s.present).collect::<Vec<_>>();
    assert_eq!(present("d/later.txt"), [true, false, false]);
    let before = r.eng.overview(&r.id);
    let targets = (row("d/later.txt").targets, row("changed.txt").targets);
    assert_eq!(targets, (vec![1, 2], vec![0, 2]));

    assert!(r.sync());
    for path in ["d/later.txt", "changed.txt"] {
        let x = row(path);
        let first = (x.sides[0].size, x.sides[0].time);
        assert_eq!(first.0, fs::metadata(r.path(2, path)).unwrap().len());
        assert!(first.1 > 0 && x.sides.iter().all(|s| s.present && (s.size, s.time) == first), "{path}: {:?}", x.sides);
    }
    // Where it was deleted, there is still nothing to show.
    assert_eq!(present("same.txt"), [true, true, false]);
    // What was done stays the same.
    let after = r.eng.overview(&r.id);
    assert_eq!((after.incoming, after.counts), (before.incoming, before.counts));
    assert_eq!((row("d/later.txt").targets, row("changed.txt").targets), targets);

    // The same after another analysis, and for a folder.
    assert!(r.analyze());
    assert!(r.rows("all").iter().all(|x| x.sides.iter().all(|s| s.present)));
    fs::create_dir(r.path(1, "empty")).unwrap();
    assert!(r.analyze());
    assert_eq!(present("empty"), [false, true, false]);
    assert!(r.sync());
    assert_eq!(present("empty"), [true, true, true]);
}

#[test]
fn two_way_life_cycle() {
    let r = Rig::new(|_| {});
    r.put(0, "a.txt", "a");
    r.put(0, "d/e/deep.txt", "deep");
    r.put(1, "b.txt", "b");
    fs::create_dir(r.path(1, "empty")).unwrap();
    assert!(r.sync());
    r.assert_same();
    assert_eq!(r.tree(0).len(), 6);
    let time = |i| fs::metadata(r.path(i, "a.txt")).unwrap().modified().unwrap();
    assert_eq!(time(0), time(1));

    // Nothing left to do.
    assert!(r.analyze());
    assert_eq!(r.rows("unchanged").len(), 6);
    assert!(r.eng.start(&r.id, Goal::Synchronize, true).is_err(), "not while the user is reviewing");
    r.eng.stop(&r.id);

    r.put(1, "a.txt", "a2");
    r.put(0, "b.txt", "b2");
    fs::remove_file(r.path(0, "d/e/deep.txt")).unwrap();
    fs::remove_dir(r.path(0, "d/e")).unwrap();
    fs::remove_dir(r.path(1, "empty")).unwrap();
    assert!(r.sync());
    r.assert_same();
    assert_eq!((r.get(0, "a.txt").as_deref(), r.get(1, "b.txt").as_deref()), (Some("a2"), Some("b2")));
    assert!(!r.path(1, "d/e").exists() && !r.path(0, "empty").exists() && r.path(1, "d").exists());
    // Replaced and deleted files are kept.
    assert_eq!(r.versions(0, "Modified"), [("a.txt".into(), "a".into())]);
    assert_eq!(r.versions(1, "Deleted"), [("d/e/deep.txt".into(), "deep".into())]);
}

/// When one copy thread cannot go on, the report names the reason and not just "Stopped".
#[test]
fn the_reason_is_reported_when_parallel_copying_ends_early() {
    let r = Rig::new(|j| j.rules.files = 16);
    for n in 0..60 {
        r.put(0, &format!("f{n}"), "x");
    }
    assert!(r.analyze());
    // The sync database refuses one record, as it would on a full disk.
    let db = rusqlite::Connection::open(r.tmp.path().join("data/state.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON state WHEN NEW.key = 'f20'
         BEGIN SELECT RAISE(ABORT, 'no room for the record'); END",
    )
    .unwrap();
    assert!(!r.sync());
    assert_eq!(r.state(), State::Failed);
    let last = r.eng.history(None).unwrap().remove(0);
    assert!(last.summary.to_string().contains("no room for the record"), "{}", last.summary);
    // Whatever was copied but not recorded is recognized as equal afterwards.
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    assert!(r.sync());
    r.assert_same();
    assert!(r.versions(1, "Modified").is_empty(), "nothing was copied over an equal file");
}

/// After a crash or a power failure, unfinished copies must not stay in the user's folders.
#[test]
fn unfinished_copies_of_an_earlier_run_are_removed() {
    use onesync_core::storage::temp_name;
    let r = Rig::new(|_| {});
    r.put(0, "sub/a.txt", "a");
    assert!(r.sync());
    let own = ["".to_string(), "sub/".to_string()].map(|d| d + &temp_name(&r.id));
    // Perhaps another computer is just finishing this one. It already looks as old as its
    // original.
    let other = format!("sub/{}", temp_name("some other job"));
    for name in own.iter().chain([&other]) {
        r.put(1, name, "half a file");
    }
    assert!(r.analyze());
    assert!(own.iter().all(|n| r.path(1, n).exists()), "analysis must not change anything");
    assert_eq!(r.rows("all").len(), 2, "unfinished copies are not listed");
    assert!(r.sync());
    assert!(!own.iter().any(|n| r.path(1, n).exists()));
    assert!(r.path(1, &other).exists());
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        let long_ago = SystemTime::now() - Duration::from_secs(2 * 86_400);
        let f = File::options().write(true).open(r.path(1, &other)).unwrap();
        f.set_times(fs::FileTimes::new().set_created(long_ago)).unwrap();
        drop(f);
        assert!(r.sync());
        assert!(!r.path(1, &other).exists());
        r.assert_same();
    }
}

#[test]
fn a_problem_is_reported_once() {
    for reaction in [OnError::Stop, OnError::Skip] {
        let r = Rig::new(|j| {
            j.source = Some(0);
            j.handling.other_error.manual = reaction;
        });
        fs::remove_dir(r.path(0, "")).unwrap();
        assert!(!r.sync());
        let texts: Vec<_> = r.eng.overview(&r.id).messages.into_iter().map(|m| m.text.to_string()).collect();
        assert!(texts.len() == 1 && texts[0].contains("source folder"), "{texts:?}");
        assert_eq!(r.eng.history(None).unwrap().len(), 1);
    }
}

#[test]
fn a_job_named_twice_runs_once() {
    let r = Rig::new(|_| {});
    let names = ["Test".to_string(), r.id.clone(), "TEST".to_string()];
    assert_eq!(r.eng.find_jobs(&names).unwrap().len(), 1);
    assert!(r.eng.find_jobs(&["Nope".to_string()]).is_err());
}

#[test]
fn analysis_changes_nothing() {
    let r = Rig::new(|_| {});
    r.put(0, "a.txt", "a");
    r.put(1, "b/c.txt", "c");
    let before = (r.tree(0), r.tree(1));
    assert!(r.analyze());
    assert_eq!((r.tree(0), r.tree(1)), before);
    assert!(!r.path(0, "_ONESYNC").exists() && !r.path(1, "_ONESYNC").exists());
    assert_eq!(r.state(), State::Analyzed);
}

#[test]
fn three_folders() {
    let r = Rig::with(3, false, |_| {});
    r.put(0, "a", "1");
    r.put(1, "b", "1");
    r.put(2, "c", "1");
    assert!(r.sync());
    r.assert_same();
    r.put(2, "a", "22");
    fs::remove_file(r.path(1, "b")).unwrap();
    assert!(r.sync());
    r.assert_same();
    assert_eq!(r.tree(0), [("a".into(), Some("22".into())), ("c".into(), Some("1".into()))]);
}

#[test]
fn one_way_mirror_and_backup() {
    let r = Rig::new(|j| {
        j.source = Some(0);
        j.propagate_deletions = false;
    });
    r.put(0, "a", "1");
    r.put(0, "b", "1");
    r.put(1, "extra", "mine");
    assert!(r.sync());
    assert!(r.get(0, "extra").is_none());
    fs::remove_file(r.path(0, "a")).unwrap();
    r.put(1, "b", "changed at the destination");
    assert!(r.sync());
    assert_eq!(r.get(1, "a").as_deref(), Some("1"), "deletions are off");
    assert_eq!(r.get(1, "b").as_deref(), Some("1"));
    assert_eq!(r.versions(1, "Modified")[0].1, "changed at the destination");
    r.edit(|j| j.propagate_deletions = true);
    assert!(r.sync());
    assert!(r.get(1, "a").is_none());
    assert_eq!(r.get(1, "extra").as_deref(), Some("mine"), "never synchronized, never deleted");
}

#[test]
fn conflict_keeps_the_loser() {
    let r = Rig::new(|_| {});
    r.put(0, "f", "base");
    assert!(r.sync());
    r.put(0, "f", "left edit");
    r.put(1, "f", "right edit, later");
    assert!(r.sync());
    r.assert_same();
    assert_eq!(r.get(0, "f").as_deref(), Some("right edit, later"));
    assert_eq!(r.versions(0, "Modified"), [("f".into(), "left edit".into())]);
}

#[test]
fn questionable_files_wait_for_an_answer() {
    let r = Rig::new(|j| j.handling.questionable.manual = OnWarning::Alert);
    r.put(0, "f", "one");
    r.put(1, "f", "two!");
    r.put(0, "g", "new");
    assert!(r.analyze());
    let m = r.wait_for_message();
    assert!(r.eng.start(&r.id, Goal::Synchronize, false).is_err(), "blocked until answered");
    r.eng.answer(&r.id, m.id, Choice::Exclude, false).unwrap();
    assert!(r.sync());
    assert_eq!((r.get(0, "f").as_deref(), r.get(1, "f").as_deref()), (Some("one"), Some("two!")));
    assert_eq!(r.get(1, "g").as_deref(), Some("new"));
}

#[test]
fn an_answered_question_goes_away() {
    let r = Rig::new(|j| j.handling.questionable.manual = OnWarning::Alert);
    r.put(0, "f", "one");
    r.put(1, "f", "two!");
    assert!(r.analyze());
    let m = r.wait_for_message();
    let before = r.eng.status(&r.id).revision;
    r.eng.answer(&r.id, m.id, Choice::Proceed, false).unwrap();
    assert_ne!(r.eng.status(&r.id).revision, before, "the window has to fetch the messages again");
    assert!(!r.eng.overview(&r.id).messages.iter().any(|m| m.is_open()));
    // A double click is harmless. A different answer comes too late.
    r.eng.answer(&r.id, m.id, Choice::Proceed, false).unwrap();
    assert!(r.eng.answer(&r.id, m.id, Choice::Exclude, false).is_err());
    assert!(r.sync());
    r.assert_same();
}
#[test]
fn a_conflict_can_be_settled_while_the_job_waits() {
    let r = Rig::new(|j| j.handling.questionable.manual = OnWarning::Alert);
    r.put(0, "f", "left");
    r.put(1, "f", "right, newer");
    // Synchronize directly, without a separate analysis.
    let run = r.eng.start(&r.id, Goal::Synchronize, false).unwrap();
    let m = r.wait_for_message();
    while r.state() != State::Waiting {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(r.eng.start(&r.id, Goal::Synchronize, false).is_err(), "still in progress");
    r.eng.choose(&r.id, &[r.rows("questionable")[0].index], Action::CopyFrom(0)).unwrap();
    r.eng.answer(&r.id, m.id, Choice::Proceed, false).unwrap();
    assert!(run.join().unwrap());
    assert_eq!((r.get(0, "f").as_deref(), r.get(1, "f").as_deref()), (Some("left"), Some("left")));
}

#[test]
fn nothing_is_guessed_when_two_edits_are_equally_recent() {
    let r = Rig::new(|j| j.handling.questionable.manual = OnWarning::Alert);
    r.put(0, "f", "base");
    assert!(r.sync());
    r.put(0, "f", "left edit");
    r.put(1, "f", "right edit!");
    let time = fs::metadata(r.path(0, "f")).unwrap().modified().unwrap();
    File::options().write(true).open(r.path(1, "f")).unwrap().set_modified(time + Duration::from_secs(1)).unwrap();
    assert!(r.analyze());
    let m = r.wait_for_message();
    let text = m.text.to_string();
    assert!(text.contains("not clear") && !text.contains("newest"), "{text}");
    r.eng.answer(&r.id, m.id, Choice::Proceed, false).unwrap();
    assert!(r.sync());
    assert_eq!((r.get(0, "f").as_deref(), r.get(1, "f").as_deref()), (Some("left edit"), Some("right edit!")));
    assert_eq!(r.eng.overview(&r.id).undecided, 1);
    assert_eq!(r.eng.history(None).unwrap()[0].summary.to_string(), "Finished; 1 conflict left unresolved");
}

#[test]
fn stopping_leaves_no_open_questions() {
    let r = Rig::new(|j| j.handling.questionable.manual = OnWarning::Alert);
    r.put(0, "f", "one");
    r.put(1, "f", "two!");
    for button in [true, false] {
        let run = r.eng.start(&r.id, Goal::Synchronize, false).unwrap();
        let m = r.wait_for_message();
        if button {
            r.eng.stop(&r.id);
        } else {
            r.eng.answer(&r.id, m.id, Choice::Stop, false).unwrap();
        }
        assert!(!run.join().unwrap());
        assert_eq!((r.state(), r.eng.status(&r.id).open_messages), (State::Idle, 0));
        assert!(r.eng.answer(&r.id, m.id, Choice::Proceed, false).is_err());
        assert_eq!((r.get(0, "f").as_deref(), r.get(1, "f").as_deref()), (Some("one"), Some("two!")));
    }
    // After an analysis, "stop" discards the plan.
    assert!(r.analyze());
    r.eng.answer(&r.id, r.wait_for_message().id, Choice::Stop, false).unwrap();
    assert_eq!((r.state(), r.rows("all").len()), (State::Idle, 0));
}

#[test]
fn user_overrides_are_carried_out() {
    let r = Rig::new(|_| {});
    r.put(0, "keep-left", "left");
    r.put(1, "keep-left", "right, newer");
    r.put(0, "ignore", "x");
    r.put(0, "drop/one", "x");
    r.put(0, "drop/two", "x");
    assert!(r.analyze());
    let find = |p: &str| r.rows("all").iter().find(|x| x.path == p).unwrap().index;
    r.eng.choose(&r.id, &[find("keep-left")], Action::CopyFrom(0)).unwrap();
    r.eng.choose(&r.id, &[find("ignore")], Action::Nothing).unwrap();
    // Choosing for a folder includes its contents.
    assert_eq!(r.eng.choose(&r.id, &[find("drop")], Action::DeleteAll).unwrap(), 0);
    assert_eq!(r.rows("overridden").len(), 5);
    // The other folder has no such file. That must not be understood as "delete it".
    assert_eq!(r.eng.choose(&r.id, &[find("ignore")], Action::CopyFrom(1)).unwrap(), 1);
    assert!(r.sync());
    assert_eq!(r.get(1, "keep-left").as_deref(), Some("left"));
    assert!(r.get(1, "ignore").is_none() && r.get(0, "ignore").is_some());
    assert!(!r.path(0, "drop").exists());
    assert_eq!(r.versions(0, "Deleted").len(), 2);
}

#[test]
fn a_missing_folder_is_never_a_mass_deletion() {
    let r = Rig::new(|_| {});
    r.put(0, "a", "1");
    r.put(0, "b", "1");
    assert!(r.sync());
    fs::rename(r.path(0, ""), r.tmp.path().join("unplugged")).unwrap();
    assert!(!r.sync());
    assert_eq!(r.state(), State::Failed);
    assert_eq!(r.tree(1).len(), 2);
    assert!(!r.path(0, "").exists(), "not created again either");
}

#[test]
fn an_emptied_folder_stops_automatic_runs() {
    let r = Rig::new(|_| {});
    r.put(0, "a", "1");
    r.put(0, "b", "1");
    assert!(r.sync());
    fs::remove_file(r.path(0, "a")).unwrap();
    fs::remove_file(r.path(0, "b")).unwrap();
    assert!(!r.sync_auto());
    assert_eq!(r.tree(1).len(), 2);
    // By hand the user may confirm it.
    assert!(r.analyze());
    let m = r.wait_for_message();
    r.eng.answer(&r.id, m.id, Choice::Proceed, false).unwrap();
    assert!(r.sync());
    assert!(r.tree(1).is_empty());
    assert_eq!(r.versions(1, "Deleted").len(), 2);
}

#[test]
fn changes_after_analysis_are_respected() {
    let r = Rig::new(|_| {});
    for f in ["source", "target", "deleted", "arrives"] {
        r.put(0, f, "v1");
    }
    fs::remove_file(r.path(0, "arrives")).unwrap();
    assert!(r.sync());
    r.put(0, "source", "v2");
    r.put(0, "target", "v2");
    fs::remove_file(r.path(0, "deleted")).unwrap();
    r.put(0, "arrives", "from left");
    assert!(r.analyze());
    r.put(0, "source", "v3 after analysis");
    r.put(1, "target", "edited after analysis");
    r.put(1, "deleted", "edited after analysis");
    r.put(1, "arrives", "appeared after analysis");
    assert!(!r.sync(), "problems are reported");
    assert_eq!(r.rows("failed").len(), 4);
    assert_eq!(r.get(1, "source").as_deref(), Some("v1"));
    assert_eq!(r.get(1, "target").as_deref(), Some("edited after analysis"));
    assert_eq!(r.get(1, "deleted").as_deref(), Some("edited after analysis"));
    assert_eq!(r.get(1, "arrives").as_deref(), Some("appeared after analysis"));
    // The next run sees the true situation and settles it.
    assert!(r.sync());
    r.assert_same();
    assert_eq!(r.get(0, "deleted").as_deref(), Some("edited after analysis"));
}

/// Safety rule: folders are removed only when they are empty.
#[test]
fn a_folder_that_received_a_file_after_analysis_is_kept() {
    let r = Rig::new(|_| {});
    for f in ["1", "2", "3", "4", "folder/old"] {
        r.put(0, f, "x");
    }
    assert!(r.sync());
    fs::remove_dir_all(r.path(0, "folder")).unwrap();
    assert!(r.analyze());
    r.put(1, "folder/arrived", "after analysis");
    r.sync();
    assert_eq!(r.get(1, "folder/arrived").as_deref(), Some("after analysis"));
    assert!(r.get(1, "folder/old").is_none(), "the rest was deleted as planned");
    assert!(r.sync());
    r.assert_same();
    assert_eq!(r.get(0, "folder/arrived").as_deref(), Some("after analysis"));
}

#[test]
fn stopping_a_large_copy_leaves_the_old_file() {
    let r = Rig::new(|_| {});
    r.put(0, "big", "old");
    assert!(r.sync());
    let f = File::create(r.path(0, "big")).unwrap();
    f.set_len(6 << 30).unwrap();
    drop(f);
    let run = r.eng.start(&r.id, Goal::Synchronize, false).unwrap();
    let ctl = loop {
        let c = r.eng.session(&r.id).control();
        if c.bytes.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            break c;
        }
        assert!(!run.is_finished(), "finished before it could be stopped");
        std::thread::yield_now();
    };
    r.eng.pause(&r.id, true);
    std::thread::sleep(Duration::from_millis(300));
    let at = ctl.bytes.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(at, ctl.bytes.load(std::sync::atomic::Ordering::Relaxed), "paused");
    r.eng.stop(&r.id);
    assert!(!run.join().unwrap());
    assert_eq!(r.tree(1), [("big".into(), Some("old".into()))], "no partial file, no leftovers");
    // A truncated source afterwards synchronizes normally.
    r.put(0, "big", "new");
    assert!(r.sync());
    assert_eq!(r.get(1, "big").as_deref(), Some("new"));
}

/// Safety rule: an old version in another folder is complete, or it is not there.
#[test]
fn stopping_while_an_old_version_is_saved_elsewhere() {
    let other = tempfile::tempdir().unwrap();
    let r = Rig::new(|j| {
        j.versioning.modified.keep = KeepIn::Custom;
        j.versioning.modified.folder = other.path().to_string_lossy().into();
    });
    // Equal size and time: the first synchronization has nothing to copy.
    let time = SystemTime::now() - Duration::from_secs(3600);
    for root in [0, 1] {
        let f = File::create(r.path(root, "big")).unwrap();
        f.set_len(4 << 30).unwrap();
        f.set_modified(time).unwrap();
    }
    assert!(r.sync());
    r.put(0, "big", "new");
    let run = r.eng.start(&r.id, Goal::Synchronize, false).unwrap();
    let saved = |suffix: &str| {
        let (mut found, mut stack) = (0, vec![other.path().to_path_buf()]);
        while let Some(dir) = stack.pop() {
            for p in fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    stack.push(p);
                } else if p.to_string_lossy().ends_with(suffix) {
                    found += 1;
                }
            }
        }
        found
    };
    while saved(".onesync-tmp") == 0 {
        assert!(!run.is_finished(), "finished before it could be stopped");
        std::thread::sleep(Duration::from_millis(2));
    }
    r.eng.stop(&r.id);
    assert!(!run.join().unwrap());
    assert_eq!(saved("big"), 0, "half a version looks like a good one");
    assert_eq!(saved(".onesync-tmp"), 0, "leftovers");
    assert_eq!(fs::metadata(r.path(1, "big")).unwrap().len(), 4 << 30, "the old file is still in place");
}

#[test]
fn filters_protect_both_sides() {
    let r = Rig::new(|_| {});
    r.put(0, "a.txt", "1");
    r.put(0, "a.tmp", "1");
    r.put(0, "cache/x", "1");
    assert!(r.sync());
    r.edit(|j| {
        j.exclude = vec![Filter::new("*.tmp", ApplyTo::Files), Filter::new("cache", ApplyTo::Folders)];
    });
    fs::remove_file(r.path(0, "a.tmp")).unwrap();
    fs::remove_dir_all(r.path(0, "cache")).unwrap();
    r.put(0, "b.tmp", "1");
    assert!(r.sync());
    assert!(r.get(1, "a.tmp").is_some() && r.get(1, "cache/x").is_some(), "excluded items are not deleted");
    assert!(r.get(1, "b.tmp").is_none());
    r.edit(|j| {
        j.exclude.clear();
        j.include = vec![Filter::new("*.doc", ApplyTo::FilesInSubfolders)];
    });
    r.put(0, "p/q/r.doc", "doc");
    r.put(0, "p/q/r.xls", "xls");
    assert!(r.sync());
    assert_eq!(r.get(1, "p/q/r.doc").as_deref(), Some("doc"));
    assert!(r.get(1, "p/q/r.xls").is_none());
}

/// Scanning, the plan, the list and the copying follow the same rules, and the list says which
/// filter was the reason.
#[test]
fn filters_are_applied_and_explained_in_every_step() {
    let r = Rig::new(|j| {
        j.include = vec![Filter::new("Photos", ApplyTo::Folders), Filter::new(r"\Docs\*.txt", ApplyTo::Files)];
        j.exclude = vec![Filter::new("*.tmp", ApplyTo::Files), Filter::new(r"\Photos\private", ApplyTo::Folders)];
    });
    let taken = ["Photos/a.jpg", "Photos/2026/b.jpg", "x/Photos/c.jpg", "Docs/d.txt"];
    let left = [
        ("Photos/a.tmp", "Left out by the exclusion filter *.tmp"),
        ("Photos/private/s.jpg", r"Left out by the exclusion filter \Photos\private"),
        ("Docs/e.doc", "Left out because no inclusion filter covers it"),
        ("Docs/deep/f.txt", "Left out because no inclusion filter covers it"),
        ("g.txt", "Left out because no inclusion filter covers it"),
    ];
    for p in taken.iter().chain(left.iter().map(|(p, _)| p)) {
        r.put(0, p, "1");
    }
    assert!(r.analyze());
    let excluded = r.rows("excluded");
    for (path, why) in left {
        // A folder that is left out stands for its content.
        let row = excluded.iter().find(|x| x.path == path || path.starts_with(&format!("{}/", x.path)));
        assert_eq!(row.unwrap().note.as_ref().unwrap().to_string(), why, "{path}");
    }
    let new: Vec<String> = r.rows("new").into_iter().filter(|x| !x.folder).map(|x| x.path).collect();
    assert_eq!(new.len(), taken.len(), "{new:?}");
    assert!(r.sync());
    for p in taken {
        assert!(r.get(1, p).is_some(), "{p}");
    }
    let copied: Vec<_> = r.tree(1).into_iter().filter(|(_, content)| content.is_some()).collect();
    assert_eq!(copied.len(), taken.len(), "{copied:?}");
    // The check in the options says the same about each of them.
    let job = r.eng.job(&r.id).unwrap();
    for (path, verdict) in taken.iter().map(|p| (*p, Verdict::In)).chain(left.map(|(p, _)| (p, Verdict::Out))) {
        let full = r.path(0, path).to_string_lossy().into_owned();
        let folders = [r.path(0, "").to_string_lossy().into_owned()];
        let t = try_path(&job.include, &job.exclude, &folders, &full, Kind::File).unwrap();
        assert_eq!(t.verdict, verdict, "{path}: {}", t.why);
    }
}

#[test]
fn unusable_filters_are_refused_unless_they_are_old() {
    let r = Rig::new(|_| {});
    let bad = Filter::new(r"C:\x\*.tmp", ApplyTo::Files);
    let mut job = r.eng.job(&r.id).unwrap();
    job.exclude.push(bad.clone());
    let why = r.eng.save_job(job.clone()).unwrap_err().to_string();
    assert!(why.contains(r"C:\x\*.tmp") && why.contains("without drive"), "{why}");
    assert!(r.eng.job(&r.id).unwrap().exclude.is_empty());
    // One that an earlier version accepted must not keep the job from being saved.
    let mut p = r.eng.profile();
    p.jobs[0].exclude.push(bad);
    r.eng.update(|now| { *now = p; Ok(()) }).unwrap();
    job.name = "Renamed".into();
    r.eng.save_job(job).unwrap();
}

#[test]
fn never_synchronize_from_the_list() {
    let r = Rig::new(|_| {});
    r.put(0, "x/y/a.log", "1");
    r.put(0, "x/y/b.txt", "1");
    assert!(r.analyze());
    let i = r.rows("all").iter().find(|x| x.path == "x/y/a.log").unwrap().index;
    let f = r.eng.never_sync(&r.id, i, NeverSync::Extension).unwrap();
    assert_eq!((f.pattern.as_str(), f.apply_to), ("*.log", ApplyTo::Files));
    assert_eq!(r.eng.never_sync(&r.id, i, NeverSync::Folder).unwrap().pattern, r"\x\y");
    assert!(r.sync() && r.analyze());
    assert!(r.rows("excluded").iter().any(|x| x.path == "x/y"));
}

#[test]
fn overlapping_and_incomplete_jobs_are_refused() {
    let r = Rig::new(|_| {});
    let sub = r.path(0, "sub");
    fs::create_dir(&sub).unwrap();
    r.edit(|j| j.roots[1].location = folder(&sub));
    assert!(!r.sync());
    r.edit(|j| j.roots[1].location = j.roots[0].location.clone());
    assert!(!r.sync());
    r.edit(|j| j.roots[1].location = Location::default());
    assert!(!r.sync());
    r.edit(|j| j.roots[1].location = folder(Path::new("relative")));
    assert!(!r.sync());
    let inside = r.path(0, "old");
    r.edit(|j| {
        j.roots[1].location = folder(&r.tmp.path().join("fresh"));
        j.versioning.deleted = VersionPolicy { keep: KeepIn::Custom, folder: inside.to_string_lossy().into(), ..Default::default() };
    });
    assert!(!r.sync());
    r.edit(|j| j.versioning = Versioning::default());
    r.put(0, "f", "1");
    assert!(r.sync(), "a new destination is created");
    assert!(r.tmp.path().join("fresh/f").exists());
}

#[test]
fn changing_a_path_starts_over_without_deleting() {
    let r = Rig::new(|_| {});
    r.put(0, "a", "1");
    assert!(r.sync());
    let other = r.tmp.path().join("other");
    fs::create_dir(&other).unwrap();
    r.edit(|j| j.roots[1].location = folder(&other));
    assert!(r.sync());
    assert!(other.join("a").exists() && r.get(0, "a").is_some());
}

#[test]
fn case_only_differences_are_one_file() {
    let r = Rig::new(|_| {});
    r.put(0, "Dir/File.txt", "1");
    assert!(r.sync());
    fs::rename(r.path(1, "Dir"), r.path(1, "DIR")).unwrap();
    r.put(0, "Dir/File.txt", "22");
    r.put(0, "Dir/Second.txt", "2");
    assert!(r.sync());
    if cfg!(windows) {
        assert_eq!(r.tree(1).len(), 3);
        assert_eq!(r.get(1, "DIR/File.txt").as_deref(), Some("22"));
    }
}

#[test]
fn verified_copies_unicode_and_long_paths() {
    let r = Rig::new(|j| j.rules.verify = true);
    let long = (0..12).map(|i| format!("a rather long folder name {i:03}")).collect::<Vec<_>>().join("/");
    let base = PathBuf::from(format!(r"\\?\{}", r.path(0, "").display().to_string().trim_end_matches('\\')));
    let deep = if cfg!(windows) { base.join(long.replace('/', "\\")) } else { r.path(0, &long) };
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("ファイル – ñ.txt"), "x").unwrap();
    r.put(0, "zero", "");
    assert!(r.sync());
    assert!(r.analyze());
    assert_eq!(r.rows("unchanged").len(), 14);
}

#[test]
fn many_small_files_in_parallel() {
    let r = Rig::new(|j| j.rules.files = 8);
    for i in 0..600 {
        r.put(i % 2, &format!("d{}/f{i}", i % 7), &format!("content {i}"));
    }
    assert!(r.sync());
    r.assert_same();
    let s = r.eng.status(&r.id);
    assert_eq!((s.files_done, s.files_total, s.bytes_done == s.bytes_total), (600, 600, true));
}

#[test]
fn views_sort_find_and_count() {
    let r = Rig::new(|_| {});
    r.put(0, "a.txt", "333");
    r.put(0, "b.TXT", "1");
    r.put(0, "c.doc", "22");
    assert!(r.analyze());
    let names = |collection: &str, find: &str, sort: &str, descending| {
        let k = ViewKey { collection: collection.into(), find: find.into(), sort: sort.into(), descending };
        r.eng.page(&r.id, &k, 0, 10).rows.into_iter().map(|x| x.path).collect::<Vec<_>>()
    };
    assert_eq!(names("all", "", "size", false), ["b.TXT", "c.doc", "a.txt"]);
    assert_eq!(names("new", "", "name", true), ["c.doc", "b.TXT", "a.txt"]);
    assert_eq!(names("all", "*.txt", "", false), ["a.txt", "b.TXT"]);
    assert_eq!(names("all", ".DO", "", false), ["c.doc"]);
    let o = r.eng.overview(&r.id);
    assert_eq!((o.counts["new"], o.incoming), (3, vec![0, 6]));
}

#[test]
fn custom_actions_run_with_their_variables() {
    let r = Rig::new(|_| {});
    let log = r.tmp.path().join("actions.txt");
    let echo = |what: &str| format!("%wait% echo {what}>> \"{}\"", log.display());
    r.edit(|j| {
        j.actions = CustomActions { before: echo("before %js%"), after: echo("after %icn% %errs%"), on_error: echo("error") }
    });
    r.put(0, "a", "1");
    assert!(r.sync());
    let text = fs::read_to_string(&log).unwrap();
    assert_eq!(text.lines().map(str::trim).collect::<Vec<_>>(), ["before Test", "after 1 No error"]);
}

#[test]
fn history_and_statistics() {
    let r = Rig::new(|_| {});
    r.put(0, "a", "12345");
    assert!(r.sync() && r.sync());
    let h = r.eng.history(None).unwrap();
    assert_eq!((h.len(), h[1].files_copied, h[1].bytes_copied, h[0].files_copied), (2, 1, 5, 0));
    assert_eq!(r.eng.statistics().unwrap()[0].1.runs, 2);
    assert!(r.eng.status(&r.id).last_success.is_some());
}

#[test]
fn headless_runs_never_wait_for_a_person() {
    let r = Rig::with(2, true, |j| j.handling.questionable.manual = OnWarning::Alert);
    r.put(0, "f", "one");
    r.put(1, "f", "two!");
    assert!(!r.sync());
    assert_eq!(r.get(0, "f").as_deref(), Some("one"));
}

#[test]
fn file_changes_and_program_start_trigger_jobs() {
    use onesync_core::schedule::Scheduler;
    let r = Rig::new(|j| {
        j.automation.on_change_min = Some(0);
        j.automation.on_start = true;
    });
    r.put(0, "first", "1");
    let s = Scheduler::start(r.eng.clone(), false);
    r.until_watching();
    r.until(|| r.get(1, "first").is_some() && !r.eng.any_active());
    std::thread::sleep(Duration::from_millis(2500));
    let runs = r.eng.history(None).unwrap().len();
    r.put(1, "sub/second", "2");
    r.until(|| r.get(0, "sub/second").as_deref() == Some("2"));
    // Its own writes must not keep the job running for ever.
    std::thread::sleep(Duration::from_secs(5));
    let after = r.eng.history(None).unwrap().len();
    assert!(after - runs <= 3, "{} runs for one change", after - runs);
    drop(s);
    r.put(0, "third", "3");
    std::thread::sleep(Duration::from_secs(2));
    assert!(r.get(1, "third").is_none(), "stopped");
}

/// The folder of a new job is often created only by its first synchronization. Later, a drive
/// or share can be away for a while.
#[test]
fn changes_are_noticed_while_another_folder_is_missing() {
    change_while_a_folder_is_missing(None);
}
#[test]
fn changes_are_noticed_while_the_destination_is_missing() {
    change_while_a_folder_is_missing(Some(0));
}
fn change_while_a_folder_is_missing(source: Option<usize>) {
    use onesync_core::schedule::Scheduler;
    let r = Rig::new(|j| {
        j.automation.on_change_min = Some(0);
        j.source = source;
    });
    let runs = || r.eng.history(None).unwrap().len();
    fs::remove_dir(r.path(1, "")).unwrap();
    let _s = Scheduler::start(r.eng.clone(), false);
    r.until_watching();
    r.put(0, "first", "1");
    r.until(|| r.get(1, "first").is_some());
    // The new folder is watched too if changes there matter. It is complete, so there is no
    // reason for a second run.
    let watching = if source.is_none() { 2 } else { 1 };
    r.until(|| r.logged("Watching for changes in").len() == watching && !r.eng.any_active());
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(runs(), 1, "{:#?}", r.logged(""));

    // Now it is known, so its absence means that it is away.
    let away = r.tmp.path().join("away");
    r.until(|| fs::rename(r.path(1, ""), &away).is_ok());
    r.put(0, "second", "2");
    r.until(|| r.logged("waits until this folder is available again").len() == 1);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(runs(), 1, "no failing runs meanwhile");
    assert!(!r.path(1, "").exists(), "not created anew");
    fs::rename(&away, r.path(1, "")).unwrap();
    r.until(|| r.get(1, "second").is_some());
}
/// Safety rule: what is copied is one state of the file, never a mixture of two.
#[test]
fn a_file_that_changes_during_its_copy_is_not_used() {
    use std::sync::atomic::Ordering::Relaxed;
    let r = Rig::new(|_| {});
    r.put(0, "big", "old");
    assert!(r.sync());
    // Another program has the file open and writes to it.
    let mut other = File::create(r.path(0, "big")).unwrap();
    other.set_len(4 << 30).unwrap();
    let run = r.eng.start(&r.id, Goal::Synchronize, false).unwrap();
    while r.eng.session(&r.id).control().bytes.load(Relaxed) == 0 {
        assert!(!run.is_finished(), "finished too early");
        std::thread::yield_now();
    }
    r.eng.pause(&r.id, true);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!run.is_finished(), "finished too early");
    other.write_all(b"changed").unwrap();
    drop(other);
    r.eng.pause(&r.id, false);
    assert!(!r.finish(run));
    assert_eq!(r.tree(1), [("big".into(), Some("old".into()))]);
    let text = r.eng.overview(&r.id).messages.pop().unwrap().text.to_string();
    assert!(text.contains("Changed since analysis"), "{text}");
    r.put(0, "big", "new");
    assert!(r.sync());
    assert_eq!(r.get(1, "big").as_deref(), Some("new"));
}

#[cfg(windows)]
mod windows {
    use super::*;
    use onesync_core::plan::Progress;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn locked_files_are_retried_then_skipped() {
        let r = Rig::new(|j| {
            j.handling.other_error.auto = OnError::AutoRetry;
            j.handling.retry_count = 2;
        });
        r.put(0, "locked", "1");
        r.put(0, "free", "1");
        let lock = File::options().read(true).share_mode(0).open(r.path(0, "locked")).unwrap();
        assert!(!r.sync_auto());
        assert!(r.get(1, "locked").is_none() && r.get(1, "free").is_some());
        assert!(r.rows("failed")[0].note.as_ref().unwrap().to_string().contains("in use"));
        drop(lock);
        assert!(r.sync_auto());
        r.assert_same();
    }

    #[test]
    fn an_error_can_be_answered_with_retry() {
        let r = Rig::new(|j| j.handling.other_error.manual = OnError::Alert);
        r.put(0, "locked", "1");
        let lock = File::options().read(true).share_mode(0).open(r.path(0, "locked")).unwrap();
        let run = r.eng.start(&r.id, Goal::Synchronize, false).unwrap();
        let m = r.wait_for_message();
        drop(lock);
        r.eng.answer(&r.id, m.id, Choice::Retry, false).unwrap();
        assert!(run.join().unwrap());
        assert_eq!(r.rows("all")[0].progress, Progress::Done);
        r.assert_same();
    }

    #[test]
    fn a_locked_destination_keeps_its_version_and_leaves_no_debris() {
        let r = Rig::new(|_| {});
        r.put(0, "f", "v1");
        assert!(r.sync());
        r.put(0, "f", "v2");
        let lock = File::options().read(true).share_mode(1).open(r.path(1, "f")).unwrap();
        assert!(!r.sync());
        drop(lock);
        assert_eq!(r.tree(1), [("f".into(), Some("v1".into()))]);
        assert!(r.sync());
        assert_eq!(r.get(1, "f").as_deref(), Some("v2"));
    }

    #[test]
    fn unreadable_folder_is_not_a_deletion() {
        let r = Rig::new(|_| {});
        r.put(0, "secret/a", "1");
        r.put(0, "open", "1");
        assert!(r.sync());
        let dir = r.path(0, "secret");
        let acl = |args: &[&str]| {
            assert!(std::process::Command::new("icacls").arg(&dir).args(args).output().unwrap().status.success());
        };
        // Everyone (S-1-1-0): deny listing the folder.
        acl(&["/deny", "*S-1-1-0:(RD)"]);
        let ok = r.sync();
        acl(&["/remove:d", "*S-1-1-0"]);
        assert!(ok);
        assert_eq!(r.get(1, "secret/a").as_deref(), Some("1"));
        assert_eq!(r.get(0, "secret/a").as_deref(), Some("1"));
    }

    #[test]
    fn junctions_are_not_followed() {
        let r = Rig::new(|_| {});
        let outside = r.tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), "x").unwrap();
        let link = r.path(0, "link");
        let out = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
        assert!(out.status.success());
        r.put(0, "a", "1");
        assert!(r.sync());
        assert_eq!(r.tree(1), [("a".into(), Some("1".into()))]);
        assert_eq!(r.rows("excluded").len(), 1);
        assert!(outside.join("precious").exists());
        fs::remove_dir(&link).unwrap();
    }

    /// Only looks at, and afterwards removes, what this test put into the Recycle Bin.
    #[test]
    fn deleted_files_go_to_the_recycle_bin_when_chosen() {
        use trash::os_limited::{list, purge_all};
        let r = Rig::new(|j| j.versioning.deleted.keep = KeepIn::RecycleBin);
        r.put(0, "sub/old.txt", "1");
        r.put(0, "stays.txt", "2");
        assert!(r.sync());
        fs::remove_file(r.path(0, "sub/old.txt")).unwrap();
        assert!(r.sync());
        assert!(!r.path(1, "sub/old.txt").exists());
        let place = r.tmp.path().file_name().unwrap().to_string_lossy().into_owned();
        let mine: Vec<_> =
            list().unwrap().into_iter().filter(|i| i.original_parent.to_string_lossy().contains(&place)).collect();
        let found: Vec<_> = mine.iter().map(|i| i.name.to_string_lossy().into_owned()).collect();
        purge_all(mine).unwrap();
        assert_eq!(found, ["old.txt"]);
        assert!(r.versions(1, "Deleted").is_empty(), "kept in one place only");
    }

    #[test]
    fn permissions_are_copied_only_when_wanted() {
        let r = Rig::new(|_| {});
        let acl = |root: usize, name: &str, args: &[&str]| {
            let p = r.path(root, name);
            let out = std::process::Command::new("icacls").arg(&p).args(args).output().unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).replace(&*p.to_string_lossy(), "").split_whitespace().collect::<Vec<_>>().join(" ")
        };
        for (name, wanted) in [("plain", false), ("copied", true)] {
            r.edit(|j| j.rules.copy_security = wanted);
            r.put(0, name, "1");
            // Guests (S-1-5-32-546) may read.
            acl(0, name, &["/grant", "*S-1-5-32-546:(R)"]);
            assert!(r.sync());
            assert_eq!(acl(0, name, &[]) == acl(1, name, &[]), wanted, "{name}");
        }
    }

    /// The type for removable drives, tried with the fixed drive of the temporary folder.
    #[test]
    fn a_drive_is_found_by_its_serial_number() {
        use onesync_core::schedule::Scheduler;
        let r = Rig::new(|j| j.automation.on_change_min = Some(0));
        let path = r.path(1, "").to_string_lossy().into_owned();
        let drives = onesync_core::storage::local::drives();
        let drive = drives.iter().find(|d| path.to_lowercase().starts_with(&d.path.to_lowercase())).unwrap();
        let place = |serial: &str| Location::Removable {
            path: path[2..].trim_end_matches('\\').into(),
            serial: serial.into(),
            label: "Stick".into(),
        };
        r.edit(|j| j.roots[1].location = place(&drive.serial.to_lowercase()));
        r.put(0, "a", "1");
        assert!(r.sync());
        r.assert_same();
        // Changes there are noticed too.
        let s = Scheduler::start(r.eng.clone(), false);
        r.until_watching();
        r.put(1, "b", "2");
        r.until(|| r.get(0, "b").is_some() && !r.eng.any_active());
        drop(s);
        // Another drive with the same letter is not the same drive.
        r.edit(|j| j.roots[1].location = place("00000001"));
        assert!(!r.sync());
        let text = r.eng.overview(&r.id).messages.pop().unwrap().text.to_string();
        assert!(text.contains("Connect the drive \"Stick\""), "{text}");
    }

    #[test]
    fn network_paths_work() {
        // There is no Recycle Bin on a server, so deleted files must go to the versions folder.
        let r = Rig::new(|j| j.versioning.deleted.keep = KeepIn::RecycleBin);
        // The administrative share of this computer.
        let local = r.path(1, "").to_string_lossy().trim_end_matches('\\').to_string();
        let unc = format!(r"\\localhost\{}${}", &local[..1], &local[2..]);
        if fs::read_dir(&unc).is_err() {
            eprintln!("skipped: {unc} is not accessible");
            return;
        }
        r.edit(|j| j.roots[1].location = folder(Path::new(&unc)));
        r.put(0, "d/a.txt", "1");
        r.put(1, "b.txt", "2");
        assert!(r.sync());
        r.assert_same();
        fs::remove_file(r.path(0, "b.txt")).unwrap();
        assert!(r.sync());
        r.assert_same();
        assert_eq!(r.versions(1, "Deleted"), [("b.txt".into(), "2".into())]);
    }

    #[test]
    fn attributes_and_streams_survive() {
        let r = Rig::new(|_| {});
        r.put(0, "f.txt", "main");
        fs::write(format!("{}:note", r.path(0, "f.txt").display()), "stream").unwrap();
        r.put(0, "ro.txt", "v1");
        let set_ro = |on: bool| {
            let mut p = fs::metadata(r.path(0, "ro.txt")).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(on);
            fs::set_permissions(r.path(0, "ro.txt"), p).unwrap();
        };
        set_ro(true);
        assert!(r.sync());
        assert_eq!(fs::read_to_string(format!("{}:note", r.path(1, "f.txt").display())).unwrap(), "stream");
        assert!(fs::metadata(r.path(1, "ro.txt")).unwrap().permissions().readonly());
        // Read-only files can be replaced and deleted.
        set_ro(false);
        r.put(0, "ro.txt", "v2");
        assert!(r.sync());
        assert_eq!(r.get(1, "ro.txt").as_deref(), Some("v2"));
        fs::remove_file(r.path(0, "ro.txt")).unwrap();
        assert!(r.sync());
        assert!(r.get(1, "ro.txt").is_none());
    }
}
