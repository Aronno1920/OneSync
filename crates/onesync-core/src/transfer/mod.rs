//! Moving the contents of files from one place to another. Knows nothing about jobs, plans or
//! windows.
//!
//! 1. [`Mover::stage`] makes a complete copy under a temporary name, in the way that
//!    [`select`] finds best for this file and these places.
//! 2. [`settle`] waits until copies are really stored and compares them with their originals.
//!    It does so for a group of files at once, which costs much less than one after the other.
//! 3. [`Mover::publish`] gives a copy its final name. Until then, whatever was there before is
//!    untouched, and a copy that is given up leaves nothing behind.

pub mod adaptive;
pub mod checkpoint;
pub mod facts;
pub mod limit;
pub mod local;
pub mod meter;
pub mod native;
pub mod parts;
pub mod retry;
pub mod select;
pub mod sum;

use crate::error::{Error, Result};
use crate::storage::{self, checksum_of, ensure_unchanged, file_name, join, parent, Control, Entry, Kind, Storage, Tap, Unfinished};
use crate::text;
use blake3::Hash;
use checkpoint::{version_of, Checkpoints, Keeper, Partial};
use native::{Seen, Whole};
use parts::{Buffer, Ends, Journal, Layout, NoJournal, Old, PartReader, PartWriter, Transfer};
use select::{Choice, Method, Route};
use std::io::{self, Read};
use std::path::PathBuf;
use sum::Sum;

/// The way from one place to another.
#[derive(Clone, Copy)]
pub struct Mover<'a> {
    pub src: &'a dyn Storage,
    pub dst: &'a dyn Storage,
    pub route: &'a Route,
    pub ctl: &'a Control,
    /// ID of the job, which the names of temporary files begin with.
    pub job: &'a str,
    /// Copy access rights, too.
    pub permissions: bool,
}

/// One file to be copied.
#[derive(Clone, Copy)]
pub struct Order<'o, 'a> {
    pub from: &'o str,
    /// The version of the original that is wanted, and no other.
    pub expected: &'o Entry,
    pub to: &'o str,
    pub trace: Option<Trace<'a>>,
}

/// Where to remember how far a transfer has come.
#[derive(Clone, Copy)]
pub struct Trace<'a> {
    pub checkpoints: &'a Checkpoints<'a>,
    /// Number of the folder that the file is copied to.
    pub root: usize,
    /// Key of the item in the plan.
    pub key: &'a str,
    /// ID of the folder with the original.
    pub source: &'a str,
}

/// Memory that a thread uses for one file after the other.
pub struct Buffers {
    whole: Vec<u8>,
    aligned: Buffer,
}

impl Default for Buffers {
    fn default() -> Self {
        Self { whole: Vec::new(), aligned: Buffer::new(1 << 20) }
    }
}

/// A complete copy without its final name. Dropping it removes every trace of it, unless it is
/// worth keeping for another attempt.
pub struct Staged<'a> {
    dst: &'a dyn Storage,
    ctl: &'a Control,
    form: Form,
    temp: String,
    /// Name of the original, for messages.
    name: String,
    /// Checksum of the original, if the copy still has to be compared with it.
    hash: Option<Hash>,
    /// Counted as progress, which is taken back if the copy is given up.
    counted: u64,
    keeper: Option<Keeper<'a>>,
    /// Keep what has arrived if the copy cannot get its name now.
    keep: bool,
    /// How a storage already said that the copy looks.
    seen: Option<Entry>,
    /// Size and checksums of the parts, to be remembered.
    parts: Option<(u64, Vec<Hash>)>,
    /// Checksum of the original, if it is known anyway.
    sum: Option<Sum>,
}

enum Form {
    /// Still open.
    Open(Whole),
    Closed,
    /// All parts have arrived, but nobody sees them until the file is finished.
    Parts(Box<dyn Unfinished>),
    /// A small file for a storage that shows files only once they are complete, with its
    /// modification time. It is written at the last moment.
    Memory(Vec<u8>, i64),
    /// It has its name.
    Done,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        let form = std::mem::replace(&mut self.form, Form::Done);
        if matches!(form, Form::Done) {
            return;
        }
        self.ctl.take_back(self.counted);
        if let Some(k) = &self.keeper {
            if self.keep && k.has_parts() {
                return k.note();
            }
            k.forget();
        }
        let token = match &form {
            Form::Memory(..) => return,
            Form::Parts(u) => u.token(),
            _ => String::new(),
        };
        // An open file would only disappear once it is closed.
        drop(form);
        // Nobody can do more about it than to try. The next run looks for leftovers.
        let _ = self.dst.discard(&self.temp, &token);
    }
}

