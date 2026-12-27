//! Event log: a bounded list in memory for the log window and an optional file.

use crate::i18n::Text;
use crate::model::{AppSettings, LogLevel};
use crate::text;
use chrono::{DateTime, Local};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// After this time the file is opened again: another OneSync may have started a new one.
const REOPEN: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub id: u64,
    /// Unix milliseconds.
    pub time: i64,
    pub level: LogLevel,
    pub text: String,
}

/// A line as it is kept: in no particular language yet.
struct Kept {
    id: u64,
    time: i64,
    level: LogLevel,
    text: Text,
}

/// The file while lines are written. Opening it for every line would hold up the copying of
/// many small files.
struct Open {
    file: File,
    bytes: u64,
    since: Instant,
}

struct Inner {
    lines: VecDeque<Kept>,
    next: u64,
    keep: usize,
    level: LogLevel,
    to_file: bool,
    max_bytes: u64,
    path: PathBuf,
    open: Option<Open>,
}

pub struct Logger(Mutex<Inner>);

impl Logger {
    pub fn new(path: PathBuf, s: &AppSettings) -> Self {
        let l = Logger(Mutex::new(Inner {
            lines: VecDeque::new(),
            next: 1,
            keep: 0,
            level: s.log_level,
            to_file: false,
            max_bytes: 0,
            path,
            open: None,
        }));
        l.configure(s);
        l
    }

    pub fn configure(&self, s: &AppSettings) {
        let mut l = self.0.lock();
        l.keep = s.log_items.clamp(10, 100_000);
        l.level = s.log_level;
        l.to_file = s.log_to_file;
        l.max_bytes = s.log_max_mb.max(1) * 1024 * 1024;
        l.open = None;
    }

    pub fn path(&self) -> PathBuf {
        self.0.lock().path.clone()
    }

    pub fn set_path(&self, path: PathBuf) {
        let mut l = self.0.lock();
        l.path = path;
        l.open = None;
    }

    pub fn add(&self, level: LogLevel, text: impl Into<Text>) {
        let mut l = self.0.lock();
        if level < l.level {
            return;
        }
        let text = text.into();
        let now = Local::now();
        if l.to_file {
            let _ = l.append(&format!("{}{}\n", stamp(now), one_line(&text)));
        }
        let line = Kept { id: l.next, time: now.timestamp_millis(), level, text };
        l.next += 1;
        l.lines.push_back(line);
        while l.lines.len() > l.keep {
            l.lines.pop_front();
        }
    }

    /// A line about a job, which begins with its name.
    pub fn job(&self, level: LogLevel, job: &str, text: impl Into<Text>) {
        self.add(level, text!("log.job", job = job, text = text.into()));
    }

    /// Lines newer than `after`, in the current language.
    pub fn since(&self, after: u64) -> Vec<Line> {
        let l = self.0.lock();
        let new = l.lines.iter().filter(|l| l.id > after);
        new.map(|l| Line { id: l.id, time: l.time, level: l.level, text: one_line(&l.text) }).collect()
    }

    pub fn clear(&self) {
        self.0.lock().lines.clear();
    }

    pub fn delete_file(&self) -> std::io::Result<()> {
        let mut l = self.0.lock();
        l.open = None;
        match fs::remove_file(&l.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// How a line begins, in the file and on the console: `[12/27/2026 11:42 PM]  `. The log in the
/// window looks the same, see `main.js`.
pub fn stamp(time: DateTime<Local>) -> String {
    time.format("[%m/%d/%Y %I:%M %p]  ").to_string()
}

/// One event, one line: file names may contain anything on other systems.
fn one_line(text: &Text) -> String {
    text.to_string().chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

impl Inner {
    fn append(&mut self, text: &str) -> std::io::Result<()> {
        let usable = |o: &Open| o.since.elapsed() < REOPEN && o.bytes <= self.max_bytes;
        let mut open = match self.open.take().filter(usable) {
            Some(open) => open,
            None => {
                if fs::metadata(&self.path).is_ok_and(|m| m.len() > self.max_bytes) {
                    fs::rename(&self.path, self.path.with_extension("old.log"))?;
                }
                let file = OpenOptions::new().create(true).append(true).open(&self.path)?;
                Open { bytes: file.metadata()?.len(), file, since: Instant::now() }
            }
        };
        open.file.write_all(text.as_bytes())?;
        open.bytes += text.len() as u64;
        self.open = Some(open);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_limits_and_file() {
        let d = tempfile::tempdir().unwrap();
        let s = AppSettings { log_items: 10, log_level: LogLevel::Warning, ..Default::default() };
        let l = Logger::new(d.path().join("x.log"), &s);
        l.add(LogLevel::Brief, "hidden");
        for i in 0..20 {
            l.add(LogLevel::Error, format!("line {i}\nforged"));
        }
        let lines = l.since(0);
        assert_eq!((lines.len(), lines[9].text.as_str()), (10, "line 19 forged"));
        assert_eq!(l.since(lines[8].id).len(), 1);
        assert_eq!(fs::read_to_string(l.path()).unwrap().lines().count(), 20);
    }

    #[test]
    fn a_full_file_is_kept_and_a_new_one_started() {
        let d = tempfile::tempdir().unwrap();
        let l = Logger::new(d.path().join("x.log"), &AppSettings { log_max_mb: 1, ..Default::default() });
        let long = "x".repeat(300_000);
        for _ in 0..5 {
            l.add(LogLevel::Brief, long.as_str());
        }
        let lines = |name: &str| fs::read_to_string(d.path().join(name)).unwrap().lines().count();
        assert_eq!((lines("x.old.log"), lines("x.log")), (4, 1));
        // Deleted while it is in use, and written again.
        l.delete_file().unwrap();
        l.add(LogLevel::Brief, "new");
        assert_eq!(lines("x.log"), 1);
    }

    #[test]
    fn lines_begin_with_date_and_time() {
        use chrono::TimeZone;
        let at = |h, m| stamp(Local.with_ymd_and_hms(2026, 12, 27, h, m, 5).unwrap());
        assert_eq!((at(23, 42), at(0, 7)), ("[12/27/2026 11:42 PM]  ".into(), "[12/27/2026 12:07 AM]  ".into()));
    }
}
