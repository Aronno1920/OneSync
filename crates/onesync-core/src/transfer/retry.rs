//! Repeating requests that failed for a moment, with growing pauses.
//!
//! This covers short interruptions within one file. What lasts longer is an error of the file,
//! for which the settings of the job decide.

use crate::error::{Error, Result};
use crate::storage::Control;
use std::time::{Duration, Instant};

pub const ATTEMPTS: u32 = 6;
const FIRST: Duration = Duration::from_millis(200);
const LONGEST: Duration = Duration::from_secs(10);
/// No new attempt when the first failure is longer ago than this. Every single one may have
/// waited long for an answer.
const ENOUGH: Duration = Duration::from_secs(45);

/// The pause after the given attempt, which starts at 1. Doubles every time. `spread`, from 0
/// to 1, keeps many requests that failed together from returning together.
pub fn pause(attempt: u32, spread: f64) -> Duration {
    let full = FIRST.saturating_mul(1u32 << (attempt - 1).min(16)).min(LONGEST);
    full.mul_f64(0.5 + 0.5 * spread.clamp(0.0, 1.0))
}

/// Seconds to wait before a whole file is tried again.
pub fn file_delay(base: u64, attempt: u32) -> u64 {
    const HOUR: u64 = 3600;
    base.saturating_mul(1 << (attempt.max(1) - 1).min(16)).min(HOUR.max(base))
}

/// Problems that may be gone a moment later. A file that is in use, a full disk or a missing
/// right will not change within seconds.
pub fn is_passing(e: &Error) -> bool {
    matches!(e, Error::Network(_))
}

pub fn persist<T>(ctl: &Control, mut op: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempt = 0;
    let mut since = None;
    loop {
        attempt += 1;
        match op() {
            Err(e) if is_passing(&e) && attempt < ATTEMPTS && since.get_or_insert_with(Instant::now).elapsed() < ENOUGH => {
                wait(ctl, pause(attempt, fraction()))?;
            }
            other => return other,
        }
    }
}

fn wait(ctl: &Control, time: Duration) -> Result<()> {
    let until = Instant::now() + time;
    loop {
        ctl.check()?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// Something between 0 and 1 that differs from call to call.
fn fraction() -> f64 {
    uuid::Uuid::new_v4().as_bytes()[0] as f64 / 255.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_double_up_to_a_limit() {
        let ms: Vec<u128> = (1..=8).map(|n| pause(n, 1.0).as_millis()).collect();
        assert_eq!(ms, [200, 400, 800, 1600, 3200, 6400, 10_000, 10_000]);
        assert_eq!(pause(3, 0.0).as_millis(), 400);
        assert_eq!([1, 2, 3, 20].map(|n| file_delay(60, n)), [60, 120, 240, 3600]);
        assert_eq!(file_delay(0, 5), 0);
        assert_eq!(file_delay(86_400, 3), 86_400, "a longer pause than an hour was the user's choice");
    }

    #[test]
    fn only_passing_problems_are_repeated() {
        let ctl = Control::default();
        let mut calls = 0;
        let r = persist(&ctl, || {
            calls += 1;
            if calls < 3 { Err(Error::Network("gone".into())) } else { Ok(calls) }
        });
        assert_eq!(r.unwrap(), 3);
        for e in [Error::Locked("x".into()), Error::DiskFull("x".into()), Error::Stale("x".into())] {
            let mut calls = 0;
            assert!(persist(&ctl, || { calls += 1; Err::<(), _>(e.clone()) }).is_err());
            assert_eq!(calls, 1, "{e}");
        }
        // Stopping does not wait for the end of a pause.
        ctl.cancel();
        let r = persist(&ctl, || Err::<(), _>(Error::Network("gone".into())));
        assert!(matches!(r, Err(Error::Cancelled)));
    }
}
