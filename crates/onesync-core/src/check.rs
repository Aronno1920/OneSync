//! Reads files that count as unchanged and compares their contents. This finds damage that the
//! size and time of a file do not show.
//!
//! Only reports what it finds. Some programs change files on purpose without a new time, such as
//! encrypted containers. So nobody but the user knows which version is the right one.

use crate::error::{Error, Result};
use crate::exec::Counters;
use crate::storage::{Control, Entry, SharedStorage};
use crate::transfer::parts::Buffer;
use crate::transfer::retry;
use crate::transfer::select::{Route, LARGE};
use crate::transfer::sum::{self, Sum};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// One file that counts as the same in all folders.
pub struct File {
    /// Path and version in every folder.
    pub sides: Vec<(String, Entry)>,
    /// Checksum from the time when it was copied or last checked.
    pub known: Option<Sum>,
}

impl File {
    /// How the checksum is made, so that it can be compared with the known one. A large file
    /// gets one in parts, which shows progress also if a server calculates it.
    fn part(&self) -> u64 {
        match self.known {
            Some(k) => k.part,
            None if self.sides[0].1.size >= LARGE => LARGE,
            None => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Verdict {
    /// The contents are the same everywhere.
    Same(Sum),
    /// They are not.
    Different {
        /// Folders with the same number have the same contents.
        groups: Vec<usize>,
        /// Where the file is not what it was. Empty if nobody can tell.
        changed: Vec<usize>,
        /// What the disk had to say, if it could not even be read.
        error: Option<Error>,
    },
    /// Nobody knows, because a file cannot be opened at the moment.
    Unread(usize, Error),
    /// Somebody has changed it since the analysis.
    Moved,
}

/// What the contents say about a file. `sums` has an entry for every folder.
pub fn judge(sums: Vec<Result<Sum>>, known: Option<Sum>) -> Verdict {
    if sums.iter().any(|s| matches!(s, Err(Error::Stale(_) | Error::NotFound(_)))) {
        return Verdict::Moved;
    }
    let good: Vec<Option<Sum>> = sums.iter().map(|s| s.as_ref().ok().copied()).collect();
    let found: Vec<Sum> = good.iter().flatten().copied().collect();
    let broken: Vec<bool> = sums.iter().map(|s| s.as_ref().is_err_and(comes_from_the_disk)).collect();
    if !broken.contains(&true) && found.iter().all(|s| *s == found[0]) {
        let mut closed = sums.into_iter().enumerate().filter_map(|(i, s)| Some((i, s.err()?)));
        return match (closed.next(), found.first()) {
            (Some((i, e)), _) => Verdict::Unread(i, e),
            (None, Some(s)) => Verdict::Same(*s),
            (None, None) => Verdict::Moved,
        };
    }
    let count = |x: Sum| found.iter().filter(|s| **s == x).count();
    // What it was before, or else what most folders have.
    let right = known.filter(|k| found.contains(k)).or_else(|| found.iter().copied().find(|s| count(*s) * 2 > good.len()));
    let is_wrong = |i: &usize| broken[*i] || good[*i].zip(right).is_some_and(|(s, r)| s != r);
    let changed = (0..good.len()).filter(is_wrong).collect();
    let groups = (0..good.len())
        .map(|i| good[i].map_or(i, |s| good.iter().position(|x| *x == Some(s)).unwrap_or(i)))
        .collect();
    let error = sums.into_iter().filter_map(Result::err).find(comes_from_the_disk);
    Verdict::Different { groups, changed, error }
}

/// The others may be gone in a moment and say nothing about the contents.
fn comes_from_the_disk(e: &Error) -> bool {
    !matches!(e, Error::Locked(_) | Error::AccessDenied(_) | Error::Network(_) | Error::DeviceNotFound(_) | Error::Cancelled)
}

pub struct Checker<'a> {
    pub roots: &'a [SharedStorage],
    pub ctl: &'a Control,
    pub counters: &'a Counters,
    /// From every folder to itself, for how much it can do at the same time.
    pub routes: Vec<Route>,
}

/// A file that has not been read everywhere yet.
type Sums = Mutex<Vec<Option<Result<Sum>>>>;

impl Checker<'_> {
    /// Read all of these files. `begins` hears about every file that is about to be read, `ends`
    /// about every result, both from several threads. Fails only when somebody stops it.
    pub fn run(&self, files: &[File], begins: &(dyn Fn(usize) + Sync), ends: &(dyn Fn(usize, Verdict) + Sync)) -> Result<()> {
        let volume = |f: &File| f.sides.iter().map(|(_, e)| e.size).sum::<u64>();
        self.counters.files_total.store(files.len() as u64, Relaxed);
        self.counters.bytes_total.store(files.iter().map(volume).sum(), Relaxed);
        let sums: Vec<Sums> = files.iter().map(|f| Mutex::new(vec![None; f.sides.len()])).collect();

        // Different disks work at the same time, and none of them for two folders at once.
        let mut disks: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, r) in self.routes.iter().enumerate() {
            let name = r.from.shared().map_or_else(|| format!("folder {i}"), |s| format!("disk {s}"));
            disks.entry(name).or_default().push(i);
        }
        let read = |f: usize, side: usize, buf: &mut Buffer| {
            begins(f);
            let (rel, version) = &files[f].sides[side];
            let part = files[f].part();
            let sum = retry::persist(self.ctl, || sum::stored(&*self.roots[side], rel, version, part, buf, self.ctl));
            let mut all = sums[f].lock();
            all[side] = Some(sum);
            if all.iter().any(Option::is_none) || self.ctl.is_cancelled() {
                return;
            }
            let all = std::mem::take(&mut *all).into_iter().flatten().collect();
            self.counters.files_done.fetch_add(1, Relaxed);
            ends(f, judge(all, files[f].known));
        };
        let (large, small): (Vec<usize>, Vec<usize>) = (0..files.len()).partition(|f| files[*f].sides[0].1.size >= LARGE);
        std::thread::scope(|s| {
            for sides in disks.values() {
                let (large, small, read) = (&large, &small, &read);
                s.spawn(move || {
                    let route = &self.routes[sides[0]];
                    // The size of a request decides about the speed of a disk.
                    self.each(small, sides, route.files().start, 1 << 20, read);
                    self.each(large, sides, route.large_files(), 16 << 20, read);
                });
            }
        });
        self.ctl.check()
    }

