//! Event log: the latest messages in memory for the log window, and all of them in an SQLite
//! database of their own.

use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::model::{AppSettings, LogLevel};
use crate::text;
use chrono::{DateTime, Local};
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Name of the database.
pub const FILE: &str = "onesync-log.db";

/// So many messages stay in memory at least. The window shows fewer, but the command line reads
/// them from here, and must not miss any.
const KEEP: usize = 2000;
/// Longest time until a message is written. A transaction for every message would hold up the
/// copying of many small files.
const DELAY: Duration = Duration::from_millis(100);
/// If the database cannot be written, the next attempt comes with the next message, or after this
/// time.
const RETRY: Duration = Duration::from_secs(5);
/// So many messages wait for that at most.
const WAITING: usize = 10_000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS log(
    id INTEGER PRIMARY KEY, time INTEGER NOT NULL, level TEXT NOT NULL, text TEXT NOT NULL);
";

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub id: u64,
    /// Unix milliseconds.
    pub time: i64,
    pub level: LogLevel,
    pub text: String,
}

/// A line as it is kept in memory: in no particular language yet.
struct Kept {
    id: u64,
    time: i64,
    level: LogLevel,
    text: Text,
}

/// A line as it is stored: in the words of the time when it was written.
struct Stored {
    time: i64,
    level: LogLevel,
    text: String,
}

struct Inner {
    lines: VecDeque<Kept>,
    next: u64,
    keep: usize,
    level: LogLevel,
    path: PathBuf,
}

impl Inner {
    fn push(&mut self, time: i64, level: LogLevel, text: Text) {
        self.lines.push_back(Kept { id: self.next, time, level, text });
        self.next += 1;
        while self.lines.len() > self.keep {
            self.lines.pop_front();
        }
    }
}

/// What the thread that writes the database is asked to do, in this order.
enum Order {
    Store(Stored),
    Move(PathBuf),
    Flush(SyncSender<()>),
}

pub struct Logger {
    inner: Arc<Mutex<Inner>>,
    /// Both are only `None` while the logger is dropped.
    orders: Option<Sender<Order>>,
    writer: Option<JoinHandle<()>>,
}

impl Logger {
    pub fn new(path: PathBuf, s: &AppSettings) -> Self {
        let inner = Inner { lines: VecDeque::new(), next: 1, keep: KEEP, level: s.log_level, path: path.clone() };
        let inner = Arc::new(Mutex::new(inner));
        let (orders, received) = mpsc::channel();
        let shown = inner.clone();
        let writer = std::thread::spawn(move || Book { path, conn: None, waiting: VecDeque::new(), failed: false }.keep(&received, &shown));
        let l = Logger { inner, orders: Some(orders), writer: Some(writer) };
        l.configure(s);
        l
    }

    pub fn configure(&self, s: &AppSettings) {
        let mut l = self.inner.lock();
        l.keep = s.log_items.clamp(KEEP, 100_000);
        l.level = s.log_level;
    }

    /// Where the database is, or will be as soon as there is something to store.
    pub fn path(&self) -> PathBuf {
        self.inner.lock().path.clone()
    }

    pub fn set_path(&self, path: PathBuf) {
        let mut l = self.inner.lock();
        l.path = path.clone();
        self.order(Order::Move(path));
    }

    fn order(&self, order: Order) {
        if let Some(o) = &self.orders {
            let _ = o.send(order);
        }
    }

    pub fn add(&self, level: LogLevel, text: impl Into<Text>) {
        // Locked until it is handed over, so that the order is the same everywhere.
        let mut l = self.inner.lock();
        if level < l.level {
            return;
        }
        let text = text.into();
        let time = Local::now().timestamp_millis();
        self.order(Order::Store(Stored { time, level, text: one_line(&text) }));
        l.push(time, level, text);
    }

    /// A line about a job, which begins with its name.
    pub fn job(&self, level: LogLevel, job: &str, text: impl Into<Text>) {
        self.add(level, text!("log.job", job = job, text = text.into()));
    }

    /// Lines newer than `after`, in the current language.
    pub fn since(&self, after: u64) -> Vec<Line> {
        let l = self.inner.lock();
        let new = l.lines.iter().filter(|l| l.id > after);
        new.map(|l| Line { id: l.id, time: l.time, level: l.level, text: one_line(&l.text) }).collect()
    }

    /// Forgets the lines in memory. The database keeps them.
    pub fn clear(&self) {
        self.inner.lock().lines.clear();
    }

    /// Returns when everything up to now is in the database, or could not be written. Necessary
    /// before the program ends without dropping this.
    pub fn flush(&self) {
        let (done, wait) = mpsc::sync_channel(1);
        self.order(Order::Flush(done));
        let _ = wait.recv_timeout(Duration::from_secs(10));
    }

