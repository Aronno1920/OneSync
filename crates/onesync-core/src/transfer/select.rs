//! Choosing how to transfer a file. Performs no I/O of its own.
//!
//! The rules follow what `onesync-bench` measured; docs/05-transfer-engine.md has the numbers
//! behind them, and says where there are none.

use super::adaptive::Range;
use super::facts::{Machine, Medium, Place};
use crate::i18n::Text;
use crate::model::{Cache, Transfers, Way};
use crate::text;
use serde::Serialize;

/// How the contents of a file get to the other place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Both files share the same data on the disk. Nothing is read or written.
    Clone,
    /// Read and written in one go.
    Whole,
    /// Several parts at the same time.
    Parts,
    /// The copy function of the operating system.
    System,
    /// From beginning to end.
    Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub method: Method,
    /// Parts at the same time.
    pub workers: usize,
    /// Size of a part.
    pub part: u64,
    /// Go around the cache of the operating system.
    pub unbuffered: bool,
    /// It is written down which parts have arrived, so that a crash does not cost everything.
    pub checkpoint: bool,
    /// What has arrived stays for the next time, even if somebody stops the job.
    pub resumable: bool,
}

const MB: u64 = 1 << 20;
/// Up to this size, a file is handled with a single request in each direction.
pub const SMALL: u64 = MB;
/// Below this size, sharing the data saves less than it costs to set up.
const WORTH_CLONING: u64 = 64 << 10;
/// From this size on, the parts of a file are transferred by several threads.
pub const LARGE: u64 = 32 * MB;
/// From this size on, it is worth continuing instead of starting again.
const WORTH_RESUMING: u64 = 16 * MB;
/// Some providers accept no more, and every part has to be recorded.
pub const MOST_PARTS: u64 = 10_000;
/// Size of a part that is read and written past the cache of the operating system.
const UNBUFFERED_PART: u64 = 32 * MB;
/// The share of the free memory that all buffers together may use.
const MEMORY_SHARE: u64 = 8;

/// Everything that is known about the way from one place to another.
#[derive(Debug, Clone)]
pub struct Route {
    pub from: Place,
    pub to: Place,
    pub machine: Machine,
    pub wish: Transfers,
    /// Files are read back and compared.
    pub verify: bool,
}

impl Route {
    /// The operating system can open the files at both ends.
    fn is_native(&self) -> bool {
        self.from.medium != Medium::Remote && self.to.medium != Medium::Remote
    }

    fn can_split(&self) -> bool {
        self.from.reads_parts && self.to.writes_parts
    }

    fn is_network(&self) -> bool {
        self.from.is_network() || self.to.is_network()
    }

    /// Reading takes longer than writing.
    pub fn is_download(&self) -> bool {
        self.from.is_network() && !self.to.is_network()
    }

    /// The same server has both files and can copy without sending them to this computer.
    fn is_on_one_server(&self) -> bool {
        self.from.medium == Medium::Share && self.to.medium == Medium::Share && self.from.same_device(&self.to)
    }

    pub fn choose(&self, size: u64) -> Choice {
        let method = match self.wish.way {
            Way::Automatic => self.best(size),
            // A wish that cannot be fulfilled here is no reason not to copy the file.
            Way::System if self.is_native() => Method::System,
            Way::Parts if self.can_split() && size > 0 => Method::Parts,
            Way::Stream => Method::Stream,
            Way::System | Way::Parts => self.best(size),
        };
        self.with(method, size)
    }

    /// The way for a file that the chosen method cannot handle, such as one with several
    /// streams of data.
    pub fn instead_of(&self, method: Method, size: u64) -> Choice {
        let other = match method {
            Method::Clone if self.is_native() && size <= SMALL => Method::Whole,
            Method::Clone if self.can_split() => Method::Parts,
            _ if self.is_native() => Method::System,
            _ => Method::Stream,
        };
        self.with(other, size)
    }

