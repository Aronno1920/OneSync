//! Remembering how far a transfer has come, to continue it after an interruption.
//!
//! A checkpoint lists only parts that were on the storage before it was written. So it is true
//! after a crash as well.

use super::parts::{Journal, Layout};
use crate::db::Db;
use crate::storage::Entry;
use blake3::Hash;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// One unfinished file at its destination.
#[derive(Debug, Clone, PartialEq)]
pub struct Partial {
    /// ID of the folder it is in.
    pub root: String,
    /// Key of the item, as in the plan.
    pub key: String,
    /// Path of the unfinished file.
    pub temp: String,
    /// What the storage needs to continue; see `Unfinished::token`.
    pub token: String,
    /// The version of the original that the parts were taken from.
    pub source: String,
    pub size: u64,
    pub part: u64,
    /// Checksums of the parts that have arrived.
    pub hashes: Vec<Option<Hash>>,
}

/// Checksums of the parts of a large file in one folder, to transfer only what is new when it
/// changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Parts {
    /// The version that they belong to.
    pub size: u64,
    pub mtime: i64,
    pub tag: Option<String>,
    /// Size of a part.
    pub part: u64,
    pub hashes: Vec<Option<Hash>>,
}

/// Names one version of a file in one folder. Parts of different versions must never be mixed.
pub fn version_of(root: &str, e: &Entry) -> String {
    format!("{root} {} {} {}", e.size, e.mtime, e.tag.as_deref().unwrap_or_default())
}

impl Partial {
    pub fn layout(&self) -> Layout {
        Layout { size: self.size, part: self.part }
    }

    /// 32 bytes for every part, all zero for those that are missing.
    pub fn pack(hashes: &[Option<Hash>]) -> Vec<u8> {
        hashes.iter().flat_map(|h| h.map_or([0; 32], |h| *h.as_bytes())).collect()
    }

    pub fn unpack(bytes: &[u8]) -> Vec<Option<Hash>> {
        bytes
            .chunks_exact(32)
            .map(|c| <[u8; 32]>::try_from(c).ok().filter(|b| *b != [0; 32]).map(Hash::from_bytes))
            .collect()
    }
}

/// The unfinished transfers of a job.
pub struct Checkpoints<'a> {
    db: &'a Db,
    job: &'a str,
    /// IDs of the folders, in the order of the job.
    roots: Vec<String>,
    found: Mutex<HashMap<(usize, String), Partial>>,
}

impl<'a> Checkpoints<'a> {
    /// `found` are those of earlier runs that can still be used.
    pub fn new(db: &'a Db, job: &'a str, roots: Vec<String>, found: Vec<Partial>) -> Self {
        let found = found
            .into_iter()
            .filter_map(|p| Some(((roots.iter().position(|r| *r == p.root)?, p.key.clone()), p)))
            .collect();
        Self { db, job, roots, found: Mutex::new(found) }
    }

    pub fn root(&self, n: usize) -> &str {
        &self.roots[n]
    }

    pub fn find(&self, root: usize, key: &str) -> Option<Partial> {
        self.found.lock().get(&(root, key.to_string())).cloned()
    }

    // A checkpoint that cannot be saved costs time after an interruption, but is no reason to
    // give up the transfer. If the database is really broken, the records of finished files
    // report it.

    fn save(&self, root: usize, p: &Partial) {
        if self.db.save_partial(self.job, p).is_ok() {
            self.found.lock().insert((root, p.key.clone()), p.clone());
        }
    }

    pub fn remove(&self, root: usize, key: &str) {
        if self.found.lock().remove(&(root, key.to_string())).is_some() {
            let _ = self.db.remove_partial(self.job, &self.roots[root], key);
        }
    }
}

impl Checkpoints<'_> {
    /// Remember the parts of a file as it is now in this folder.
    pub fn remember(&self, root: &str, key: &str, e: &Entry, part: u64, hashes: &[Hash]) {
        let hashes = hashes.iter().map(|h| Some(*h)).collect();
        let p = Parts { size: e.size, mtime: e.mtime, tag: e.tag.clone(), part, hashes };
        // Without it, the whole file is transferred next time.
        let _ = self.db.save_parts(self.job, root, key, &p);
    }

    /// The parts of the version that is there, if they are known.
    pub fn remembered(&self, root: usize, key: &str) -> Option<Parts> {
        self.db.parts(self.job, &self.roots[root], key).ok().flatten()
    }
}

/// How much may have to be transferred again after an interruption. Every checkpoint waits for
/// the disk, which costs little if it is not done too often.
const INTERVAL: Duration = Duration::from_secs(5);

/// Keeps the checkpoint of one transfer up to date.
pub struct Keeper<'a> {
    checkpoints: &'a Checkpoints<'a>,
    root: usize,
    partial: Mutex<Partial>,
    /// When the next checkpoint is due. Nothing while somebody prepares one.
    next: Mutex<Option<Instant>>,
}

