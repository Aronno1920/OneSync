//! Which jobs run at the same time.
//!
//! Every job has a thread of its own, and jobs that have nothing to do with each other all run at
//! once. Before a job reads anything, it gets in line and tells what it needs. It has to wait
//! only
//!
//! 1. for a job that uses the same folder, or one inside or above it, if one of the two changes
//!    something there. Each would see the half-finished work of the other and take it for changes
//!    that somebody has made;
//! 2. while as many jobs are running as the settings allow, or as this computer can bear;
//! 3. for a job that uses another account on the same file server. Windows has only one account at a
//!    time for each server;
//! 4. for a job on the same disk, but only if the settings say that those take turns. That is
//!    about speed: a single hard disk keeps jumping between them.
//!
//! A job gets everything at once or nothing, so jobs never wait for each other in a circle.

use crate::error::{Error, Result};
use crate::storage::Control;
use crate::transfer::facts::Machine;
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often a waiting job looks by itself. Nobody tells it when another one pauses.
const LOOK: Duration = Duration::from_millis(250);
/// A job that has just been started before gets this long to find out what it needs, so that jobs
/// that are started together begin in their order. It takes some milliseconds, but a server that
/// does not answer may need much longer.
const MOMENT: Duration = Duration::from_millis(300);
/// Others may go first if they do not get in the way right now. A job that needs several disks
/// could wait for ever, so after this time nobody goes first any more.
const PATIENCE: Duration = Duration::from_secs(600);
/// With less free memory than this, no job is started next to another one automatically.
const SCARCE: u64 = 256 << 20;

/// What a job does with a folder and everything in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Reads,
    Changes,
    /// It puts old versions there, below a name of its own.
    Keeps,
}

/// What a job has to share with others.
#[derive(Debug, Clone, Default)]
pub struct Needs {
    /// Folders, written so that one is inside another if it begins with its name. All end with a
    /// slash.
    pub folders: Vec<(String, Use)>,
    /// Disks and file servers.
    pub disks: Vec<String>,
    /// File servers, and the account that is used there.
    pub logons: Vec<(String, String)>,
}

impl Needs {
    /// Whether the two jobs would get in each other's way, and why.
    fn clash(&self, other: &Needs) -> Option<Why> {
        let folder = self.folders.iter().any(|(a, mine)| {
            other.folders.iter().any(|(b, theirs)| {
                let harmless = mine == theirs && *mine != Use::Changes;
                !harmless && (a.starts_with(b.as_str()) || b.starts_with(a.as_str()))
            })
        });
        let logon = || self.logons.iter().any(|(a, mine)| other.logons.iter().any(|(b, theirs)| a == b && mine != theirs));
        if folder { Some(Why::Folder) } else { logon().then_some(Why::Disk) }
    }
}

/// Why a job has to wait for another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Folder,
    Disk,
    /// Not for this one in particular: as many as possible are running.
    Limit,
}

/// How many jobs run at once if nobody has set a number.
fn automatic(m: Machine) -> usize {
    if m.free_memory < SCARCE { 1 } else { m.processors.clamp(4, 16) }
}

/// All jobs that run or wait, in the order in which they were started.
#[derive(Default)]
pub struct Queue {
    line: Mutex<Vec<Entry>>,
    changed: Condvar,
    /// How many jobs may run at once. 0 means automatic.
    most: AtomicUsize,
    /// Jobs on the same disk take turns.
    turns: AtomicBool,
    next: AtomicU64,
}

struct Entry {
    number: u64,
    job: String,
    /// `None` until they are known.
    needs: Option<Needs>,
    since: Instant,
    runs: bool,
    ctl: Arc<Control>,
    resting: Arc<AtomicUsize>,
}

impl Entry {
    /// It runs, but does nothing at the moment: it is paused, or waits for something else while
    /// no other file is being copied.
    fn is_idle(&self) -> bool {
        self.ctl.is_paused() || (self.resting.load(SeqCst) > 0 && self.ctl.rate() == 0)
    }
}