impl Staged<'_> {
    pub fn sum(&self) -> Option<Sum> {
        self.sum
    }
}

fn shown(rel: &str) -> impl Fn(io::Error) -> Error + '_ {
    move |e| Error::io(e, rel)
}

impl<'a> Mover<'a> {
    /// Make a complete copy that nobody notices yet.
    pub fn stage(&self, o: &Order<'_, 'a>, b: &mut Buffers) -> Result<Staged<'a>> {
        let size = o.expected.size;
        let mut choice = self.route.choose(size);
        // Every method knows one that takes over where it does not work.
        for _ in 0..4 {
            match self.attempt(o, &choice, b) {
                Ok(Some(s)) => {
                    if self.permissions {
                        if let (Some(a), Some(z)) = (self.src.local_path(o.from), self.dst.local_path(&s.temp)) {
                            storage::local::copy_security(&a, &z)?;
                        }
                    }
                    return Ok(s);
                }
                Ok(None) => choice = self.route.instead_of(choice.method, size),
                Err(e @ Error::NotFound(_)) => {
                    // The original is gone, or else the folder that the copy belongs in.
                    ensure_unchanged(self.src, o.from, Some(o.expected))?;
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::other(text!("error.internal")))
    }

    /// `None` if this method cannot handle the file.
    fn attempt(&self, o: &Order<'_, 'a>, c: &Choice, b: &mut Buffers) -> Result<Option<Staged<'a>>> {
        self.ctl.check()?;
        match c.method {
            Method::Clone => self.clone_file(o),
            Method::Whole => self.whole(o, b),
            Method::System => self.system(o, c),
            Method::Parts => self.parts(o, c),
            Method::Stream => self.stream(o).map(Some),
        }
    }

