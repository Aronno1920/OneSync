//! The speed right now, as opposed to the average since the start.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Long enough to be steady, short enough to follow a change.
const WINDOW: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(100);

pub struct Meter {
    start: Instant,
    /// Milliseconds after `start` at which the next sample is due.
    next: AtomicU64,
    /// Times after `start` with the total at that time.
    samples: Mutex<VecDeque<(Duration, u64)>>,
}

impl Default for Meter {
    fn default() -> Self {
        Self { start: Instant::now(), next: AtomicU64::new(0), samples: Mutex::default() }
    }
}

impl Meter {
    /// Called with every bit of progress, so it does next to nothing most of the time.
    pub fn note(&self, total: u64) {
        let now = self.start.elapsed();
        if now.as_millis() as u64 >= self.next.load(Relaxed) {
            self.next.store((now + STEP).as_millis() as u64, Relaxed);
            self.sample(now, total);
        }
    }

    /// The total grows by something that was not transferred just now, such as parts of a file
    /// that had arrived before an interruption.
    pub fn skip(&self, n: u64) {
        self.samples.lock().iter_mut().for_each(|(_, total)| *total += n);
    }

    fn sample(&self, now: Duration, total: u64) {
        let mut s = self.samples.lock();
        s.push_back((now, total));
        while s.len() > 2 && now.saturating_sub(s[1].0) >= WINDOW {
            s.pop_front();
        }
    }

    /// Bytes per second during the last seconds. `total` is the count at this moment, so the
    /// value falls when nothing arrives any more.
    pub fn rate(&self, total: u64) -> u64 {
        // Otherwise what arrived after the last sample would count as new for ever.
        self.note(total);
        self.rate_at(self.start.elapsed(), total)
    }

    fn rate_at(&self, now: Duration, total: u64) -> u64 {
        let s = self.samples.lock();
        // The last sample outside the window, or else the oldest one.
        let base = s.iter().rev().find(|(t, _)| now.saturating_sub(*t) >= WINDOW).or(s.front());
        let Some((t, before)) = base else { return 0 };
        let time = now.saturating_sub(*t);
        // Too little to say anything.
        if time < Duration::from_millis(200) {
            return 0;
        }
        (total.saturating_sub(*before) as f64 / time.as_secs_f64()) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_changes_and_falls_to_zero() {
        let m = Meter::default();
        let at = |ms: u64| Duration::from_millis(ms);
        let mut total = 0;
        // 10 seconds at 1,000 bytes per second, then 10 seconds at 5,000.
        for ms in (0..20_000).step_by(100) {
            m.sample(at(ms), total);
            total += if ms < 10_000 { 100 } else { 500 };
            if ms == 9_900 {
                assert!((950..=1050).contains(&m.rate_at(at(10_000), total)), "{}", m.rate_at(at(10_000), total));
            }
        }
        assert!((4900..=5100).contains(&m.rate_at(at(20_000), total)), "{}", m.rate_at(at(20_000), total));
        // Everything stands still, which is noticed the next time somebody asks.
        m.sample(at(20_000), total);
        assert_eq!(m.rate_at(at(26_000), total), 0);
        assert!(m.samples.lock().len() < 60);
    }

    #[test]
    fn says_nothing_too_early_and_survives_corrections() {
        let m = Meter::default();
        assert_eq!(m.rate_at(Duration::from_secs(1), 0), 0);
        m.sample(Duration::ZERO, 1000);
        assert_eq!(m.rate_at(Duration::from_millis(50), 5000), 0);
        // A failed copy was subtracted again.
        assert_eq!(m.rate_at(Duration::from_secs(1), 500), 0);
        // What was there already is progress, but not speed.
        m.skip(1 << 40);
        assert_eq!(m.rate_at(Duration::from_secs(1), (1 << 40) + 3000), 2000);
    }
}