    /// Writes everything that is stored into a text file, the oldest message first. Returns
    /// whether there was anything.
    pub fn export(&self, to: &Path) -> Result<bool> {
        self.flush();
        let path = self.path();
        if !path.is_file() {
            return Ok(false);
        }
        let (sql, io) = (|e| Error::other(trouble(&e)), |e| Error::io(e, to.display()));
        let conn = open(&path).map_err(sql)?;
        let mut q = conn.prepare("SELECT time,text FROM log ORDER BY id").map_err(sql)?;
        let mut rows = q.query([]).map_err(sql)?;
        let mut out = BufWriter::new(File::create(to).map_err(io)?);
        // Tells the text editor that this is UTF-8.
        out.write_all("\u{feff}".as_bytes()).map_err(io)?;
        let mut any = false;
        while let Some(r) = rows.next().map_err(sql)? {
            let time = DateTime::from_timestamp_millis(r.get(0).map_err(sql)?).unwrap_or_default();
            let text: String = r.get(1).map_err(sql)?;
            writeln!(out, "{}{text}", stamp(time.with_timezone(&Local))).map_err(io)?;
            any = true;
        }
        out.flush().map_err(io)?;
        Ok(any)
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        // The writer ends when nobody can ask it for anything any more.
        self.orders = None;
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
    }
}

/// How a line begins, on the console and in the text editor: `[12/27/2026 11:42 PM]  `. The log
/// in the window looks the same, see `main.js`.
pub fn stamp(time: DateTime<Local>) -> String {
    time.format("[%m/%d/%Y %I:%M %p]  ").to_string()
}

/// One event, one line: file names may contain anything on other systems.
fn one_line(text: &Text) -> String {
    text.to_string().chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn trouble(e: &rusqlite::Error) -> Text {
    text!("log.item", path = Text::key("window.log"), text = e.to_string())
}

fn name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Verbose => "verbose",
        LogLevel::Brief => "brief",
        LogLevel::Warning => "warning",
        LogLevel::Error => "error",
    }
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    // The program and the command line may write at the same time.
    conn.busy_timeout(Duration::from_secs(5))?;
    // Quicker, but not possible everywhere, such as in some folders of other computers.
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

/// Writes the database, on a thread of its own. Trouble with it never stops the program.
struct Book {
    path: PathBuf,
    /// Opened with the first message.
    conn: Option<Connection>,
    waiting: VecDeque<Stored>,
    failed: bool,
}