    fn staged(&self, o: &Order, form: Form, temp: String) -> Staged<'a> {
        let (dst, ctl) = (self.dst, self.ctl);
        Staged { dst, ctl, form, temp, name: o.from.into(), hash: None, counted: 0, keeper: None, keep: false, seen: None, parts: None, sum: None }
    }

    /// Temporary files are next to their destination: moving a file from one folder to another
    /// would keep the access rights of the first.
    fn temp_name(&self, o: &Order) -> String {
        if self.dst.caps().atomic_write {
            // Nobody sees it under this name until it is finished.
            return o.to.into();
        }
        join(parent(o.to), &storage::temp_name(self.job))
    }

    /// Paths of the original and of the copy, if the operating system can open both.
    fn native(&self, o: &Order, temp: &str) -> Option<(PathBuf, PathBuf)> {
        self.src.local_path(o.from).zip(self.dst.local_path(temp))
    }

    fn clone_file(&self, o: &Order) -> Result<Option<Staged<'a>>> {
        let temp = self.temp_name(o);
        let Some((a, z)) = self.native(o, &temp) else { return Ok(None) };
        let Some(w) = native::copy_clone(&a, &z, &o.expected.into(), self.ctl)? else { return Ok(None) };
        let mut s = self.staged(o, Form::Open(w), temp);
        s.counted = o.expected.size;
        self.ctl.skip(s.counted);
        Ok(Some(s))
    }

    fn whole(&self, o: &Order, b: &mut Buffers) -> Result<Option<Staged<'a>>> {
        let temp = self.temp_name(o);
        let Some((a, z)) = self.native(o, &temp) else { return Ok(None) };
        let Some(w) = native::copy_whole(&a, &z, &o.expected.into(), &mut b.whole, self.ctl)? else { return Ok(None) };
        let mut s = self.staged(o, Form::Open(w), temp);
        s.hash = self.route.verify.then(|| blake3::hash(&b.whole));
        s.sum = s.hash.map(Sum::whole);
        s.counted = o.expected.size;
        self.ctl.pace(s.counted)?;
        Ok(Some(s))
    }

    fn system(&self, o: &Order, c: &Choice) -> Result<Option<Staged<'a>>> {
        let mut s = self.staged(o, Form::Closed, self.temp_name(o));
        let Some((a, z)) = self.native(o, &s.temp) else { return Err(Error::other(text!("error.internal"))) };
        ensure_unchanged(self.src, o.from, Some(o.expected))?;
        s.counted = native::copy_system(&a, &z, c.unbuffered, self.ctl)?;
        if self.route.verify {
            s.hash = Some(checksum_of(self.src, o.from, Some(o.expected), self.ctl)?);
            s.sum = s.hash.map(Sum::whole);
        }
        ensure_unchanged(self.src, o.from, Some(o.expected))?;
        self.reopen(&mut s, o)?;
        Ok(Some(s))
    }

    /// A copy that the operating system can open is stored, compared and renamed that way.
    fn reopen(&self, s: &mut Staged, o: &Order) -> Result<()> {
        if let Some(z) = self.dst.local_path(&s.temp) {
            let w = native::open_copy(&z).map_err(shown(o.to))?;
            let complete = w.seen.size == o.expected.size;
            s.form = Form::Open(w);
            if !complete {
                return Err(Error::other(text!("error.copy_incomplete", path = o.from)));
            }
        }
        Ok(())
    }

    fn parts(&self, o: &Order<'_, 'a>, c: &Choice) -> Result<Option<Staged<'a>>> {
        if let (Some(a), Some(_)) = (self.src.local_path(o.from), self.dst.local_path("")) {
            if native::is_special(&a).map_err(shown(o.from))? {
                return Ok(None);
            }
        }
        if self.src.part_reader(o.from, o.expected, c.unbuffered)?.is_none() {
            // A web server that only sends whole files.
            return Ok(None);
        }
        let now = ensure_unchanged(self.src, o.from, Some(o.expected))?;
        let like = Entry { mtime: now.map_or(o.expected.mtime, |n| n.mtime), ..o.expected.clone() };

        let (part, old) = self.old_version(o).unzip();
        let trace = o.trace.filter(|_| c.checkpoint);
        let mut partial = Partial {
            root: trace.map_or(String::new(), |t| t.checkpoints.root(t.root).to_string()),
            key: trace.map_or("", |t| t.key).to_string(),
            temp: self.temp_name(o),
            token: String::new(),
            source: trace.map_or(String::new(), |t| version_of(t.source, o.expected)),
            size: o.expected.size,
            part: Layout::new(o.expected.size, part.unwrap_or(c.part)).part,
            hashes: vec![],
        };
        let begin = |p: &Partial, token: Option<&str>| {
            self.dst.unfinished(&p.temp, &like, p.layout(), c.unbuffered, token)
        };
        let earlier = trace.and_then(|t| t.checkpoints.find(t.root, t.key));
        let mut unfinished = None;
        if let Some(p) = earlier.filter(|p| (&p.source, p.size) == (&partial.source, partial.size)) {
            match self.still_has(&p).and_then(|_| begin(&p, Some(&p.token))) {
                Ok(u) => (partial, unfinished) = (p, u),
                Err(e) if retry::is_passing(&e) || matches!(e, Error::Cancelled) => return Err(e),
                // Whatever happened to it, starting again always works.
                Err(_) => {
                    let _ = self.dst.discard(&p.temp, &p.token);
                }
            }
        }
        let unfinished = match unfinished {
            Some(u) => u,
            None => {
                partial.hashes.clear();
                match begin(&partial, None)? {
                    Some(u) => u,
                    None => return Ok(None),
                }
            }
        };
        partial.token = unfinished.token();

        let mut s = self.staged(o, Form::Parts(unfinished), partial.temp.clone());
        let Form::Parts(unfinished) = &s.form else { unreachable!() };
        s.keep = c.resumable;
        let (layout, known) = (partial.layout(), partial.hashes.clone());
        s.keeper = trace.map(|t| Keeper::new(t.checkpoints, t.root, partial));
        if let Some(k) = s.keeper.as_ref().filter(|_| !unfinished.token().is_empty()) {
            // Without it, nobody could ever clean up what the server keeps for this file.
            k.note();
        }
        let journal: &dyn Journal = match &s.keeper {
            Some(k) => k,
            None => &NoJournal,
        };
        let done = Transfer {
            layout,
            workers: c.workers,
            verify: self.route.verify,
            downloading: self.route.is_download(),
            ends: &StorageEnds { src: self.src, order: *o, unbuffered: c.unbuffered, unfinished: &**unfinished },
            old: old.as_ref().filter(|_| part == Some(layout.part)),
            journal,
            resumable: c.resumable,
            ctl: self.ctl,
            name: o.from,
        }
        .run(known);
        match done {
            Ok(hashes) => {
                s.sum = Some(Sum::of_parts(layout.part, &hashes));
                s.parts = Some((layout.part, hashes));
            }
            Err(e) => {
                // What was taken from another version, or was not stored correctly, is no help.
                s.keep &= !matches!(e, Error::Stale(_) | Error::Other(_));
                return Err(e);
            }
        }
        s.counted = o.expected.size;
        if !self.dst.caps().atomic_write {
            s.seen = unfinished.finish(None)?;
            s.form = Form::Closed;
            self.reopen(&mut s, o)?;
        }
        Ok(Some(s))
    }

    /// Fails if the parts that a checkpoint lists cannot all be there. Without this, somebody
    /// who deletes unfinished files would leave holes in the finished ones.
    fn still_has(&self, p: &Partial) -> Result<()> {
        if self.dst.caps().atomic_write {
            // The storage counts the parts itself before it puts them together.
            return Ok(());
        }
        let last = p.hashes.iter().rposition(Option::is_some).map(|n| p.layout().range(n));
        let end = last.map_or(0, |(at, len)| at + len as u64);
        match self.dst.stat(&p.temp)? {
            Some(e) if e.kind == Kind::File && e.size >= end => Ok(()),
            _ => Err(Error::Stale(p.temp.clone())),
        }
    }

    /// The version that is there now and the size of its parts, if their checksums are known
    /// and the storage can take them over.
    fn old_version(&self, o: &Order) -> Option<(u64, Old)> {
        let t = o.trace.filter(|_| self.route.to.takes_over)?;
        let known = t.checkpoints.remembered(t.root, t.key)?;
        if o.expected.size.div_ceil(known.part) > select::MOST_PARTS {
            return None;
        }
        let now = self.dst.stat(o.to).ok()??;
        let then = Entry { size: known.size, mtime: known.mtime, tag: known.tag, ..now.clone() };
        now.same_version(&then).then(|| (known.part, Old::new(o.to, now, known.hashes)))
    }

    /// Remember the parts of a file on both sides, as far as that may be of use there.
    fn remember(&self, o: &Order, parts: Option<(u64, Vec<Hash>)>, copy: &Entry) {
        let (Some(t), Some((part, hashes))) = (o.trace, parts) else { return };
        if self.route.to.takes_over {
            t.checkpoints.remember(t.checkpoints.root(t.root), t.key, copy, part, &hashes);
        }
        if self.route.from.takes_over {
            t.checkpoints.remember(t.source, t.key, o.expected, part, &hashes);
        }
    }

    fn stream(&self, o: &Order) -> Result<Staged<'a>> {
        // Some storages make sure by themselves that it is one version from beginning to end.
        let look = || match self.src.caps().checks_reads {
            true => Ok(None),
            false => ensure_unchanged(self.src, o.from, Some(o.expected)),
        };
        look()?;
        let at_once = self.dst.caps().atomic_write;
        let original = self.src.read(o.from, Some(o.expected), self.ctl)?;
        let like = Entry { mtime: original.mtime.unwrap_or(o.expected.mtime), ..o.expected.clone() };
        let form = if at_once { Form::Memory(vec![], like.mtime) } else { Form::Closed };
        let mut s = self.staged(o, form, self.temp_name(o));
        let verify = self.route.verify && !self.dst.caps().checks_writes;
        let mut data = Tap::counted(original.data, self.ctl, verify);
        let written = match &mut s.form {
            Form::Memory(all, _) => data.read_to_end(all).map(|_| None).map_err(shown(o.from)),
            _ => self.dst.write(&s.temp, &mut data, &like, self.ctl),
        };
        s.counted = data.progress();
        if self.ctl.is_cancelled() {
            return Err(Error::Cancelled);
        }
        s.seen = written?;
        look()?;
        if data.progress() != o.expected.size {
            return Err(Error::other(text!("error.copy_incomplete", path = o.from)));
        }
        if at_once {
            return Ok(s);
        }
        s.hash = data.hash();
        s.sum = s.hash.map(Sum::whole);
        if self.dst.local_path(&s.temp).is_some() {
            self.reopen(&mut s, o)?;
        } else if let Some(h) = s.hash.take() {
            // Where versions are known by their times alone, nothing changes them afterwards.
            let version = s.seen.as_ref().filter(|_| self.dst.caps().keeps_mtime);
            if checksum_of(self.dst, &s.temp, version, self.ctl)? != h {
                return Err(Error::other(text!("error.copy_differs", path = o.from)));
            }
        }
        Ok(s)
    }

    /// Give a copy its final name. `over` is the version that it replaces. Without it, this
    /// fails with [`Error::Stale`] if there is something with that name by now. Returns what the
    /// storage shows from then on.
    pub fn publish(&self, mut s: Staged<'a>, o: &Order, over: Option<&Entry>) -> Result<Entry> {
        let replace = over.is_some();
        let mut seen = s.seen.take();
        match &s.form {
            Form::Open(w) => {
                let (Some(a), Some(b)) = (self.dst.local_path(&s.temp), self.dst.local_path(o.to)) else {
                    return Err(Error::other(text!("error.internal")));
                };
                native::publish(&w.file, &a, &b, replace).map_err(|e| match e.kind() {
                    io::ErrorKind::AlreadyExists if !replace => Error::Stale(o.to.into()),
                    _ => Error::io(e, o.to),
                })?;
                let Seen { size, mtime, attrs } = w.seen;
                let entry = || Entry { name: String::new(), kind: Kind::File, size, mtime, attrs, tag: None };
                seen = self.route.to.is_exact().then(entry);
            }
            Form::Closed if replace => self.dst.rename(&s.temp, o.to)?,
            Form::Closed => self.dst.rename_new(&s.temp, o.to)?,
            Form::Parts(u) => seen = u.finish(over)?,
            Form::Memory(data, mtime) => {
                let like = Entry { mtime: *mtime, ..o.expected.clone() };
                seen = Some(self.dst.put(o.to, data, &like, over, self.ctl)?);
            }
            Form::Done => {}
        }
        // Also closes the file, before it is looked up under its new name.
        s.form = Form::Done;
        if let Some(k) = &s.keeper {
            k.forget();
        }
        let entry = match seen {
            Some(e) => Entry { name: file_name(o.to).into(), ..e },
            None => self.dst.stat(o.to)?.ok_or_else(|| Error::other(text!("error.copy_gone", path = o.to)))?,
        };
        if entry.kind != Kind::File || entry.size != o.expected.size {
            return Err(Error::other(text!("error.copy_incomplete", path = o.to)));
        }
        self.remember(o, s.parts.take(), &entry);
        Ok(entry)
    }
}

