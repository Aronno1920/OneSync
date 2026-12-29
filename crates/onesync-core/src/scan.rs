//! Enumerate one root, applying folder filters on the way down.
//!
//! Every folder is a question of its own, so several of them are asked at the same time where
//! the answers take long. Storages without folders are asked once for everything.

use crate::error::{Error, Result};
use crate::filter::{FilterSet, FolderScan};
use crate::i18n::Text;
use crate::storage::{self, Control, Entry, Kind, Storage};
use crate::text;
use crate::transfer::facts::{Medium, Place};
use parking_lot::{Condvar, Mutex};
use std::collections::{HashMap, HashSet};

/// Why everything at and below a path is left alone on every root.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// By a filter, for this reason.
    Excluded(Text),
    /// Symbolic link, junction or device.
    Special,
    /// The folder could not be read, so its contents are unknown, not deleted.
    Unreadable(Text),
    /// Two names that differ only in case, on a root where that is possible.
    NameClash,
}

#[derive(Debug, Clone)]
pub struct Found {
    /// Path with this root's own spelling.
    pub rel: String,
    pub entry: Entry,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub items: HashMap<String, Found>,
    pub blocked: HashMap<String, (Block, Found)>,
    /// Problems to report through the error policy.
    pub errors: Vec<(String, Error)>,
    /// Unfinished copies left by an interrupted run.
    pub leftovers: Vec<(String, Entry)>,
}

/// Comparison key: folded when any root of the job ignores case.
pub fn key(rel: &str, fold: bool) -> String {
    if fold {
        rel.to_lowercase()
    } else {
        rel.to_string()
    }
}

/// Folders to ask for at the same time.
fn workers(p: &Place) -> usize {
    match p.medium {
        Medium::Spinning | Medium::Removable => 1,
        Medium::Flash | Medium::Unknown => 4,
        Medium::Share => 8,
        Medium::Remote => p.connections.clamp(1, 16),
    }
}

#[derive(Default)]
struct Work {
    out: Scan,
    todo: Vec<String>,
    busy: usize,
    failed: Option<Error>,
}

/// What became of one listing.
#[derive(Default)]
struct Sorted {
    scan: Scan,
    folders: Vec<String>,
}

pub fn scan(
    st: &dyn Storage,
    filters: &FilterSet,
    fold: bool,
    ctl: &Control,
    progress: &(dyn Fn(&str, usize) + Sync),
) -> Result<Scan> {
    let tree = st.tree(ctl, &|n| progress("", n))?.map(Mutex::new);
    let workers = if tree.is_some() { 1 } else { workers(&st.place()) };
    let work = Mutex::new(Work { todo: vec![String::new()], ..Default::default() });
    let changed = Condvar::new();
    let list = |dir: &str| match &tree {
        // A folder that is missing there could not be read. Asking for it alone tells why.
        Some(t) => match t.lock().remove(dir) {
            Some(list) => Ok(list),
            None => st.list(dir),
        },
        None => st.list(dir),
    };
    let run = || {
        let mut w = work.lock();
        while w.failed.is_none() {
            let Some(dir) = w.todo.pop() else {
                if w.busy == 0 {
                    break;
                }
                changed.wait(&mut w);
                continue;
            };
            w.busy += 1;
            let known = w.out.items.len();
            drop(w);
            progress(&dir, known);
            let listed = ctl.check().and_then(|()| list(&dir)).map(|l| sort(&dir, l, filters, fold));
            w = work.lock();
            w.busy -= 1;
            match listed {
                Ok(s) => {
                    w.todo.extend(s.folders);
                    let out = &mut w.out;
                    out.items.extend(s.scan.items);
                    out.blocked.extend(s.scan.blocked);
                    out.errors.extend(s.scan.errors);
                    out.leftovers.extend(s.scan.leftovers);
                }
                // Without its top level a root cannot be judged at all, and without a
                // connection nothing can be said about any of the other folders either.
                Err(e) if dir.is_empty() || matches!(e, Error::Cancelled | Error::Network(_) | Error::DeviceNotFound(_)) => {
                    w.failed.get_or_insert(e);
                }
                Err(e) => unreadable(&mut w.out, dir, e, fold),
            }
            changed.notify_all();
        }
        changed.notify_all();
    };
    if workers == 1 {
        run();
    } else {
        std::thread::scope(|s| (0..workers).for_each(|_| drop(s.spawn(run))));
    }
    let w = work.into_inner();
    if let Some(e) = w.failed {
        return Err(e);
    }
    let mut out = w.out;
    out.errors.sort_by(|a, b| a.0.cmp(&b.0));
    out.leftovers.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Windows updates the size and time that a listing shows for a file only once every program has
/// closed it. These files are asked one by one.
pub fn look_again<'a>(st: &dyn Storage, scan: &mut Scan, keys: impl Iterator<Item = &'a String>) {
    for key in keys {
        let Some(found) = scan.items.get_mut(key).filter(|f| f.entry.kind == Kind::File) else { continue };
        if let Ok(Some(now)) = st.stat(&found.rel) {
            found.entry = now;
        }
    }
}

fn unreadable(out: &mut Scan, dir: String, e: Error, fold: bool) {
    let k = key(&dir, fold);
    let found = out.items.remove(&k).unwrap_or_else(|| Found {
        rel: dir.clone(),
        entry: Entry { name: storage::file_name(&dir).into(), kind: Kind::Folder, size: 0, mtime: 0, attrs: 0, tag: None },
    });
    out.blocked.insert(k, (Block::Unreadable(e.text()), found));
    out.errors.push((dir, e));
}

/// Decide about everything in one folder.
fn sort(dir: &str, list: Vec<Entry>, filters: &FilterSet, fold: bool) -> Sorted {
    let mut s = Sorted::default();
    let out = &mut s.scan;
    let mut folders = HashSet::new();
    for entry in list {
        if storage::is_reserved(dir, &entry.name) {
            if entry.kind == Kind::File && entry.name.ends_with(storage::TEMP_SUFFIX) {
                out.leftovers.push((storage::join(dir, &entry.name), entry));
            }
            continue;
        }
        let rel = storage::join(dir, &entry.name);
        let k = key(&rel, fold);
        let found = Found { rel: rel.clone(), entry };
        if let Err(e) = storage::check_rel(&rel) {
            out.blocked.insert(k, (Block::Unreadable(e.text()), found));
            out.errors.push((rel, e));
            continue;
        }
        // Two names can only clash within the same folder.
        if out.items.contains_key(&k) || out.blocked.contains_key(&k) || folders.contains(&k) {
            out.items.remove(&k);
            folders.remove(&k);
            out.errors.push((rel.clone(), Error::other(text!("error.name_clash", path = rel.as_str()))));
            out.blocked.insert(k, (Block::NameClash, found));
            continue;
        }
        match found.entry.kind {
            Kind::Special => {
                out.blocked.insert(k, (Block::Special, found));
            }
            Kind::File => {
                out.items.insert(k, found);
            }
            Kind::Folder => match filters.folder(&rel, &found.entry) {
                FolderScan::Skip(why) => {
                    out.blocked.insert(k, (Block::Excluded(why), found));
                }
                FolderScan::Traverse => {
                    folders.insert(k);
                    s.folders.push(rel);
                }
                FolderScan::Include => {
                    out.items.insert(k.clone(), found);
                    folders.insert(k);
                    s.folders.push(rel);
                }
            },
        }
    }
    s.folders.retain(|rel| folders.contains(&key(rel, fold)));
    s
}