impl Queue {
    /// How many jobs may run at once, and whether those on the same disk take turns. Also applies
    /// to those that are waiting already.
    pub fn configure(&self, most: usize, turns: bool) {
        let _line = self.line.lock();
        self.most.store(most, SeqCst);
        self.turns.store(turns, SeqCst);
        self.changed.notify_all();
    }

    fn most(&self) -> usize {
        match self.most.load(SeqCst) {
            0 => automatic(Machine::now()),
            n => n,
        }
    }

    /// Get in line. `resting` counts what the job is waiting for, see [`rest`].
    pub fn enter(self: &Arc<Self>, job: &str, ctl: &Arc<Control>, resting: &Arc<AtomicUsize>) -> Turn {
        let number = self.next.fetch_add(1, SeqCst);
        self.line.lock().push(Entry {
            number,
            job: job.into(),
            needs: None,
            since: Instant::now(),
            runs: false,
            ctl: ctl.clone(),
            resting: resting.clone(),
        });
        Turn { queue: self.clone(), number }
    }
}

/// The place of a job in the queue, from its start until this is dropped.
pub struct Turn {
    queue: Arc<Queue>,
    number: u64,
}

impl Turn {
    /// Wait until the job may run. `told` hears the name of the job that this one waits for, and
    /// why, whenever that changes. Not called if there is no need to wait.
    pub fn wait(&self, needs: Needs, mut told: impl FnMut(&str, Why)) -> Result<()> {
        let mut line = self.queue.line.lock();
        if let Some(e) = line.iter_mut().find(|e| e.number == self.number) {
            e.needs = Some(needs);
        }
        self.queue.changed.notify_all();
        let mut known = None;
        loop {
            let Some(n) = line.iter().position(|e| e.number == self.number) else { return Ok(()) };
            if line[n].ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let first = before(&line, Instant::now(), self.queue.most(), self.queue.turns.load(SeqCst))[n];
            match first.map(|(f, why)| (&line[f], why)) {
                None if !line[n].ctl.is_paused() => {
                    line[n].runs = true;
                    return Ok(());
                }
                // Not worth telling while the other one does not know what it needs: that is over
                // in a moment. With the limit, it does not matter which one it is.
                Some((e, why)) if e.needs.is_some() && known != Some((why, e.number)) && known.is_none_or(|k| (k.0, why) != (Why::Limit, Why::Limit)) => {
                    known = Some((why, e.number));
                    let job = e.job.clone();
                    MutexGuard::unlocked(&mut line, || told(&job, why));
                }
                _ => {
                    self.queue.changed.wait_for(&mut line, LOOK);
                }
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.queue.line.lock().retain(|e| e.number != self.number);
        self.queue.changed.notify_all();
    }
}

/// As long as this exists, the job waits for something else than its disks, such as an answer.
pub struct Rest<'a>(&'a AtomicUsize);

pub fn rest(counter: &AtomicUsize) -> Rest<'_> {
    counter.fetch_add(1, SeqCst);
    Rest(counter)
}

