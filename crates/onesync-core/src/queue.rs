//! Jobs that use the same disk take turns.
//!
//! Two jobs at once make a disk slower, above all a hard disk, which then keeps jumping between
//! them. So a job tells which disks it needs before it reads anything, and waits while a running
//! job uses one of them. All others run at the same time.
//!
//! This is only about speed. No data would be at risk if all jobs ran at once. Whenever a job
//! does not use its disks for a while, or nobody knows which ones they are, the others go on.

use crate::error::{Error, Result};
use crate::storage::Control;
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often a waiting job looks by itself. Nobody tells it when another one pauses.
const LOOK: Duration = Duration::from_millis(250);
/// A job that has just been started before gets this long to find out which disks it needs, so
/// that jobs that are started together begin in their order. Servers may need much longer.
const MOMENT: Duration = Duration::from_millis(300);
/// Others may go first if they do not get in the way right now. A job that needs several disks
/// could wait for ever, so after this time nobody goes first any more.
const PATIENCE: Duration = Duration::from_secs(600);

/// All jobs that run or wait, in the order in which they were started.
pub struct Queue {
    line: Mutex<Vec<Entry>>,
    changed: Condvar,
    on: AtomicBool,
    next: AtomicU64,
}

struct Entry {
    number: u64,
    job: String,
    /// `None` until they are known.
    disks: Option<Vec<String>>,
    since: Instant,
    runs: bool,
    ctl: Arc<Control>,
    resting: Arc<AtomicUsize>,
}

impl Entry {
    /// It runs, but leaves its disks alone at the moment: it is paused, or waits for something
    /// else while no other file is being copied.
    fn is_idle(&self) -> bool {
        self.ctl.is_paused() || (self.resting.load(SeqCst) > 0 && self.ctl.rate() == 0)
    }
}

impl Default for Queue {
    fn default() -> Self {
        Self { line: Mutex::default(), changed: Condvar::new(), on: AtomicBool::new(true), next: AtomicU64::new(0) }
    }
}

impl Queue {
    /// While it is off, no job waits. Those that are waiting go on at once.
    pub fn configure(&self, on: bool) {
        let _line = self.line.lock();
        self.on.store(on, SeqCst);
        self.changed.notify_all();
    }

    /// Get in line. `resting` counts what the job is waiting for, see [`rest`].
    pub fn enter(self: &Arc<Self>, job: &str, ctl: &Arc<Control>, resting: &Arc<AtomicUsize>) -> Turn {
        let number = self.next.fetch_add(1, SeqCst);
        self.line.lock().push(Entry {
            number,
            job: job.into(),
            disks: None,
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
    /// Wait until no running job uses one of these disks. `told` hears the name of the job that
    /// this one waits for, whenever that is another one. Not called if there is no need to wait.
    pub fn wait(&self, disks: Vec<String>, mut told: impl FnMut(&str)) -> Result<()> {
        let mut line = self.queue.line.lock();
        if let Some(e) = line.iter_mut().find(|e| e.number == self.number) {
            e.disks = Some(disks);
        }
        self.queue.changed.notify_all();
        let mut known = None;
        loop {
            let Some(n) = line.iter().position(|e| e.number == self.number) else { return Ok(()) };
            if line[n].ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let first = if self.queue.on.load(SeqCst) { before(&line, Instant::now())[n] } else { None };
            match first.map(|f| &line[f]) {
                None if !line[n].ctl.is_paused() => {
                    line[n].runs = true;
                    return Ok(());
                }
                // Not worth telling while it does not know its disks: that is over in a moment.
                Some(e) if e.disks.is_some() && known != Some(e.number) => {
                    known = Some(e.number);
                    let job = e.job.clone();
                    MutexGuard::unlocked(&mut line, || told(&job));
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
fn before(line: &[Entry], now: Instant) -> Vec<Option<usize>> {
    let mut out = vec![None; line.len()];
    // Disks, each with the job that has it.
    let mut taken: Vec<(&str, usize)> = Vec::new();
    let disks_of = |n: usize| line[n].disks.iter().flatten().map(move |d| (d.as_str(), n));
    for (n, _) in line.iter().enumerate().filter(|(_, e)| e.runs && !e.is_idle()) {
        taken.extend(disks_of(n));
    }
    let mut unknown = None;
    for (n, e) in line.iter().enumerate().filter(|(_, e)| !e.runs && !e.ctl.is_paused()) {
        let waited = now.saturating_duration_since(e.since);
        let Some(disks) = &e.disks else {
            if waited < MOMENT {
                unknown = unknown.or(Some(n));
            }
            continue;
        };
        if disks.is_empty() {
            continue;
        }
        out[n] = unknown.or_else(|| taken.iter().find(|(d, _)| disks.iter().any(|x| x == d)).map(|(_, holder)| *holder));
        // Those behind it do not take what it may take now, or has been waiting for so long.
        if out[n].is_none() || waited >= PATIENCE {
            taken.extend(disks_of(n));
        }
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
        /// A job that has been waiting for a second, or is running.
        fn job(mut self, runs: bool, disks: &str) -> Self {
            self.0.push(Entry {
                number: self.0.len() as u64,
                job: String::new(),
                disks: Some(disks.split_whitespace().map(String::from).collect()),
                since: self.1,
                runs,
                ctl: Arc::default(),
                resting: Arc::default(),
            });
            self
        }
        fn before(&self) -> Vec<Option<usize>> {
            before(&self.0, self.1 + Duration::from_secs(1))
        }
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
        assert_eq!(before(&l.0, l.1 + PATIENCE), [None, Some(0), Some(1)]);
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
        l.0[0].disks = None;
        assert_eq!(before(&l.0, l.1)[1], Some(0), "its disks will be known in a moment");
        assert_eq!(l.before()[1], None, "a server that does not answer holds up nobody");
    }

    /// Starts to wait in a thread. The channel tells whom it waits for, and "go" when it may run.
    fn start(q: &Arc<Queue>, job: &str, ctl: &Arc<Control>) -> (mpsc::Receiver<String>, mpsc::Sender<()>) {
        let turn = q.enter(job, ctl, &Arc::default());
        let ((say, heard), (end, ended)) = (mpsc::channel(), mpsc::channel());
        std::thread::spawn(move || {
            let result = turn.wait(vec!["disk".into()], |other| say.send(other.to_string()).unwrap());
            let _ = say.send(if result.is_ok() { "go".into() } else { "stopped".into() });
            let _: std::result::Result<(), _> = ended.recv();
        });
        (heard, end)
    }

    #[test]
    fn waiting_ends_with_the_job_before_or_with_stop_or_when_it_is_switched_off() {
        const LONG: Duration = Duration::from_secs(10);
        let q = Arc::new(Queue::default());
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

        q.configure(false);
        assert_eq!(next(&last), "go");
        drop(end_second);
    }
}