impl<'a> Keeper<'a> {
    pub fn new(checkpoints: &'a Checkpoints<'a>, root: usize, mut p: Partial) -> Self {
        p.hashes.resize(p.layout().count(), None);
        Self { checkpoints, root, partial: Mutex::new(p), next: Mutex::new(Some(Instant::now())) }
    }

    /// Write down that this transfer has begun, or how far it was at last.
    pub fn note(&self) {
        self.checkpoints.save(self.root, &self.partial.lock());
    }

    pub fn has_parts(&self) -> bool {
        self.partial.lock().hashes.iter().any(Option::is_some)
    }

    /// The transfer is complete, or was given up.
    pub fn forget(&self) {
        self.checkpoints.remove(self.root, &self.partial.lock().key);
    }
}

impl Journal for Keeper<'_> {
    fn is_due(&self) -> bool {
        self.next.lock().take_if(|t| Instant::now() >= *t).is_some()
    }
    fn save(&self, arrived: Vec<Option<Hash>>) {
        self.partial.lock().hashes = arrived;
        self.note();
        *self.next.lock() = Some(Instant::now() + INTERVAL);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoints_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.db");
        let hash = |s: &str| Some(blake3::hash(s.as_bytes()));
        let mut p = Partial {
            root: "r2".into(),
            key: "a/ß.bin".into(),
            temp: "a/x.onesync-tmp".into(),
            token: "upload 7".into(),
            source: "r1 10 5 ".into(),
            size: 10 << 20,
            part: 4 << 20,
            hashes: vec![],
        };
        {
            let db = Db::open(&path).unwrap();
            let all = Checkpoints::new(&db, "job", vec!["r1".into(), "r2".into()], vec![]);
            let k = Keeper::new(&all, 1, p.clone());
            assert!(!k.has_parts());
            assert!(k.is_due(), "the first one as soon as there is something");
            assert!(!k.is_due(), "one after the other");
            k.save(vec![hash("0"), None, hash("2")]);
            assert!(k.has_parts() && !k.is_due());
        }
        p.hashes = vec![hash("0"), None, hash("2")];
        let db = Db::open(&path).unwrap();
        assert_eq!(db.partials("job").unwrap(), [p.clone()]);
        assert!(db.partials("other").unwrap().is_empty());
        let all = Checkpoints::new(&db, "job", vec!["r1".into(), "r2".into()], db.partials("job").unwrap());
        assert_eq!(all.find(1, "a/ß.bin"), Some(p));
        assert!(all.find(0, "a/ß.bin").is_none());
        all.remove(1, "a/ß.bin");
        assert!(all.find(1, "a/ß.bin").is_none() && db.partials("job").unwrap().is_empty());
    }

    #[test]
    fn parts_are_remembered_per_folder() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("s.db")).unwrap();
        let roots = [("r1".to_string(), "place 1".to_string()), ("r2".to_string(), "place 2".to_string())];
        db.bind_roots("job", &roots).unwrap();
        let all = Checkpoints::new(&db, "job", vec!["r1".into(), "r2".into()], vec![]);
        let e = Entry { name: "x".into(), kind: crate::storage::Kind::File, size: 9, mtime: -5, attrs: 0, tag: Some("t".into()) };
        let hashes = [blake3::hash(b"1"), blake3::hash(b"2")];
        all.remember("r2", "a/x", &e, 8, &hashes);
        assert_eq!(all.remembered(0, "a/x"), None);
        let p = all.remembered(1, "a/x").unwrap();
        assert_eq!((p.size, p.mtime, p.tag.as_deref(), p.part), (9, -5, Some("t"), 8));
        assert_eq!(p.hashes, hashes.map(Some));
        all.remember("r2", "a/x", &e, 4, &hashes[..1]);
        assert_eq!(all.remembered(1, "a/x").unwrap().part, 4, "only the last version counts");
        // Another disk in the same drive has other files.
        db.bind_roots("job", &[roots[0].clone(), ("r2".into(), "place 3".into())]).unwrap();
        assert_eq!(all.remembered(1, "a/x"), None);
        all.remember("r1", "a/x", &e, 4, &hashes);
        db.forget("job", ["a/x"].into_iter()).unwrap();
        assert_eq!(all.remembered(0, "a/x"), None);
    }

    #[test]
    fn versions_are_told_apart() {
        let e = |size, mtime, tag: Option<&str>| Entry { name: "x".into(), kind: crate::storage::Kind::File, size, mtime, attrs: 0, tag: tag.map(Into::into) };
        let all = [("a", e(1, 1, None)), ("b", e(1, 1, None)), ("a", e(2, 1, None)), ("a", e(1, 2, None)), ("a", e(1, 1, Some("t")))];
        let names: std::collections::HashSet<_> = all.iter().map(|(r, e)| version_of(r, e)).collect();
        assert_eq!(names.len(), all.len());
    }
}
