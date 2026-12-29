//! Locks against simultaneous runs: one per job on this computer, and optional ones in the
//! synchronized folders that other computers respect.

use crate::error::{Error, Result};
use crate::text;
use crate::storage::{Control, Entry, Kind, SharedStorage, Storage, SERVICE_DIR};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, TryLockError};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Released by the system even if the program crashes.
pub struct ProcessLock(#[allow(dead_code)] File);

impl ProcessLock {
    /// Whether anybody has it, including this program.
    pub fn is_held(dir: &Path, job: &str) -> bool {
        // This has it itself for a moment, which `acquire` puts up with.
        File::open(dir.join(format!("{job}.lock"))).is_ok_and(|f| matches!(f.try_lock_shared(), Err(TryLockError::WouldBlock)))
    }

    pub fn acquire(dir: &Path, job: &str) -> Result<Self> {
        fs::create_dir_all(dir).map_err(|e| Error::io(e, dir.display()))?;
        let path = dir.join(format!("{job}.lock"));
        let f = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| Error::io(e, path.display()))?;
        let end = Instant::now() + Duration::from_millis(200);
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(Self(f)),
                Err(TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
                Err(TryLockError::WouldBlock) => return Err(Error::other(text!("error.other_process"))),
                Err(TryLockError::Error(e)) => return Err(Error::io(e, path.display())),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct LockFile {
    id: String,
    owner: String,
    /// Changes with every renewal, so that no clocks need to be compared.
    beat: u64,
}

const LOCK: &str = "lock.json";

fn lock_path() -> String {
    format!("{SERVICE_DIR}/{LOCK}")
}

fn read(st: &dyn Storage) -> Result<Option<LockFile>> {
    if st.stat(&lock_path())?.is_none() {
        return Ok(None);
    }
    let mut text = String::new();
    match st.read(&lock_path(), None, &Control::default()) {
        Ok(r) => {
            let _ = std::io::Read::read_to_string(&mut std::io::Read::take(r.data, 4096), &mut text);
        }
        Err(Error::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    }
    // A half-written lock still means that somebody is there.
    Ok(Some(serde_json::from_str(&text).unwrap_or(LockFile {
        id: String::new(),
        owner: "another computer".into(),
        beat: 0,
    })))
}

fn write(st: &dyn Storage, lock: &LockFile) -> Result<()> {
    let text = serde_json::to_string(lock).map_err(|e| Error::other(e.to_string()))?;
    let meta = Entry {
        name: LOCK.into(),
        kind: Kind::File,
        size: text.len() as u64,
        mtime: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
        attrs: 0,
        tag: None,
    };
    st.create_dir_all(SERVICE_DIR)?;
    st.hide(SERVICE_DIR);
    st.write(&lock_path(), &mut text.as_bytes(), &meta, &Control::default()).map(|_| ())
}

/// Locks on all roots of a job, renewed in the background and removed on drop.
pub struct FolderLocks {
    roots: Vec<SharedStorage>,
    id: String,
    stop: Option<Sender<()>>,
    renewer: Option<JoinHandle<()>>,
}

impl FolderLocks {
    /// `check` seconds between attempts; a lock that shows no sign of life for `max`
    /// seconds is taken over.
    pub fn acquire(roots: &[SharedStorage], check: u64, max: u64, ctl: &Control) -> Result<Self> {
        let max = max.max(2);
        let mut lock = LockFile {
            id: uuid::Uuid::new_v4().to_string(),
            owner: crate::vars::computer_name(),
            beat: 0,
        };
        // Always in the same order, so that two computers cannot block each other.
        let mut ordered = roots.to_vec();
        ordered.sort_by_key(|r| r.display().to_lowercase());
        let mut held = Self { roots: Vec::new(), id: lock.id.clone(), stop: None, renewer: None };
        for st in ordered {
            let mut seen: Option<(LockFile, Instant)> = None;
            loop {
                ctl.check()?;
                match read(&*st)? {
                    None => {}
                    Some(l) if l.id == lock.id => break,
                    Some(l) => {
                        let since = match &seen {
                            Some((s, t)) if *s == l => *t,
                            _ => {
                                let now = Instant::now();
                                seen = Some((l, now));
                                now
                            }
                        };
                        if since.elapsed() < Duration::from_secs(max) {
                            pause(ctl, Duration::from_secs(check.clamp(1, max)))?;
                            continue;
                        }
                    }
                }
                write(&*st, &lock)?;
                // The next pass confirms that nobody else wrote at the same moment.
                pause(ctl, Duration::from_millis(50))?;
            }
            held.roots.push(st);
        }
        let (stop, stopped) = mpsc::channel();
        let targets = held.roots.clone();
        held.stop = Some(stop);
        held.renewer = Some(std::thread::spawn(move || {
            while stopped.recv_timeout(Duration::from_secs((max / 3).max(1))) == Err(RecvTimeoutError::Timeout) {
                lock.beat += 1;
                for st in &targets {
                    let _ = write(&**st, &lock);
                }
            }
        }));
        Ok(held)
    }
}

impl Drop for FolderLocks {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(r) = self.renewer.take() {
            let _ = r.join();
        }
        for st in &self.roots {
            if matches!(read(&**st), Ok(Some(l)) if l.id == self.id) {
                let _ = st.delete_file(&lock_path());
            }
        }
    }
}

fn pause(ctl: &Control, time: Duration) -> Result<()> {
    let end = Instant::now() + time;
    while Instant::now() < end {
        ctl.check()?;
        std::thread::sleep(Duration::from_millis(50).min(time));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::local::LocalStorage;
    use std::sync::Arc;

    #[test]
    fn second_client_waits_and_abandoned_locks_expire() {
        let d = tempfile::tempdir().unwrap();
        let roots: Vec<SharedStorage> = vec![Arc::new(LocalStorage::new(d.path().to_str().unwrap()).unwrap())];
        let ctl = Control::default();
        let first = FolderLocks::acquire(&roots, 1, 3, &ctl).unwrap();
        std::thread::scope(|s| {
            let waiting = s.spawn(|| FolderLocks::acquire(&roots, 1, 3, &ctl).map(|_| Instant::now()));
            // Longer than the expiry: renewal has to keep the lock alive.
            std::thread::sleep(Duration::from_secs(5));
            let released = Instant::now();
            drop(first);
            assert!(waiting.join().unwrap().unwrap() > released);
        });
        assert!(read(&*roots[0]).unwrap().is_none());

        write(&*roots[0], &LockFile { id: "dead".into(), owner: "x".into(), beat: 1 }).unwrap();
        let t = Instant::now();
        drop(FolderLocks::acquire(&roots, 1, 2, &ctl).unwrap());
        assert!(t.elapsed() >= Duration::from_secs(2));
    }

    #[test]
    fn one_process_per_job() {
        let d = tempfile::tempdir().unwrap();
        let a = ProcessLock::acquire(d.path(), "j").unwrap();
        assert!(ProcessLock::acquire(d.path(), "j").is_err());
        assert!(ProcessLock::acquire(d.path(), "k").is_ok());
        assert!(ProcessLock::is_held(d.path(), "j") && !ProcessLock::is_held(d.path(), "k"));
        assert!(!ProcessLock::is_held(d.path(), "missing") && !d.path().join("missing.lock").exists());
        drop(a);
        assert!(!ProcessLock::is_held(d.path(), "j"));
        assert!(ProcessLock::acquire(d.path(), "j").is_ok());
    }

    /// Somebody who only looks must not keep others from working.
    #[test]
    fn looking_does_not_get_in_the_way() {
        let d = tempfile::tempdir().unwrap();
        let end = Instant::now() + Duration::from_secs(1);
        std::thread::scope(|s| {
            s.spawn(|| while Instant::now() < end { ProcessLock::is_held(d.path(), "j"); });
            while Instant::now() < end {
                ProcessLock::acquire(d.path(), "j").unwrap();
            }
        });
    }
}