impl Book {
    /// Until the logger is dropped.
    fn keep(mut self, orders: &Receiver<Order>, shown: &Mutex<Inner>) {
        loop {
            let mut due = (!self.waiting.is_empty()).then(|| Instant::now() + RETRY);
            let (mut flushed, mut moved, mut last) = (None, None, false);
            while due.is_none_or(|at| Instant::now() < at) {
                let order = match due {
                    Some(at) => orders.recv_timeout(at.saturating_duration_since(Instant::now())),
                    None => orders.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match order {
                    Ok(Order::Store(s)) => {
                        self.waiting.push_back(s);
                        let soon = Instant::now() + DELAY;
                        due = Some(due.map_or(soon, |at| at.min(soon)));
                        continue;
                    }
                    Ok(Order::Move(to)) => moved = Some(to),
                    Ok(Order::Flush(done)) => flushed = Some(done),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => last = true,
                }
                break;
            }
            self.write(shown);
            if let Some(to) = moved {
                (self.path, self.conn) = (to, None);
            }
            if let Some(done) = flushed {
                let _ = done.send(());
            }
            if last {
                return;
            }
        }
    }

    fn write(&mut self, shown: &Mutex<Inner>) {
        match self.store() {
            Ok(()) => {
                self.waiting.clear();
                self.failed = false;
            }
            Err(e) => {
                self.conn = None;
                let too_many = self.waiting.len().saturating_sub(WAITING);
                self.waiting.drain(..too_many);
                // Said once, and only in the window: the database is what does not work.
                let mut l = shown.lock();
                if !std::mem::replace(&mut self.failed, true) && l.level <= LogLevel::Warning {
                    l.push(Local::now().timestamp_millis(), LogLevel::Warning, trouble(&e));
                }
            }
        }
    }

    fn store(&mut self) -> rusqlite::Result<()> {
        if self.waiting.is_empty() {
            return Ok(());
        }
        let conn = match &mut self.conn {
            Some(c) => c,
            none => none.insert(open(&self.path)?),
        };
        let tx = conn.transaction()?;
        {
            let mut q = tx.prepare_cached("INSERT INTO log(time,level,text) VALUES(?1,?2,?3)")?;
            for s in &self.waiting {
                q.execute(params![s.time, name(s.level), s.text])?;
            }
        }
        tx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn logger(dir: &Path, level: LogLevel) -> Logger {
        Logger::new(dir.join(FILE), &AppSettings { log_level: level, ..Default::default() })
    }

    fn stored(path: &Path) -> Vec<(String, String)> {
        let conn = Connection::open(path).unwrap();
        let mut q = conn.prepare("SELECT level,text FROM log ORDER BY id").unwrap();
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    #[test]
    fn memory_is_limited_and_the_database_keeps_everything() {
        let d = tempfile::tempdir().unwrap();
        let l = logger(d.path(), LogLevel::Warning);
        l.add(LogLevel::Brief, "hidden");
        l.flush();
        assert!(!l.path().exists(), "nothing to store yet");
        for i in 0..KEEP + 500 {
            l.add(if i == 0 { LogLevel::Warning } else { LogLevel::Error }, format!("line {i}\nforged"));
        }
        let lines = l.since(0);
        assert_eq!((lines.len(), lines[KEEP - 1].text.as_str()), (KEEP, "line 2499 forged"));
        assert_eq!(l.since(lines[KEEP - 2].id).len(), 1);
        l.clear();
        assert!(l.since(0).is_empty());
        l.flush();
        let all = stored(&l.path());
        assert_eq!((all.len(), &all[0], &all[2499]), (
            2500,
            &("warning".to_string(), "line 0 forged".to_string()),
            &("error".to_string(), "line 2499 forged".to_string()),
        ));
    }

    #[test]
    fn messages_are_stored_soon_and_at_the_latest_at_the_end() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(FILE);
        let l = logger(d.path(), LogLevel::Brief);
        l.add(LogLevel::Brief, "one");
        let end = Instant::now() + Duration::from_secs(10);
        while !path.exists() || Connection::open(&path).unwrap().query_row("SELECT COUNT(*) FROM log", [], |r| r.get(0)) != Ok(1) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        l.add(LogLevel::Brief, "two");
        drop(l);
        // The next start goes on in the same database.
        let l = logger(d.path(), LogLevel::Brief);
        assert!(l.since(0).is_empty());
        l.add(LogLevel::Brief, "three");
        drop(l);
        let texts: Vec<_> = stored(&path).into_iter().map(|(_, t)| t).collect();
        assert_eq!(texts, ["one", "two", "three"]);
    }

    #[test]
    fn two_programs_write_the_same_database() {
        let d = tempfile::tempdir().unwrap();
        let both = [logger(d.path(), LogLevel::Brief), logger(d.path(), LogLevel::Brief)];
        std::thread::scope(|s| {
            for l in &both {
                s.spawn(move || {
                    for n in 0..50 {
                        l.add(LogLevel::Brief, format!("{n}"));
                        std::thread::sleep(Duration::from_millis(5));
                    }
                });
            }
        });
        let path = both[0].path();
        assert!(both.iter().all(|l| l.since(0).len() == 50), "no warning");
        drop(both);
        assert_eq!(stored(&path).len(), 100);
    }

    #[test]
    fn another_folder_is_used_from_then_on() {
        let d = tempfile::tempdir().unwrap();
        let l = logger(d.path(), LogLevel::Brief);
        l.add(LogLevel::Brief, "here");
        let (first, second) = (l.path(), d.path().join("other.db"));
        l.set_path(second.clone());
        l.add(LogLevel::Brief, "there");
        l.flush();
        assert_eq!(l.path(), second);
        assert_eq!((stored(&first)[0].1.as_str(), stored(&second)[0].1.as_str()), ("here", "there"));
    }

    #[test]
    fn trouble_is_told_once_and_nothing_is_lost() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(FILE);
        fs::create_dir(&path).unwrap(); // In the way.
        let l = logger(d.path(), LogLevel::Brief);
        l.add(LogLevel::Brief, "one");
        l.flush();
        l.add(LogLevel::Brief, "two");
        l.flush();
        let lines = l.since(0);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[1].level == LogLevel::Warning && lines[1].text.starts_with("Event log: "), "{lines:?}");
        fs::remove_dir(&path).unwrap();
        l.flush();
        assert_eq!(stored(&path).iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(l.since(0).len(), 3);
    }

    #[test]
    fn the_text_file_has_every_message() {
        let d = tempfile::tempdir().unwrap();
        let (l, file) = (logger(d.path(), LogLevel::Brief), d.path().join("log.txt"));
        assert!(!l.export(&file).unwrap() && !file.exists());
        l.add(LogLevel::Brief, "Fotos ছবি");
        l.clear();
        l.add(LogLevel::Error, "last");
        assert!(l.export(&file).unwrap());
        let text = fs::read_to_string(&file).unwrap();
        let lines: Vec<_> = text.strip_prefix('\u{feff}').unwrap().lines().collect();
        let today = stamp(Local::now())[..12].to_string();
        assert!(lines.len() == 2 && lines[0].starts_with(&today) && lines[0].ends_with("]  Fotos ছবি") && lines[1].ends_with("]  last"), "{text}");
    }

    #[test]
    fn lines_begin_with_date_and_time() {
        use chrono::TimeZone;
        let at = |h, m| stamp(Local.with_ymd_and_hms(2026, 12, 27, h, m, 5).unwrap());
        assert_eq!((at(23, 42), at(0, 7)), ("[12/27/2026 11:42 PM]  ".into(), "[12/27/2026 12:07 AM]  ".into()));
    }
}