    fn best(&self, size: u64) -> Method {
        let native = self.is_native();
        if native && self.wish.clone && self.from.clones && self.from.same_volume(&self.to) && size >= WORTH_CLONING {
            Method::Clone
        } else if native && size <= SMALL {
            Method::Whole
        } else if native && self.is_on_one_server() {
            Method::System
        } else if self.can_split() && size > if native { 0 } else { self.part_size(size, false) } {
            // A server needs extra requests to put a file together, so one part is none.
            Method::Parts
        } else if native {
            Method::System
        } else {
            Method::Stream
        }
    }

    fn with(&self, method: Method, size: u64) -> Choice {
        let unbuffered = size >= LARGE
            && match self.wish.cache {
                Cache::Automatic => self.is_native() && !self.is_network(),
                Cache::Use => false,
                Cache::Around => true,
            };
        let part = self.part_size(size, unbuffered);
        let checkpoint = method == Method::Parts && self.wish.resume && size >= WORTH_RESUMING;
        Choice {
            method,
            workers: if method == Method::Parts { self.workers(size, part) } else { 1 },
            part,
            unbuffered,
            // Copying again within one computer takes little time, and nobody expects half a
            // file there after stopping a job.
            checkpoint,
            resumable: checkpoint && (self.is_network() || [self.from.medium, self.to.medium].contains(&Medium::Removable)),
        }
    }

    fn part_size(&self, size: u64, unbuffered: bool) -> u64 {
        let wanted = match self.wish.part_mb {
            // Without a cache that collects them, small requests make a disk wait.
            0 if unbuffered && self.is_native() => UNBUFFERED_PART,
            0 => self.from.part.max(self.to.part).max(4 * MB),
            n => n.clamp(1, 1024) * MB,
        };
        wanted.max(size.div_ceil(MOST_PARTS)).next_multiple_of(MB)
    }

    fn workers(&self, size: u64, part: u64) -> usize {
        let one = |p: &Place| match p.medium {
            Medium::Flash => 4,
            Medium::Spinning | Medium::Unknown => 2,
            Medium::Removable => 1,
            Medium::Share => 4,
            Medium::Remote => p.connections.max(1),
        };
        let wanted = match self.wish.parts {
            _ if self.to.one_writer => 1,
            // The slower end decides, but a network needs more requests under way than the
            // disk at its other end.
            0 if size < LARGE => 1,
            0 if self.from.is_network() => one(&self.from),
            0 if self.to.is_network() => one(&self.to),
            0 => one(&self.from).min(one(&self.to)),
            n => n.min(64),
        };
        let memory = self.machine.free_memory / MEMORY_SHARE / part.max(1);
        wanted.min(memory.max(1) as usize).min(size.div_ceil(part).max(1) as usize)
    }

    /// How many small files to copy at the same time: a first guess, and the limits within
    /// which measuring may correct it.
    pub fn files(&self) -> Range {
        if self.wish.files > 0 {
            return Range::fixed(self.wish.files.min(64));
        }
        let one = |p: &Place| match p.medium {
            Medium::Flash => (8, 32),
            Medium::Spinning => (2, 8),
            Medium::Unknown => (4, 16),
            Medium::Removable => (1, 4),
            Medium::Share => (8, 32),
            Medium::Remote => (p.connections.max(1), (p.connections * 4).max(1)),
        };
        let (a, b) = (one(&self.from), one(&self.to));
        let memory = (self.machine.free_memory / MEMORY_SHARE / (2 * SMALL)).max(1) as usize;
        let max = a.1.min(b.1).min(self.machine.processors * 4).min(memory).max(1);
        Range { min: 1, start: a.0.min(b.0).min(max), max }
    }

    /// Large files at the same time. Each of them already keeps the line or the disk busy.
    pub fn large_files(&self) -> usize {
        if self.wish.files == 1 || !self.is_network() {
            1
        } else {
            2
        }
    }

    /// Copying small files next to a large one does not make a disk jump back and forth.
    pub fn mixes(&self) -> bool {
        let steady = |p: &Place| matches!(p.medium, Medium::Flash | Medium::Share | Medium::Remote);
        steady(&self.from) && steady(&self.to)
    }

    /// Waiting for the disk is shared by several files. A server has no such wait.
    pub fn in_groups(&self) -> bool {
        self.to.medium != Medium::Remote
    }