impl Drop for Rest<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// For every job in the line: the one that it has to wait for. `None` if it may run.
fn before(line: &[Entry], now: Instant, most: usize, turns: bool) -> Vec<Option<(usize, Why)>> {
    let mut out = vec![None; line.len()];
    let disks_of = |n: usize| line[n].needs.iter().flat_map(|x| &x.disks).map(move |d| (d.as_str(), n));
    // A job that is paused or asks something goes on later with what it has found out, so its
    // folders remain its own. It does not need its disks and its place meanwhile.
    let mut holders: Vec<usize> = (0..line.len()).filter(|n| line[*n].runs).collect();
    let mut busy: Vec<usize> = holders.iter().copied().filter(|n| !line[*n].is_idle()).collect();
    let mut taken: Vec<(&str, usize)> = busy.iter().flat_map(|n| disks_of(*n)).collect();
    let mut unknown = None;
    for (n, e) in line.iter().enumerate().filter(|(_, e)| !e.runs && !e.ctl.is_paused()) {
        let waited = now.saturating_duration_since(e.since);
        let Some(needs) = &e.needs else {
            if waited < MOMENT {
                unknown = unknown.or(Some((n, Why::Folder)));
            }
            continue;
        };
        let folder = || holders.iter().find_map(|h| Some((*h, line[*h].needs.as_ref()?.clash(needs)?)));
        let disk = || taken.iter().find(|(d, _)| turns && needs.disks.iter().any(|x| x == d)).map(|(_, holder)| (*holder, Why::Disk));
        let limit = || busy.first().filter(|_| busy.len() >= most).map(|b| (*b, Why::Limit));
        out[n] = unknown.or_else(folder).or_else(disk).or_else(limit);
        // Those behind it do not take what it may take now, or has been waiting for so long.
        if out[n].is_none() || waited >= PATIENCE {
            taken.extend(disks_of(n));
        }
        if out[n].is_none() {
            busy.push(n);
        }
        // Jobs that use the same folder keep their order: one may pass on what the other brings.
        holders.push(n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct Line(Vec<Entry>, Instant);

    impl Line {
        fn new() -> Self {
            Self(vec![], Instant::now())
        }
        /// A job that has been waiting for a second, or is running. It needs these disks.
        fn job(self, runs: bool, disks: &str) -> Self {
            self.with(runs, Needs { disks: disks.split_whitespace().map(String::from).collect(), ..Default::default() })
        }
        /// The same with folders: "<a" is read, ">a" changed, and "+a" gets old versions.
        fn folders(self, runs: bool, folders: &str) -> Self {
            let one = |f: &str| {
                let what = match &f[..1] {
                    "<" => Use::Reads,
                    ">" => Use::Changes,
                    _ => Use::Keeps,
                };
                (format!("{}/", &f[1..]), what)
            };
            self.with(runs, Needs { folders: folders.split_whitespace().map(one).collect(), ..Default::default() })
        }
        fn with(mut self, runs: bool, needs: Needs) -> Self {
            self.0.push(Entry {
                number: self.0.len() as u64,
                job: String::new(),
                needs: Some(needs),
                since: self.1,
                runs,
                ctl: Arc::default(),
                resting: Arc::default(),
            });
            self
        }
        fn after(&self, time: Duration, most: usize, turns: bool) -> Vec<Option<(usize, Why)>> {
            before(&self.0, self.1 + time, most, turns)
        }
        /// Jobs on the same disk take turns.
        fn before(&self) -> Vec<Option<usize>> {
            self.after(Duration::from_secs(1), 99, true).into_iter().map(|b| b.map(|(n, _)| n)).collect()
        }
        fn waits(&self, most: usize) -> Vec<Option<(usize, Why)>> {
            self.after(Duration::from_secs(1), most, false)
        }
    }

    #[test]
    fn a_disk_can_be_shared_unless_the_settings_say_otherwise() {
        let l = Line::new().job(true, "a").job(false, "a").job(false, "a b").job(false, "b");
        assert_eq!(l.waits(99), [None; 4]);
        assert_eq!(l.before(), [None, Some(0), Some(0), None]);
    }

    #[test]
    fn jobs_wait_for_those_that_use_the_same_folder() {
        use Why::Folder;
        let l = Line::new()
            .folders(true, "<c:/a >c:/b")
            .folders(false, "<c:/a >c:/x") // the same source
            .folders(false, "<c:/y >c:/b") // the same destination
            .folders(false, "<c:/z >c:/b/inside") // a part of it
            .folders(false, "<c:/b >c:/w") // passes it on
            .folders(false, "<c:/v >c:/a/inside") // brings something for it
            .folders(false, "<c:/abc >c:/bcd"); // only looks similar
        let w = l.waits(99);
        assert_eq!(w, [None, None, Some((0, Folder)), Some((0, Folder)), Some((0, Folder)), Some((0, Folder)), None]);
        // Whatever contains both.
        assert_eq!(Line::new().folders(true, ">c:/b/deep").folders(false, "<c: >d:/x").waits(99)[1], Some((0, Folder)));
    }

    #[test]
    fn old_versions_of_several_jobs_may_go_to_one_folder() {
        let l = Line::new().folders(true, ">c:/a +d:/old").folders(false, ">c:/b +d:/old").folders(false, "<d:/old >c:/c");
        assert_eq!(l.waits(99), [None, None, Some((0, Why::Folder))]);
    }

    /// The first may bring what the second passes on, also if the second could go first.
    #[test]
    fn jobs_that_use_the_same_folder_keep_their_order() {
        let l = Line::new().folders(true, ">a").folders(false, "<a >b").folders(false, "<b >c").folders(false, ">d");
        assert_eq!(l.waits(99), [None, Some((0, Why::Folder)), Some((1, Why::Folder)), None]);
    }

    /// Also if jobs on the same disk do not take turns.
    #[test]
    fn jobs_wait_for_those_with_another_account_on_the_same_server() {
        let job = |l: Line, runs, server: &str, account: &str| {
            l.with(runs, Needs { logons: vec![(server.into(), account.into())], ..Default::default() })
        };
        let l = job(Line::new(), true, "srv", "anna");
        let l = job(job(job(l, false, "srv", "anna"), false, "srv", "bob"), false, "other", "bob");
        assert_eq!(l.waits(99), [None, None, Some((0, Why::Disk)), None], "the same account, another one, another server");
    }

    #[test]
    fn a_job_that_is_paused_keeps_its_folders_but_not_its_place() {
        let l = Line::new().folders(true, ">a").folders(false, ">a").folders(false, ">b");
        l.0[0].ctl.set_paused(true);
        assert_eq!(l.waits(1), [None, Some((0, Why::Folder)), None]);
    }

    #[test]
    fn no_more_jobs_than_the_limit() {
        use Why::Limit;
        let l = (0..5).fold(Line::new().job(true, ""), |l, _| l.job(false, ""));
        assert_eq!(l.waits(3), [None, None, None, Some((0, Limit)), Some((0, Limit)), Some((0, Limit))]);
        assert_eq!(l.waits(1)[1], Some((0, Limit)));
        assert_eq!(l.waits(6), [None; 6]);
        // One that waits for a folder leaves its place to others.
        let l = Line::new().folders(true, ">a").folders(false, ">a").folders(false, ">b").folders(false, ">c");
        assert_eq!(l.waits(2), [None, Some((0, Why::Folder)), None, Some((0, Limit))]);
    }

    #[test]
    fn the_automatic_limit_depends_on_the_computer() {
        let limit = |processors, free_memory| automatic(Machine { processors, free_memory });
        assert_eq!([2, 8, 64].map(|p| limit(p, 8 << 30)), [4, 8, 16]);
        assert_eq!(limit(64, 100 << 20), 1);
    }

    #[test]
    fn only_jobs_that_share_a_disk_wait() {
        let l = Line::new().job(true, "a b").job(false, "b c").job(false, "d").job(false, "a").job(false, "");
        assert_eq!(l.before(), [None, Some(0), None, Some(0), None]);
    }

    #[test]
    fn those_that_were_started_first_go_first() {
        // All three become free at the same time, but only one of them can have the disk.
        let l = Line::new().job(false, "a").job(false, "a").job(false, "a b").job(false, "b");
        assert_eq!(l.before(), [None, Some(0), Some(0), None]);
    }

    #[test]
    fn nobody_waits_for_ever() {
        let l = Line::new().job(true, "a").job(false, "a b").job(false, "b");
        assert_eq!(l.before()[2], None, "it is not in the way of anybody that could run");
        assert_eq!(l.after(PATIENCE, 99, true), [None, Some((0, Why::Disk)), Some((1, Why::Disk))]);
    }

    #[test]
    fn whoever_does_nothing_does_not_hold_up_others() {
        let l = Line::new().job(true, "a").job(false, "a").job(false, "a");
        l.0[0].ctl.set_paused(true);
        assert_eq!(l.before(), [None, None, Some(1)]);
        l.0[1].ctl.set_paused(true);
        assert_eq!(l.before()[2], None);
        l.0[0].ctl.set_paused(false);
        assert_eq!(l.before()[2], Some(0));
        let asked = rest(&l.0[0].resting);
        assert_eq!(l.before()[2], None);
        drop(asked);
        assert_eq!(l.before()[2], Some(0));
    }

    #[test]
    fn a_job_that_waits_for_an_answer_may_still_be_copying_other_files() {
        let l = Line::new().job(true, "a").job(false, "a");
        let _asked = rest(&l.0[0].resting);
        l.0[0].ctl.pace(1).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        l.0[0].ctl.pace(1 << 20).unwrap();
        assert_eq!(l.before()[1], Some(0));
    }

    #[test]
    fn jobs_that_are_started_together_keep_their_order() {
        let mut l = Line::new().job(false, "a").job(false, "a");
        l.0[0].needs = None;
        assert!(l.after(Duration::ZERO, 99, false)[1].is_some(), "its needs will be known in a moment");
        assert_eq!(l.before()[1], None, "a server that does not answer holds up nobody");
    }

    /// Starts to wait in a thread. The channel tells whom it waits for, and "go" when it may run.
    fn start(q: &Arc<Queue>, job: &str, ctl: &Arc<Control>) -> (mpsc::Receiver<String>, mpsc::Sender<()>) {
        let turn = q.enter(job, ctl, &Arc::default());
        let ((say, heard), (end, ended)) = (mpsc::channel(), mpsc::channel());
        std::thread::spawn(move || {
            let needs = Needs { disks: vec!["disk".into()], ..Default::default() };
            let result = turn.wait(needs, |other, _| say.send(other.to_string()).unwrap());
            let _ = say.send(if result.is_ok() { "go".into() } else { "stopped".into() });
            let _: std::result::Result<(), _> = ended.recv();
        });
        (heard, end)
    }

    #[test]
    fn waiting_ends_with_the_job_before_or_with_stop_or_when_it_is_switched_off() {
        const LONG: Duration = Duration::from_secs(10);
        let q = Arc::new(Queue::default());
        q.configure(99, true);
        let ctl: Vec<Arc<Control>> = (0..4).map(|_| Arc::default()).collect();
        let next = |r: &mpsc::Receiver<String>| r.recv_timeout(LONG).unwrap();
        let (first, end_first) = start(&q, "first", &ctl[0]);
        assert_eq!(next(&first), "go");
        let (second, end_second) = start(&q, "second", &ctl[1]);
        assert_eq!(next(&second), "first");
        let (third, _end) = start(&q, "third", &ctl[2]);
        assert_eq!(next(&third), "first");

        ctl[2].cancel();
        assert_eq!(next(&third), "stopped");
        let (last, _end) = start(&q, "last", &ctl[3]);
        assert_eq!(next(&last), "first");

        // It keeps its place while it is paused, but does not start.
        ctl[1].set_paused(true);
        ctl[3].set_paused(true);
        drop(end_first);
        assert!(second.recv_timeout(LOOK * 3).is_err());
        ctl[1].set_paused(false);
        assert_eq!(next(&second), "go");
        ctl[3].set_paused(false);
        assert_eq!(next(&last), "second");

        q.configure(99, false);
        assert_eq!(next(&last), "go");
        drop(end_second);
    }
}
