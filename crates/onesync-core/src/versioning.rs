//! Keeping old versions of replaced and deleted files, and cleaning them up later.
//!
//! Layout: `_ONESYNC/Versioning/{Deleted|Modified}/<time of the run>/<original path>`.

use crate::error::{Error, Result};
use crate::model::{KeepIn, Retention, VersionPolicy};
use crate::storage::local::{supports_recycle_bin, LocalStorage};
use crate::text;
use crate::storage::{file_name, join, parent, temp_name, Control, Entry, Folders, Kind, Storage, Tap, SERVICE_DIR};
use chrono::{DateTime, Duration, Local, NaiveDateTime, TimeZone};

const STAMP: &str = "%Y-%m-%d_%H-%M-%S";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Deleted,
    Modified,
}

impl Reason {
    fn folder(self) -> &'static str {
        match self {
            Reason::Deleted => "Deleted",
            Reason::Modified => "Modified",
        }
    }
}

/// Where a file went, so that a failed replacement can be undone.
#[derive(Debug, PartialEq)]
pub enum Retired {
    /// Still in place; the caller overwrites it or deletes it.
    InPlace,
    MovedTo(String),
    /// Still in place, and there is a copy with this name.
    CopiedTo(String),
    Gone,
}

pub struct Archive<'a> {
    pub policy: &'a VersionPolicy,
    pub reason: Reason,
    pub started: DateTime<Local>,
    pub job_name: &'a str,
}

impl Archive<'_> {
    fn stamp(&self) -> String {
        self.started.format(STAMP).to_string()
    }

    fn sync_folder_base(&self) -> String {
        format!("{SERVICE_DIR}/Versioning/{}", self.reason.folder())
    }

    fn custom_base(&self) -> String {
        let name: String = self
            .job_name
            .chars()
            .map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '_' } else { c })
            .collect();
        format!("OneSync {}/{}", name.trim().trim_end_matches('.'), self.reason.folder())
    }

    /// Save the current version of `rel` before it is replaced or deleted. `folders` are those
    /// of the storage.
    pub fn retire(&self, st: &dyn Storage, rel: &str, entry: &Entry, ctl: &Control, folders: &Folders) -> Result<Retired> {
        match self.policy.keep {
            KeepIn::Nowhere => Ok(Retired::InPlace),
            KeepIn::SyncFolder => self.to_sync_folder(st, rel, folders),
            KeepIn::RecycleBin => {
                let plain = st.local_path("").and_then(|_| LocalStorage::new(&st.display()).ok());
                match plain.map(|l| l.plain_path(rel)).filter(|p| supports_recycle_bin(p)) {
                    // Never fall through to a permanent deletion.
                    Some(p) if trash::delete(&p).is_ok() => Ok(Retired::Gone),
                    _ => match st.stat(rel)? {
                        Some(_) => self.to_sync_folder(st, rel, folders),
                        None => Ok(Retired::Gone),
                    },
                }
            }
            KeepIn::Custom => {
                let target = LocalStorage::new(&self.policy.folder)?;
                target.create_root()?;
                let to = free_name(&target, &format!("{}/{}/{rel}", self.custom_base(), self.stamp()))?;
                target.create_dir_all(parent(&to))?;
                let mut data = Tap::uncounted(st.read(rel, Some(entry), ctl)?.data, ctl);
                // Under another name until it is complete, so that a version that was only
                // half saved never looks like a good one.
                let temp = join(parent(&to), &temp_name(self.job_name));
                if let Err(e) = target.write(&temp, &mut data, entry, ctl).and_then(|_| target.rename(&temp, &to)) {
                    let _ = target.delete_file(&temp);
                    return Err(e);
                }
                match target.stat(&to)? {
                    Some(e) if e.size == entry.size => Ok(Retired::InPlace),
                    _ => Err(Error::other(text!("error.version_not_saved", path = rel))),
                }
            }
        }
    }

    fn to_sync_folder(&self, st: &dyn Storage, rel: &str, folders: &Folders) -> Result<Retired> {
        let wanted = format!("{}/{}/{rel}", self.sync_folder_base(), self.stamp());
        let dir = parent(&wanted);
        // Where a new version replaces the old one all at once, there is no need to take the old
        // one away before.
        let stays = self.reason == Reason::Modified && st.caps().atomic_write;
        let save = |to: &str| match stays && st.copy_new(rel, to)? {
            true => Ok(Retired::CopiedTo(to.into())),
            false => st.rename_new(rel, to).map(|()| Retired::MovedTo(to.into())),
        };
        for n in 1..1000 {
            let to = numbered(&wanted, n);
            if folders.make(st, dir)? {
                st.hide(SERVICE_DIR);
            }
            // Never over an older version.
            let mut saved = save(&to);
            if matches!(saved, Err(Error::NotFound(_))) {
                // Somebody has cleaned up in the meantime.
                folders.forget(dir);
                folders.make(st, dir)?;
                saved = save(&to);
            }
            if !matches!(saved, Err(Error::Stale(_))) {
                return saved;
            }
        }
        Err(Error::other(text!("error.no_free_name", path = wanted)))
    }

    /// Remove versions that the retention rule no longer covers.
    pub fn clean(&self, st: &dyn Storage, now: DateTime<Local>) -> Result<usize> {
        match self.policy.keep {
            KeepIn::Nowhere | KeepIn::RecycleBin => Ok(0),
            KeepIn::SyncFolder => clean(st, &self.sync_folder_base(), self.policy.retention, now),
            KeepIn::Custom => {
                let target = LocalStorage::new(&self.policy.folder)?;
                clean(&target, &self.custom_base(), self.policy.retention, now)
            }
        }
    }
}

