//! Finding out by trying how many files should be copied at the same time.
//!
//! Nobody can know this number beforehand: it depends on the disks, the network, the sizes of
//! the files and on what else the computer is doing. So the first guess, which comes from
//! what is known about the places, is corrected by measuring.

use crate::storage::Control;
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// How many files at the same time make sense for two places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub min: usize,
    pub start: usize,
    pub max: usize,
}

impl Range {
    /// A number that somebody has chosen is not changed.
    pub fn fixed(n: usize) -> Self {
        let n = n.max(1);
        Self { min: n, start: n, max: n }
    }
}

/// More files at the same time must be faster by this factor to be worth it.
const WORTH_IT: f64 = 1.08;
/// Fewer files at the same time are preferred if their speed is at least this good.
const AS_GOOD: f64 = 0.97;
/// Measurements between two tries, once a good number has been found.
const REST: u32 = 6;

/// Decides on the basis of measurements that are passed in, so it can be tested without disks.
#[derive(Debug)]
pub struct Climber {
    range: Range,
    now: usize,
    /// The best number so far, and its speed as an average of the last measurements.
    best: usize,
    record: f64,
    step: Step,
    /// Direction of the next try.
    upwards: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// Doubling as long as that helps.
    Rising,
    /// This many measurements to go until the next try.
    Resting(u32),
    /// Using a different number for two measurements. Holds the result of the first.
    Trying(Option<f64>),
}

impl Climber {
    pub fn new(range: Range) -> Self {
        let min = range.min.max(1);
        let range = Range { min, start: range.start.clamp(min, range.max.max(min)), max: range.max.max(min) };
        let now = range.start;
        Self { range, now, best: now, record: 0.0, step: Step::Rising, upwards: true }
    }

    pub fn current(&self) -> usize {
        self.now
    }

    /// `speed` is what was achieved with the current number, in any unit. Returns the number
    /// to use from now on.
    pub fn measured(&mut self, speed: f64) -> usize {
        match self.step {
            Step::Rising if speed > self.record * WORTH_IT => {
                self.accept(speed);
                self.now = (self.best * 2).min(self.range.max);
                if self.now == self.best {
                    self.step = Step::Resting(REST);
                }
            }
            Step::Rising => self.back(),
            Step::Resting(left) => {
                // A sudden change has reasons that lie elsewhere, such as larger files.
                let sudden = speed < self.record * 0.5 || speed > self.record * 2.0;
                self.record = if sudden { speed } else { self.record * 0.6 + speed * 0.4 };
                if left > 1 {
                    self.step = Step::Resting(left - 1);
                } else {
                    self.try_other();
                }
            }
            Step::Trying(None) => self.step = Step::Trying(Some(speed)),
            Step::Trying(Some(first)) => {
                let speed = (first + speed) / 2.0;
                let wanted = if self.now > self.best { WORTH_IT } else { AS_GOOD };
                if speed > self.record * wanted {
                    // The same direction may be good for more.
                    self.accept(speed);
                    self.step = Step::Resting(1);
                } else {
                    self.back();
                    self.upwards = !self.upwards;
                }
            }
        }
        self.now
    }

    fn accept(&mut self, speed: f64) {
        (self.best, self.record) = (self.now, speed);
    }

    fn back(&mut self) {
        self.now = self.best;
        self.step = Step::Resting(REST);
    }

    fn try_other(&mut self) {
        let n = self.best;
        let other = if self.upwards { n + (n / 2).max(1) } else { n.saturating_sub((n / 3).max(1)) };
        self.now = other.clamp(self.range.min, self.range.max);
        if self.now == n {
            // Already at the limit in this direction.
            self.upwards = !self.upwards;
            self.step = Step::Resting(REST);
        } else {
            self.step = Step::Trying(None);
        }
    }
}

/// What one file costs besides its contents, expressed in bytes. Without it, a folder of tiny
/// files after one of large files would look like a sudden loss of speed.
const FILE_COST: u64 = 256 << 10;
const SHORTEST: Duration = Duration::from_millis(500);
const LONGEST: Duration = Duration::from_secs(3);
/// With less memory than this, more files at the same time would only cause swapping.
const LOW_MEMORY: u64 = 256 << 20;

/// The threads that copy files. Only as many of them work as seem best at the moment.
pub struct Crew<'a> {
    ctl: &'a Control,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    climber: Climber,
    allowed: usize,
    closed: bool,
    began: Instant,
    /// Counted since then.
    files: u64,
    bytes_before: u64,
    pauses_before: u32,
}

impl<'a> Crew<'a> {
    pub fn new(range: Range, ctl: &'a Control) -> Self {
        let climber = Climber::new(range);
        let state = State {
            allowed: climber.current(),
            climber,
            closed: false,
            began: Instant::now(),
            files: 0,
            bytes_before: ctl.bytes.load(Relaxed),
            pauses_before: ctl.pauses(),
        };
        Self { ctl, state: Mutex::new(state), changed: Condvar::new() }
    }

    /// Wait until the thread with this number, counted from 0, is needed. `false` when the
    /// work is done.
    pub fn enter(&self, number: usize) -> bool {
        let mut s = self.state.lock();
        while number >= s.allowed && !s.closed {
            self.changed.wait(&mut s);
        }
        !s.closed
    }

