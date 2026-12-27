//! Keeping transfers below a chosen speed, all day or during certain hours.

use crate::error::Result;
use crate::model::SpeedLimit;
use chrono::{DateTime, Datelike, Local, Timelike};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// Unused time that may be made up for, so that short pauses do not cost speed.
const BURST: Duration = Duration::from_millis(250);
/// Longest wait before pause, stop and a changed limit are looked at again.
const NAP: Duration = Duration::from_millis(100);

/// One for the whole program: what counts is the load on the line, not on a job.
#[derive(Default)]
pub struct Limiter {
    rule: Mutex<SpeedLimit>,
    /// When everything admitted so far will have been transferred at the allowed speed.
    due: Mutex<Option<Instant>>,
}

impl Limiter {
    pub fn configure(&self, rule: &SpeedLimit) {
        *self.rule.lock() = rule.clone();
    }

    /// Bytes per second at this moment. `None` means no limit.
    pub fn rate(&self, now: DateTime<Local>) -> Option<u64> {
        rate(&self.rule.lock(), now)
    }

    /// Account for bytes that have been transferred and wait until they are within the limit.
    /// `check` is called while waiting and ends the wait with an error.
    pub fn admit(&self, bytes: u64, check: &dyn Fn() -> Result<()>) -> Result<()> {
        if bytes == 0 || !self.rule.lock().on {
            return Ok(());
        }
        let Some(rate) = self.rate(Local::now()) else {
            *self.due.lock() = None;
            return Ok(());
        };
        let until = reserve(&mut self.due.lock(), Instant::now(), bytes, rate);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            // Lifting the limit must also release those who are waiting already.
            if left.is_zero() || self.rate(Local::now()).is_none() {
                return Ok(());
            }
            check()?;
            std::thread::sleep(left.min(NAP));
        }
    }
}

fn reserve(due: &mut Option<Instant>, now: Instant, bytes: u64, rate: u64) -> Instant {
    let earliest = now.checked_sub(BURST).unwrap_or(now);
    let start = due.map_or(earliest, |d| d.max(earliest));
    let end = start + Duration::from_secs_f64(bytes as f64 / rate.max(1) as f64);
    *due = Some(end);
    end
}

fn rate(rule: &SpeedLimit, now: DateTime<Local>) -> Option<u64> {
    let active = rule.on && rule.hours.as_ref().is_none_or(|h| {
        let minute = now.hour() * 60 + now.minute();
        let today = now.weekday().num_days_from_monday();
        let on = |day: u32| h.weekdays.is_empty() || h.weekdays.contains(&day);
        if h.from <= h.to {
            on(today) && (h.from..h.to).contains(&minute)
        } else {
            // Past midnight, the hours belong to the day on which they began.
            (on(today) && minute >= h.from) || (on((today + 6) % 7) && minute < h.to)
        }
    });
    active.then(|| rule.kb_per_sec.max(1).saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Hours;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        // 2026-06-01 is a Monday.
        Local.with_ymd_and_hms(2026, 6, day, hour, minute, 0).unwrap()
    }

    #[test]
    fn the_schedule_decides_when_the_limit_applies() {
        let mut r = SpeedLimit { on: true, kb_per_sec: 100, hours: None };
        assert_eq!(rate(&r, at(1, 3, 0)), Some(102_400));
        r.hours = Some(Hours { from: 8 * 60, to: 18 * 60, weekdays: vec![0, 1, 2, 3, 4] });
        for (when, limited) in [(at(1, 7, 59), false), (at(1, 8, 0), true), (at(5, 17, 59), true), (at(1, 18, 0), false), (at(6, 12, 0), false)] {
            assert_eq!(rate(&r, when).is_some(), limited, "{when}");
        }
        // From Friday 22:00 to Saturday 06:00.
        r.hours = Some(Hours { from: 22 * 60, to: 6 * 60, weekdays: vec![4] });
        for (when, limited) in [(at(5, 21, 0), false), (at(5, 23, 0), true), (at(6, 5, 0), true), (at(6, 23, 0), false), (at(5, 5, 0), false)] {
            assert_eq!(rate(&r, when).is_some(), limited, "{when}");
        }
        r.on = false;
        assert_eq!(rate(&r, at(5, 23, 0)), None);
    }

    #[test]
    fn reservations_add_up_to_the_rate() {
        let start = Instant::now() + Duration::from_secs(10);
        let mut due = None;
        let mut end = start;
        for _ in 0..100 {
            end = reserve(&mut due, start, 1 << 20, 10 << 20);
        }
        // 100 MB at 10 MB/s, less the burst.
        assert!((end - start).as_secs_f64() > 9.7 && (end - start).as_secs_f64() < 10.0);
        // After a long break only the burst can be made up for, not the whole break.
        let later = end + Duration::from_secs(3600);
        let next = reserve(&mut due, later, 10 << 20, 10 << 20);
        assert_eq!((next - later).as_millis(), 750);
    }

    #[test]
    fn a_wait_ends_when_the_limit_is_lifted_or_the_job_is_stopped() {
        let l = Limiter::default();
        let slow = SpeedLimit { on: true, kb_per_sec: 1, hours: None };
        l.configure(&slow);
        let began = Instant::now();
        std::thread::scope(|s| {
            let waiting = s.spawn(|| l.admit(1 << 20, &|| Ok(())));
            std::thread::sleep(Duration::from_millis(50));
            l.configure(&SpeedLimit::default());
            waiting.join().unwrap().unwrap();
        });
        l.configure(&slow);
        assert!(l.admit(1 << 20, &|| Err(crate::Error::Cancelled)).is_err());
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