    /// The choice in words, for the log.
    pub fn describe(&self) -> Text {
        let way = |size: u64| {
            let c = self.choose(size);
            match c.method {
                Method::Clone => text!("transfer.way.clone"),
                Method::Whole => text!("transfer.way.whole"),
                Method::Parts if c.workers == 1 => text!("transfer.way.parts_one", size = c.part / MB),
                Method::Parts => text!("transfer.way.parts", count = c.workers, size = c.part / MB),
                Method::System => text!("transfer.way.system"),
                Method::Stream => text!("transfer.way.stream"),
            }
        };
        let files = self.files();
        text!(
            "transfer.chosen",
            from = describe_place(&self.from),
            to = describe_place(&self.to),
            small = way(SMALL / 2),
            large = way(1 << 30),
            files = if files.min == files.max { files.min.to_string() } else { format!("{}–{}", files.min, files.max) },
        )
    }
}

fn describe_place(p: &Place) -> Text {
    match (p.medium, p.share) {
        (Medium::Flash, _) => text!("transfer.place.flash"),
        (Medium::Spinning, _) => text!("transfer.place.spinning"),
        (Medium::Removable, _) => text!("transfer.place.removable"),
        (Medium::Remote, _) => text!("transfer.place.remote"),
        (Medium::Unknown, _) => text!("transfer.place.unknown"),
        (Medium::Share, None) => text!("transfer.place.share"),
        (Medium::Share, Some(s)) => {
            let (a, b, c) = s.dialect;
            let version = if c == 0 { format!("{a}.{b}") } else { format!("{a}.{b}.{c}") };
            if s.multichannel {
                text!("transfer.place.smb_multichannel", version = version)
            } else {
                text!("transfer.place.smb", version = version)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::facts::Share;

    const GB: u64 = 1 << 30;

    fn disk(medium: Medium, name: &str) -> Place {
        Place { medium, volume: name.into(), device: name.into(), file_system: "NTFS".into(), reads_parts: true, writes_parts: true, ..Default::default() }
    }
    fn share(server: &str, name: &str) -> Place {
        let share = Some(Share { dialect: (3, 1, 1), multichannel: true });
        Place { share, volume: format!("{server}/{name}"), ..disk(Medium::Share, server) }
    }
    fn route(from: Place, to: Place) -> Route {
        let machine = Machine { processors: 8, free_memory: 8 * GB };
        Route { from, to, machine, wish: Transfers::default(), verify: true }
    }

    #[test]
    fn every_situation_has_its_way() {
        let ssd = || disk(Medium::Flash, "ssd");
        let refs = || Place { clones: true, ..disk(Medium::Flash, "refs") };
        for (what, from, to, size, way) in [
            ("small file", ssd(), disk(Medium::Spinning, "hdd"), 10_000, Method::Whole),
            ("empty file", ssd(), disk(Medium::Spinning, "hdd"), 0, Method::Whole),
            ("large file", ssd(), disk(Medium::Spinning, "hdd"), GB, Method::Parts),
            ("same volume with cloning", refs(), refs(), GB, Method::Clone),
            ("tiny file on such a volume", refs(), refs(), 500, Method::Whole),
            ("two volumes with cloning", refs(), Place { clones: true, ..ssd() }, GB, Method::Parts),
            ("same volume without cloning", ssd(), ssd(), GB, Method::Parts),
            ("to a server", ssd(), share("nas", "a"), GB, Method::Parts),
            ("within a server", share("nas", "a"), share("nas", "b"), GB, Method::System),
            ("from server to server", share("nas", "a"), share("nas2", "b"), GB, Method::Parts),
            ("simple remote storage", ssd(), Place::remote("h"), 10_000, Method::Stream),
            ("remote storage with parts", ssd(), Place { writes_parts: true, ..Place::remote("h") }, GB, Method::Parts),
            ("parts, one after the other", ssd(), Place { writes_parts: true, one_writer: true, ..Place::remote("h") }, GB, Method::Parts),
            ("the same, only one part", ssd(), Place { writes_parts: true, ..Place::remote("h") }, 4 * MB, Method::Stream),
        ] {
            assert_eq!(route(from, to).choose(size).method, way, "{what}");
        }
    }

    #[test]
    fn settings_come_first_where_they_are_possible() {
        let mut r = route(disk(Medium::Flash, "a"), disk(Medium::Flash, "b"));
        r.wish = Transfers { way: Way::System, ..Default::default() };
        assert_eq!((r.choose(10).method, r.choose(GB).method), (Method::System, Method::System));
        r.wish = Transfers { way: Way::Parts, parts: 7, part_mb: 3, cache: Cache::Around, ..Default::default() };
        let c = r.choose(GB);
        assert_eq!((c.method, c.workers, c.part, c.unbuffered), (Method::Parts, 7, 3 * MB, true));
        // An empty file has no parts, and a simple server knows no system copy.
        assert_eq!(r.choose(0).method, Method::Whole);
        r.to = Place::remote("h");
        r.wish.way = Way::System;
        assert_eq!(r.choose(GB).method, Method::Stream);
        r.wish = Transfers { files: 5, ..Default::default() };
        assert_eq!(r.files(), Range::fixed(5));
        let refs = Place { clones: true, ..disk(Medium::Flash, "r") };
        let mut r = route(refs.clone(), refs);
        r.wish.clone = false;
        assert_eq!(r.choose(GB).method, Method::Parts);
    }

    #[test]
    fn disks_that_jump_get_less_at_the_same_time() {
        let (ssd, hdd, usb) = (disk(Medium::Flash, "s"), disk(Medium::Spinning, "h"), disk(Medium::Removable, "u"));
        let r = |a: &Place, b: &Place| route(a.clone(), b.clone());
        let max = |a, b| r(a, b).files().max;
        assert!(max(&ssd, &ssd) > max(&ssd, &hdd) && max(&ssd, &hdd) > max(&ssd, &usb));
        assert!(r(&ssd, &ssd).choose(GB).workers > r(&ssd, &hdd).choose(GB).workers);
        assert_eq!(r(&ssd, &usb).choose(GB).workers, 1);
        assert!(r(&ssd, &share("n", "a")).mixes() && !r(&ssd, &hdd).mixes());
    }

    #[test]
    fn large_files_on_disks_go_past_the_cache_in_large_requests() {
        let local = route(disk(Medium::Unknown, "a"), disk(Medium::Unknown, "b"));
        let c = local.choose(GB);
        assert_eq!((c.unbuffered, c.workers, c.part), (true, 2, 32 * MB));
        assert!(!local.choose(LARGE - 1).unbuffered && local.choose(LARGE - 1).part == 4 * MB);
        let c = route(disk(Medium::Unknown, "a"), share("n", "a")).choose(GB);
        assert_eq!((c.unbuffered, c.part), (false, 4 * MB));
    }

    #[test]
    fn small_computers_are_not_overloaded() {
        let mut r = route(disk(Medium::Flash, "a"), share("n", "a"));
        r.machine = Machine { processors: 1, free_memory: 64 * MB };
        assert!(r.files().max <= 4 && r.files().start <= 4);
        let c = r.choose(GB);
        assert!(c.workers as u64 * c.part <= 8 * MB, "{c:?}");
        r.machine.free_memory = 0;
        assert_eq!((r.choose(GB).workers, r.files().max), (1, 1));
    }

    #[test]
    fn parts_stay_countable_and_only_slow_ways_are_resumed() {
        let r = route(disk(Medium::Flash, "a"), share("n", "a"));
        assert!((20u64 << 40).div_ceil(r.choose(20 << 40).part) <= 10_000);
        assert!(r.choose(GB).resumable && !r.choose(MB * 2).resumable);
        let local = route(disk(Medium::Flash, "a"), disk(Medium::Flash, "b")).choose(GB);
        assert!(local.checkpoint && !local.resumable, "a crash is something else than stopping");
        assert!(route(disk(Medium::Flash, "a"), disk(Medium::Removable, "b")).choose(GB).resumable);
    }
}