    /// Send everybody home.
    pub fn close(&self) {
        self.state.lock().closed = true;
        self.changed.notify_all();
    }

    pub fn allowed(&self) -> usize {
        self.state.lock().allowed
    }

    /// A file is done. From time to time this leads to a different number of threads.
    pub fn finished(&self) {
        let mut s = self.state.lock();
        s.files += 1;
        let time = s.began.elapsed();
        let enough = s.files >= 2 * s.allowed as u64;
        if time < SHORTEST || (!enough && time < LONGEST) {
            return;
        }
        let bytes = self.ctl.bytes.load(Relaxed);
        let work = bytes.saturating_sub(s.bytes_before) + s.files * FILE_COST;
        // With a pause or a speed limit, the measurement says nothing about the storage.
        let valid = s.pauses_before == self.ctl.pauses() && !self.ctl.is_paused() && !self.ctl.is_limited();
        if valid {
            let mut next = s.climber.measured(work as f64 / time.as_secs_f64());
            if super::native::free_memory().is_some_and(|m| m < LOW_MEMORY) {
                next = next.min(2);
            }
            if next != s.allowed {
                s.allowed = next;
                self.changed.notify_all();
            }
        }
        (s.began, s.files, s.bytes_before, s.pauses_before) = (Instant::now(), 0, bytes, self.ctl.pauses());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Always the same "random" numbers between -1 and 1.
    fn noise(seed: &mut u64) -> f64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed % 2001) as f64 / 1000.0 - 1.0
    }

    /// Average speed, relative to the best possible one, and the numbers used at the end.
    fn simulate(range: Range, speed: impl Fn(usize, usize) -> f64, rounds: usize, jitter: f64) -> (f64, Vec<usize>) {
        let (mut total, mut ideal, mut last) = (0.0, 0.0, vec![]);
        for run in 1..=20u64 {
            let (mut c, mut seed) = (Climber::new(range), run * 0x9E37_79B9);
            for round in 0..rounds {
                let n = c.current();
                assert!((range.min..=range.max).contains(&n));
                total += speed(n, round);
                ideal += (range.min..=range.max).map(|n| speed(n, round)).fold(0.0, f64::max);
                c.measured(speed(n, round) * (1.0 + jitter * noise(&mut seed)));
            }
            last.push(c.best);
        }
        (total / ideal, last)
    }

    const WIDE: Range = Range { min: 1, start: 4, max: 32 };

    #[test]
    fn storage_that_likes_company_gets_it() {
        // Every request waits for the network: twice the files, nearly twice the speed.
        let (share, last) = simulate(WIDE, |n, _| n as f64, 60, 0.05);
        assert!(share > 0.9, "{share}");
        assert!(last.iter().all(|n| *n >= 24), "{last:?}");
        // Saturates slowly, as a fast disk does.
        let (share, last) = simulate(WIDE, |n, _| n as f64 / (n as f64 + 6.0), 60, 0.05);
        assert!(share > 0.85, "{share} {last:?}");
    }

    #[test]
    fn a_disk_that_has_to_jump_is_left_in_peace() {
        // Best at 2, and worse with every further file.
        let speed = |n: usize, _| if n <= 2 { 80.0 + 20.0 * n as f64 } else { 120.0 / (1.0 + 0.25 * (n as f64 - 2.0)) };
        let (share, last) = simulate(Range { min: 1, start: 4, max: 16 }, speed, 60, 0.05);
        assert!(share > 0.85, "{share} {last:?}");
        assert!(last.iter().all(|n| *n <= 5), "{last:?}");
    }

    #[test]
    fn no_more_threads_than_useful() {
        // Four files at the same time are enough to fill the line.
        let (share, last) = simulate(WIDE, |n, _| (n as f64).min(4.0), 100, 0.03);
        assert!(share > 0.9, "{share}");
        assert!(last.iter().all(|n| (3..=8).contains(n)), "{last:?}");
    }

    #[test]
    fn follows_when_conditions_change() {
        // Halfway through, the network becomes the bottleneck instead of the disk.
        let speed = |n: usize, round| if round < 60 { (n as f64).min(3.0) } else { (n as f64).min(20.0) };
        let (share, last) = simulate(WIDE, speed, 200, 0.05);
        assert!(share > 0.8, "{share}");
        assert!(last.iter().all(|n| *n >= 14), "{last:?}");
    }

    #[test]
    fn a_chosen_number_is_kept() {
        let mut c = Climber::new(Range::fixed(7));
        assert!((0..100).all(|i| c.measured(i as f64) == 7));
        assert_eq!(Climber::new(Range::fixed(0)).current(), 1);
        // Impossible limits do not cause a panic.
        assert_eq!(Climber::new(Range { min: 5, start: 9, max: 2 }).current(), 5);
    }

    #[test]
    fn threads_wait_until_they_are_needed() {
        let ctl = Control::default();
        let crew = Crew::new(Range { min: 1, start: 2, max: 8 }, &ctl);
        std::thread::scope(|s| {
            let working = s.spawn(|| crew.enter(1));
            assert!(working.join().unwrap());
            let waiting = s.spawn(|| crew.enter(2));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!waiting.is_finished());
            crew.close();
            assert!(!waiting.join().unwrap(), "nothing left to do");
        });
    }
}
