//! Sync state and run statistics in SQLite.

use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::plan::{Record, Records};
use crate::storage::{Control, Entry, Kind};
use crate::transfer::checkpoint::{Partial, Parts};
use parking_lot::{Condvar, Mutex};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

pub struct Db {
    conn: Mutex<Connection>,
}

/// New record of one root for one item.
pub struct NewRecord<'a> {
    pub root: &'a str,
    pub rel: &'a str,
    pub entry: &'a Entry,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RunRecord {
    pub job: String,
    pub job_name: String,
    /// Unix seconds.
    pub started: i64,
    pub finished: i64,
    pub automatic: bool,
    pub success: bool,
    pub summary: Text,
    pub files_processed: u64,
    pub files_copied: u64,
    pub bytes_processed: u64,
    pub bytes_copied: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Totals {
    pub runs: u64,
    pub files_processed: u64,
    pub files_copied: u64,
    pub bytes_processed: u64,
    pub bytes_copied: u64,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS roots(
    job TEXT NOT NULL, root TEXT NOT NULL, identity TEXT NOT NULL,
    PRIMARY KEY(job, root)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS state(
    job TEXT NOT NULL, key TEXT NOT NULL, root TEXT NOT NULL,
    rel TEXT NOT NULL, folder INTEGER NOT NULL, size INTEGER NOT NULL,
    mtime INTEGER NOT NULL, tag TEXT, version INTEGER NOT NULL,
    PRIMARY KEY(job, key, root)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS runs(
    id INTEGER PRIMARY KEY, job TEXT NOT NULL, job_name TEXT NOT NULL,
    started INTEGER NOT NULL, finished INTEGER NOT NULL,
    automatic INTEGER NOT NULL, success INTEGER NOT NULL, summary TEXT NOT NULL,
    files_processed INTEGER NOT NULL, files_copied INTEGER NOT NULL,
    bytes_processed INTEGER NOT NULL, bytes_copied INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS runs_started ON runs(started);
CREATE TABLE IF NOT EXISTS partial(
    job TEXT NOT NULL, root TEXT NOT NULL, key TEXT NOT NULL,
    temp TEXT NOT NULL, token TEXT NOT NULL, source TEXT NOT NULL,
    size INTEGER NOT NULL, part INTEGER NOT NULL, hashes BLOB NOT NULL,
    PRIMARY KEY(job, root, key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS parts(
    job TEXT NOT NULL, root TEXT NOT NULL, key TEXT NOT NULL,
    size INTEGER NOT NULL, mtime INTEGER NOT NULL, tag TEXT,
    part INTEGER NOT NULL, hashes BLOB NOT NULL,
    PRIMARY KEY(job, root, key)) WITHOUT ROWID;
";

const STORE: &str = "INSERT OR REPLACE INTO state VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)";

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        // Write-ahead logging survives a crash of the program at any point; a power failure
        // can at worst lose the most recent records, which only causes a new comparison.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Load the records of a job. `roots` holds root IDs with the identity of the place they
    /// point to now; records of a root that points somewhere else are ignored, because
    /// they would make every file look deleted. Nothing is written, so correcting a
    /// mistyped path brings the records back.
    pub fn load(&self, job: &str, roots: &[(String, String)]) -> Result<Records> {
        let conn = self.conn.lock();
        let valid = Self::valid_roots(&conn, job, roots)?;
        let mut out = Records::new();
        {
            let mut q =
                conn.prepare("SELECT key,root,rel,folder,size,mtime,tag,version FROM state WHERE job=?1")?;
            let mut rows = q.query([job])?;
            while let Some(r) = rows.next()? {
                let root: String = r.get(1)?;
                // Records of a folder that was removed from the job.
                let Some(i) = roots.iter().position(|(id, _)| *id == root) else { continue };
                if !valid[i] {
                    continue;
                }
                let rel: String = r.get(2)?;
                let rec = Record {
                    entry: Entry {
                        name: crate::storage::file_name(&rel).to_string(),
                        kind: if r.get::<_, bool>(3)? { Kind::Folder } else { Kind::File },
                        size: r.get::<_, i64>(4)? as u64,
                        mtime: r.get(5)?,
                        attrs: 0,
                        tag: r.get(6)?,
                    },
                    rel,
                    version: r.get(7)?,
                };
                out.entry(r.get(0)?).or_insert_with(|| vec![None; roots.len()])[i] = Some(rec);
            }
        }
        Ok(out)
    }

    fn valid_roots(conn: &Connection, job: &str, roots: &[(String, String)]) -> Result<Vec<bool>> {
        let mut q = conn.prepare("SELECT 1 FROM roots WHERE job=?1 AND root=?2 AND identity=?3")?;
        roots.iter().map(|(root, identity)| Ok(q.exists(params![job, root, identity])?)).collect()
    }

    /// Whether this folder has ever been synchronized by the job.
    pub fn knows_root(&self, job: &str, root: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached("SELECT 1 FROM state WHERE job=?1 AND root=?2 LIMIT 1")?;
        Ok(q.exists(params![job, root])?)
    }

    /// Whether the records describe this place.
    pub fn is_bound(&self, job: &str, root: &str, identity: &str) -> Result<bool> {
        let place = [(root.to_string(), identity.to_string())];
        Ok(Self::valid_roots(&self.conn.lock(), job, &place)? == [true])
    }

    /// What an item looked like in a folder after its last synchronization.
    pub fn seen(&self, job: &str, root: &str, identity: &str, key: &str) -> Result<Option<Entry>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached(
            "SELECT s.rel,s.folder,s.size,s.mtime,s.tag FROM state s
             JOIN roots r ON r.job=s.job AND r.root=s.root
             WHERE s.job=?1 AND s.key=?2 AND s.root=?3 AND r.identity=?4",
        )?;
        let found = q.query_row(params![job, key, root, identity], |r| {
            Ok(Entry {
                name: crate::storage::file_name(&r.get::<_, String>(0)?).to_string(),
                kind: if r.get(1)? { Kind::Folder } else { Kind::File },
                size: r.get::<_, i64>(2)? as u64,
                mtime: r.get(3)?,
                attrs: 0,
                tag: r.get(4)?,
            })
        });
        Ok(found.optional()?)
    }

    /// How many items were inside a folder after the last synchronization, at any depth.
    pub fn seen_inside(&self, job: &str, root: &str, identity: &str, key: &str) -> Result<u64> {
        let conn = self.conn.lock();
        // `0` is the character after `/`.
        let mut q = conn.prepare_cached(
            "SELECT COUNT(*) FROM state s JOIN roots r ON r.job=s.job AND r.root=s.root
             WHERE s.job=?1 AND s.key>?2 AND s.key<?3 AND s.root=?4 AND r.identity=?5",
        )?;
        let n: i64 = q.query_row(params![job, format!("{key}/"), format!("{key}0"), root, identity], |r| r.get(0))?;
        Ok(n as u64)
    }

    /// Called when synchronization starts: from now on the records describe these places.
    pub fn bind_roots(&self, job: &str, roots: &[(String, String)]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let valid = Self::valid_roots(&tx, job, roots)?;
        for ((root, identity), _) in roots.iter().zip(valid).filter(|(_, ok)| !ok) {
            tx.execute("DELETE FROM state WHERE job=?1 AND root=?2", params![job, root])?;
            tx.execute("DELETE FROM partial WHERE job=?1 AND root=?2", params![job, root])?;
            tx.execute("DELETE FROM parts WHERE job=?1 AND root=?2", params![job, root])?;
            tx.execute("INSERT OR REPLACE INTO roots VALUES(?1,?2,?3)", params![job, root, identity])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// A version number greater than any used by the job so far.
    pub fn next_version(&self, job: &str) -> Result<i64> {
        let max: i64 = self.conn.lock().query_row(
            "SELECT COALESCE(MAX(version),0) FROM state WHERE job=?1",
            [job],
            |r| r.get(0),
        )?;
        Ok(max + 1)
    }

    pub fn store_many<'a>(
        &self,
        job: &str,
        version: i64,
        items: impl Iterator<Item = (&'a str, &'a [NewRecord<'a>])>,
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut q = tx.prepare_cached(STORE)?;
            for (key, records) in items {
                for r in records {
                    q.execute(params![
                        job,
                        key,
                        r.root,
                        r.rel,
                        r.entry.kind == Kind::Folder,
                        r.entry.size as i64,
                        r.entry.mtime,
                        r.entry.tag,
                        version
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn forget<'a>(&self, job: &str, keys: impl Iterator<Item = &'a str>) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut q = tx.prepare_cached("DELETE FROM state WHERE job=?1 AND key=?2")?;
            let mut p = tx.prepare_cached("DELETE FROM parts WHERE job=?1 AND key=?2")?;
            for k in keys {
                q.execute(params![job, k])?;
                p.execute(params![job, k])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove_job(&self, job: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM state WHERE job=?1", [job])?;
        conn.execute("DELETE FROM roots WHERE job=?1", [job])?;
        conn.execute("DELETE FROM partial WHERE job=?1", [job])?;
        conn.execute("DELETE FROM parts WHERE job=?1", [job])?;
        Ok(())
    }

    // ------------------------------------------------------------ unfinished transfers

    pub fn partials(&self, job: &str) -> Result<Vec<Partial>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare("SELECT root,key,temp,token,source,size,part,hashes FROM partial WHERE job=?1")?;
        let rows = q.query_map([job], |r| {
            Ok(Partial {
                root: r.get(0)?,
                key: r.get(1)?,
                temp: r.get(2)?,
                token: r.get(3)?,
                source: r.get(4)?,
                size: r.get::<_, i64>(5)? as u64,
                part: r.get::<_, i64>(6)? as u64,
                hashes: Partial::unpack(&r.get::<_, Vec<u8>>(7)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_partial(&self, job: &str, p: &Partial) -> Result<()> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO partial VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![job, p.root, p.key, p.temp, p.token, p.source, p.size as i64, p.part as i64, Partial::pack(&p.hashes)],
        )?;
        Ok(())
    }

    pub fn remove_partial(&self, job: &str, root: &str, key: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM partial WHERE job=?1 AND root=?2 AND key=?3", params![job, root, key])?;
        Ok(())
    }

    /// What the parts of a large file look like, for the version that a folder has.
    pub fn parts(&self, job: &str, root: &str, key: &str) -> Result<Option<Parts>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare_cached("SELECT size,mtime,tag,part,hashes FROM parts WHERE job=?1 AND root=?2 AND key=?3")?;
        let found = q.query_row(params![job, root, key], |r| {
            Ok(Parts {
                size: r.get::<_, i64>(0)? as u64,
                mtime: r.get(1)?,
                tag: r.get(2)?,
                part: r.get::<_, i64>(3)? as u64,
                hashes: Partial::unpack(&r.get::<_, Vec<u8>>(4)?),
            })
        });
        Ok(found.optional()?)
    }

    pub fn save_parts(&self, job: &str, root: &str, key: &str, p: &Parts) -> Result<()> {
        self.conn.lock().execute(
            "INSERT OR REPLACE INTO parts VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![job, root, key, p.size as i64, p.mtime, p.tag, p.part as i64, Partial::pack(&p.hashes)],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ history

    pub fn add_run(&self, r: &RunRecord) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO runs(job,job_name,started,finished,automatic,success,summary,
             files_processed,files_copied,bytes_processed,bytes_copied)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                r.job,
                r.job_name,
                r.started,
                r.finished,
                r.automatic,
                r.success,
                r.summary.store(),
                r.files_processed as i64,
                r.files_copied as i64,
                r.bytes_processed as i64,
                r.bytes_copied as i64
            ],
        )?;
        Ok(())
    }

    /// Most recent runs first, optionally of one job.
    pub fn runs(&self, job: Option<&str>, limit: usize) -> Result<Vec<RunRecord>> {
        let conn = self.conn.lock();
        let mut q = conn.prepare(
            "SELECT job,job_name,started,finished,automatic,success,summary,
             files_processed,files_copied,bytes_processed,bytes_copied
             FROM runs WHERE ?1 IS NULL OR job=?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = q.query_map(params![job, limit as i64], |r| {
            Ok(RunRecord {
                job: r.get(0)?,
                job_name: r.get(1)?,
                started: r.get(2)?,
                finished: r.get(3)?,
                automatic: r.get(4)?,
                success: r.get(5)?,
                summary: Text::restore(&r.get::<_, String>(6)?),
                files_processed: r.get::<_, i64>(7)? as u64,
                files_copied: r.get::<_, i64>(8)? as u64,
                bytes_processed: r.get::<_, i64>(9)? as u64,
                bytes_copied: r.get::<_, i64>(10)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn last_success(&self, job: &str) -> Result<Option<i64>> {
        Ok(self.conn.lock().query_row(
            "SELECT MAX(finished) FROM runs WHERE job=?1 AND success=1",
            [job],
            |r| r.get(0),
        )?)
    }

    pub fn totals_since(&self, since: i64) -> Result<Totals> {
        Ok(self.conn.lock().query_row(
            "SELECT COUNT(*),COALESCE(SUM(files_processed),0),COALESCE(SUM(files_copied),0),
             COALESCE(SUM(bytes_processed),0),COALESCE(SUM(bytes_copied),0) FROM runs WHERE started>=?1",
            [since],
            |r| {
                Ok(Totals {
                    runs: r.get::<_, i64>(0)? as u64,
                    files_processed: r.get::<_, i64>(1)? as u64,
                    files_copied: r.get::<_, i64>(2)? as u64,
                    bytes_processed: r.get::<_, i64>(3)? as u64,
                    bytes_copied: r.get::<_, i64>(4)? as u64,
                })
            },
        )?)
    }
}

/// What happened to an item, to be written down.
enum Note {
    /// It is now the same on the folders with these IDs, where it has these paths.
    Synced(String, Vec<(String, String, Entry)>),
    /// It is gone everywhere.
    Gone(String),
}

/// Writes records in groups. A transaction for every file would take longer than copying a
/// small file does.
///
/// If the program is killed, the files of the last moment have no record. That is safe: they
/// are the same everywhere, and the next analysis notices just that.
pub struct Book<'a> {
    db: &'a Db,
    job: &'a str,
    version: i64,
    ctl: &'a Control,
    notes: Mutex<Vec<Note>>,
    /// Keeps the groups in order.
    writing: Mutex<()>,
    failed: Mutex<Option<Error>>,
    closed: Mutex<bool>,
    wake: Condvar,
}

/// Longest time until a record is written.
const DELAY: Duration = Duration::from_millis(100);
/// Beyond this, whoever adds a record has to help writing.
const MANY: usize = 2000;

impl<'a> Book<'a> {
    pub fn new(db: &'a Db, job: &'a str, version: i64, ctl: &'a Control) -> Self {
        Self {
            db,
            job,
            version,
            ctl,
            notes: Mutex::default(),
            writing: Mutex::default(),
            failed: Mutex::default(),
            closed: Mutex::default(),
            wake: Condvar::new(),
        }
    }

    pub fn synced(&self, key: &str, records: &[NewRecord]) {
        let own = records.iter().map(|r| (r.root.to_string(), r.rel.to_string(), r.entry.clone())).collect();
        self.add(Note::Synced(key.to_string(), own));
    }

    pub fn gone(&self, key: &str) {
        self.add(Note::Gone(key.to_string()));
    }

    fn add(&self, note: Note) {
        let full = {
            let mut notes = self.notes.lock();
            notes.push(note);
            notes.len() >= MANY
        };
        if full {
            self.write();
        }
    }

    /// Runs on a thread of its own until the book is closed.
    pub fn keep(&self) {
        let mut closed = self.closed.lock();
        while !*closed {
            self.wake.wait_for(&mut closed, DELAY);
            parking_lot::MutexGuard::unlocked(&mut closed, || self.write());
        }
    }

    /// Ends `keep`.
    pub fn stop(&self) {
        *self.closed.lock() = true;
        self.wake.notify_all();
    }

    /// Write what is left. Fails if anything could not be written since the beginning.
    pub fn close(&self) -> Result<()> {
        self.stop();
        self.write();
        self.failed.lock().take().map_or(Ok(()), Err)
    }

    fn write(&self) {
        let _one_at_a_time = self.writing.lock();
        let notes = std::mem::take(&mut *self.notes.lock());
        if notes.is_empty() {
            return;
        }
        if let Err(e) = self.db.write_notes(self.job, self.version, &notes) {
            self.failed.lock().get_or_insert(e);
            // Without records there is no point in going on.
            self.ctl.cancel();
        }
    }
}

impl Db {
    fn write_notes(&self, job: &str, version: i64, notes: &[Note]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut store = tx.prepare_cached(STORE)?;
            let mut forget = tx.prepare_cached("DELETE FROM state WHERE job=?1 AND key=?2")?;
            for n in notes {
                match n {
                    Note::Synced(key, records) => {
                        for (root, rel, e) in records {
                            let folder = e.kind == Kind::Folder;
                            store.execute(params![job, key, root, rel, folder, e.size as i64, e.mtime, e.tag, version])?;
                        }
                    }
                    Note::Gone(key) => {
                        forget.execute(params![job, key])?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_follow_the_identity_of_their_root() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("s.db")).unwrap();
        let ids = |a: &str| vec![("r1".to_string(), a.to_string()), ("r2".to_string(), "B".to_string())];
        assert!(db.load("j", &ids("A")).unwrap().is_empty());
        db.bind_roots("j", &ids("A")).unwrap();
        let e = Entry { name: "x".into(), kind: Kind::File, size: 5, mtime: -7, attrs: 0, tag: Some("t".into()) };
        let v = db.next_version("j").unwrap();
        let recs = [
            NewRecord { root: "r1", rel: "D/x", entry: &e },
            NewRecord { root: "r2", rel: "d/X", entry: &e },
        ];
        db.store_many("j", v, std::iter::once(("d/x", &recs[..]))).unwrap();
        assert_eq!(db.next_version("j").unwrap(), v + 1);

        let got = db.load("j", &ids("A")).unwrap();
        let r = got["d/x"][0].as_ref().unwrap();
        assert_eq!((r.rel.as_str(), &r.entry.tag, r.entry.mtime), ("D/x", &e.tag, -7));

        // One by one.
        assert_eq!(db.seen("j", "r1", "A", "d/x").unwrap(), Some(e.clone()));
        assert_eq!(db.seen("j", "r1", "A", "d").unwrap(), None);
        assert_eq!(db.seen("j", "r1", "A2", "d/x").unwrap(), None);
        assert_eq!((db.seen_inside("j", "r1", "A", "d").unwrap(), db.seen_inside("j", "r1", "A", "d/x").unwrap()), (1, 0));
        assert!(db.is_bound("j", "r1", "A").unwrap() && !db.is_bound("j", "r1", "A2").unwrap());

        // The first folder now points elsewhere: only its records disappear.
        let got = db.load("j", &ids("A2")).unwrap();
        assert!(got["d/x"][0].is_none() && got["d/x"][1].is_some());
        // Correcting the path before the next synchronization restores them.
        assert!(db.load("j", &ids("A")).unwrap()["d/x"][0].is_some());
        db.bind_roots("j", &ids("A2")).unwrap();
        assert!(db.load("j", &ids("A")).unwrap()["d/x"][0].is_none());
        db.forget("j", ["d/x"].into_iter()).unwrap();
        assert!(db.load("j", &ids("A2")).unwrap().is_empty());
    }

    #[test]
    fn records_are_written_in_groups_and_errors_are_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("s.db")).unwrap();
        let ids = vec![("r1".to_string(), "A".to_string())];
        db.bind_roots("j", &ids).unwrap();
        let e = Entry { name: "x".into(), kind: Kind::File, size: 5, mtime: 7, attrs: 0, tag: None };
        let ctl = Control::default();
        let book = Book::new(&db, "j", 1, &ctl);
        std::thread::scope(|s| {
            s.spawn(|| book.keep());
            for n in 0..5000 {
                let rel = format!("f{n}");
                book.synced(&rel, &[NewRecord { root: "r1", rel: &rel, entry: &e }]);
            }
            // Later notes win over earlier ones.
            book.gone("f0");
            // They are there soon, without waiting for the end.
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while db.load("j", &ids).unwrap().len() != 4999 {
                assert!(std::time::Instant::now() < end, "{}", db.load("j", &ids).unwrap().len());
                std::thread::sleep(Duration::from_millis(5));
            }
            book.close().unwrap();
        });
        assert!(!ctl.is_cancelled());

        db.conn.lock().execute_batch("CREATE TRIGGER t BEFORE INSERT ON state BEGIN SELECT RAISE(ABORT, 'full'); END").unwrap();
        let book = Book::new(&db, "j", 2, &ctl);
        book.synced("y", &[NewRecord { root: "r1", rel: "y", entry: &e }]);
        assert!(book.close().unwrap_err().to_string().contains("full"));
        assert!(ctl.is_cancelled(), "the others have to stop too");
    }
}