/// Wait until these copies, which are all in one place, are really stored, and compare them
/// with their originals. Returns the numbers of those that have a problem.
pub fn settle(copies: &[&Staged], ctl: &Control, b: &mut Buffers) -> Vec<(usize, Error)> {
    let mut bad: Vec<(usize, Error)> = Vec::new();
    let open: Vec<(usize, &Whole)> = copies
        .iter()
        .enumerate()
        .filter_map(|(n, s)| match &s.form {
            Form::Open(w) => Some((n, w)),
            _ => None,
        })
        .collect();
    let files: Vec<_> = open.iter().map(|(_, w)| &w.file).collect();
    if native::flush_all(&files).is_err() {
        // Find out which one it was.
        for (n, w) in &open {
            if let Err(e) = w.file.sync_all() {
                bad.push((*n, Error::io(e, &copies[*n].name)));
            }
        }
    }
    for (n, _) in open {
        let s = copies[n];
        let (Some(wanted), Some(path)) = (s.hash, s.dst.local_path(&s.temp)) else { continue };
        if bad.iter().any(|(b, _)| *b == n) {
            continue;
        }
        match native::hash_stored(&path, &mut b.aligned, ctl) {
            Ok(h) if h == wanted => {}
            Ok(_) => bad.push((n, Error::other(text!("error.copy_differs", path = s.name.as_str())))),
            Err(e) => bad.push((n, e)),
        }
    }
    bad
}

/// Reads from one storage and writes to another.
struct StorageEnds<'a> {
    src: &'a dyn Storage,
    order: Order<'a, 'a>,
    unbuffered: bool,
    unfinished: &'a dyn Unfinished,
}

impl Ends for StorageEnds<'_> {
    fn reader(&self) -> Result<Box<dyn PartReader>> {
        let Order { from, expected, .. } = self.order;
        self.src.part_reader(from, expected, self.unbuffered)?.ok_or_else(|| Error::other(text!("error.internal")))
    }
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        self.unfinished.writer()
    }
    fn checks_itself(&self) -> bool {
        self.unfinished.checks_itself()
    }
    fn check_original(&self) -> Result<()> {
        let Order { from, expected, .. } = self.order;
        ensure_unchanged(self.src, from, Some(expected)).map(drop)
    }
}