/// The first name is the wanted one.
fn numbered(wanted: &str, n: usize) -> String {
    match n {
        1 => wanted.to_string(),
        _ => join(parent(wanted), &format!("({n}) {}", file_name(wanted))),
    }
}

fn free_name(st: &dyn Storage, wanted: &str) -> Result<String> {
    for n in 1..1000 {
        let candidate = numbered(wanted, n);
        if st.stat(&candidate)?.is_none() {
            return Ok(candidate);
        }
    }
    Err(Error::other(text!("error.no_free_name", path = wanted)))
}

fn clean(st: &dyn Storage, base: &str, keep: Retention, now: DateTime<Local>) -> Result<usize> {
    if keep == Retention::Forever || st.stat(base)?.is_none() {
        return Ok(0);
    }
    let mut runs: Vec<(DateTime<Local>, String)> = st
        .list(base)?
        .into_iter()
        .filter(|e| e.kind == Kind::Folder)
        // Only folders that this module named itself are ever removed.
        .filter_map(|e| {
            let t = NaiveDateTime::parse_from_str(&e.name, STAMP).ok()?;
            Some((Local.from_local_datetime(&t).earliest()?, e.name))
        })
        .collect();
    runs.sort();
    let expired: Vec<_> = match keep {
        Retention::Forever => vec![],
        Retention::Count(n) => {
            let excess = runs.len().saturating_sub(n as usize);
            runs.drain(..excess).collect()
        }
        Retention::Days(d) => {
            let limit = now - Duration::days(d as i64);
            runs.into_iter().filter(|(t, _)| *t < limit).collect()
        }
    };
    let count = expired.len();
    for (_, name) in expired {
        remove_tree(st, &join(base, &name))?;
    }
    Ok(count)
}