    /// Read these files in these folders with several threads.
    fn each(&self, files: &[usize], sides: &[usize], threads: usize, memory: usize, read: &(dyn Fn(usize, usize, &mut Buffer) + Sync)) {
        let all = files.len() * sides.len();
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(all) {
                s.spawn(|| {
                    let mut buf = Buffer::new(memory);
                    loop {
                        let n = next.fetch_add(1, Relaxed);
                        if n >= all || self.ctl.check().is_err() {
                            return;
                        }
                        read(files[n / sides.len()], sides[n % sides.len()], &mut buf);
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(n: u8) -> Sum {
        Sum::whole(blake3::hash(&[n]))
    }
    fn broken() -> Result<Sum> {
        Err(Error::other(crate::Text::Plain("data error".into())))
    }
    /// Groups, where the file has changed, and whether the disk reported an error.
    fn different(v: Verdict) -> (Vec<usize>, Vec<usize>, bool) {
        match v {
            Verdict::Different { groups, changed, error } => (groups, changed, error.is_some()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_known_checksum_tells_which_side_has_changed() {
        let ab = || vec![Ok(sum(1)), Ok(sum(2))];
        assert_eq!(different(judge(ab(), Some(sum(1)))), (vec![0, 1], vec![1], false));
        assert_eq!(different(judge(ab(), Some(sum(2)))), (vec![0, 1], vec![0], false));
        // Without one, or if it fits neither of them, nobody knows.
        assert_eq!(different(judge(ab(), None)), (vec![0, 1], vec![], false));
        assert_eq!(different(judge(ab(), Some(sum(3)))), (vec![0, 1], vec![], false));
        // Two against one.
        let three = || vec![Ok(sum(1)), Ok(sum(2)), Ok(sum(1))];
        assert_eq!(different(judge(three(), None)), (vec![0, 1, 0], vec![1], false));
        assert_eq!(different(judge(three(), Some(sum(2)))), (vec![0, 1, 0], vec![0, 2], false));
    }

    #[test]
    fn equal_contents_are_right() {
        for known in [None, Some(sum(1)), Some(sum(2))] {
            assert!(matches!(judge(vec![Ok(sum(1)), Ok(sum(1))], known), Verdict::Same(s) if s == sum(1)));
        }
    }

    #[test]
    fn what_cannot_be_read_is_either_damaged_or_unknown() {
        assert_eq!(different(judge(vec![Ok(sum(1)), broken()], None)), (vec![0, 1], vec![1], true));
        assert_eq!(different(judge(vec![broken(), Ok(sum(1)), Ok(sum(2))], Some(sum(2)))), (vec![0, 1, 2], vec![0, 1], true));
        assert_eq!(different(judge(vec![broken(), broken()], Some(sum(2)))), (vec![0, 1], vec![0, 1], true));
        let locked = || Err(Error::Locked("f".into()));
        assert!(matches!(judge(vec![Ok(sum(1)), locked()], Some(sum(1))), Verdict::Unread(1, Error::Locked(_))));
        // The others prove enough, but nothing about this one.
        assert_eq!(different(judge(vec![Ok(sum(1)), locked(), Ok(sum(2))], Some(sum(1)))).1, [2]);
        assert_eq!(different(judge(vec![broken(), Ok(sum(1)), Ok(sum(2))], None)).1, [0]);
        assert!(matches!(judge(vec![Ok(sum(1)), Err(Error::Stale("f".into()))], None), Verdict::Moved));
    }
}