/// The only recursive deletion in the program. Restricted to version folders and does not
/// follow links: a link makes the final folder removal fail instead.
fn remove_tree(st: &dyn Storage, rel: &str) -> Result<()> {
    if !rel.contains("/Deleted/") && !rel.contains("/Modified/") {
        return Err(Error::other(text!("error.no_version_folder", path = rel)));
    }
    for e in st.list(rel)? {
        let child = join(rel, &e.name);
        match e.kind {
            Kind::Folder => remove_tree(st, &child)?,
            Kind::File => st.delete_file(&child)?,
            Kind::Special => {}
        }
    }
    st.delete_dir(rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup() -> (tempfile::TempDir, LocalStorage) {
        let d = tempfile::tempdir().unwrap();
        let s = LocalStorage::new(d.path().to_str().unwrap()).unwrap();
        (d, s)
    }

    #[test]
    fn retention_removes_only_expired_runs() {
        let (d, st) = setup();
        let base = d.path().join("_ONESYNC/Versioning/Deleted");
        for n in ["2026-01-01_10-00-00", "2026-01-20_10-00-00", "2026-01-30_10-00-00", "my notes"] {
            fs::create_dir_all(base.join(n).join("sub")).unwrap();
            fs::write(base.join(n).join("sub/f"), "x").unwrap();
        }
        let now = Local.with_ymd_and_hms(2026, 1, 31, 0, 0, 0).unwrap();
        let mut policy = VersionPolicy { keep: KeepIn::SyncFolder, retention: Retention::Days(15), ..Default::default() };
        let run = |p: &VersionPolicy| {
            Archive { policy: p, reason: Reason::Deleted, started: now, job_name: "J" }.clean(&st, now).unwrap()
        };
        assert_eq!(run(&policy), 1);
        assert!(!base.join("2026-01-01_10-00-00").exists());
        policy.retention = Retention::Count(1);
        assert_eq!(run(&policy), 1);
        assert!(base.join("2026-01-30_10-00-00/sub/f").exists());
        assert!(base.join("my notes/sub/f").exists());
        policy.retention = Retention::Forever;
        assert_eq!(run(&policy), 0);
    }

    #[test]
    fn versions_are_kept_in_each_place() {
        let (d, st) = setup();
        let other = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("a")).unwrap();
        let ctl = Control::default();
        for (keep, moved) in [(KeepIn::SyncFolder, true), (KeepIn::Custom, false), (KeepIn::Nowhere, false)] {
            fs::write(d.path().join("a/f.txt"), "old").unwrap();
            let policy = VersionPolicy {
                keep,
                folder: other.path().to_string_lossy().into(),
                retention: Retention::Forever,
            };
            let started = Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
            let a = Archive { policy: &policy, reason: Reason::Modified, started, job_name: "A/B" };
            let e = st.stat("a/f.txt").unwrap().unwrap();
            let r = a.retire(&st, "a/f.txt", &e, &ctl, &Folders::default()).unwrap();
            assert_eq!(matches!(r, Retired::MovedTo(_)), moved);
            assert_eq!(d.path().join("a/f.txt").exists(), !moved);
        }
        // A second version within the same second gets a name of its own, even if somebody has
        // removed the folder in between.
        let policy = VersionPolicy { keep: KeepIn::SyncFolder, ..Default::default() };
        let started = Local.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        let a = Archive { policy: &policy, reason: Reason::Deleted, started, job_name: "J" };
        let folders = Folders::default();
        let mut kept = Vec::new();
        for n in 0..3 {
            fs::write(d.path().join("a/f.txt"), format!("{n}")).unwrap();
            let e = st.stat("a/f.txt").unwrap().unwrap();
            let Retired::MovedTo(to) = a.retire(&st, "a/f.txt", &e, &ctl, &folders).unwrap() else { panic!() };
            if n == 1 {
                fs::remove_dir_all(d.path().join("_ONESYNC/Versioning/Deleted")).unwrap();
            }
            kept.push(file_name(&to).to_string());
        }
        assert_eq!(kept, ["f.txt", "(2) f.txt", "f.txt"]);
        let stamp = "Modified/2026-01-02_03-04-05/a/f.txt";
        assert_eq!(fs::read_to_string(d.path().join("_ONESYNC/Versioning").join(stamp)).unwrap(), "old");
        assert_eq!(fs::read_to_string(other.path().join("OneSync A_B").join(stamp)).unwrap(), "old");
    }
}
