//! Change detection and decisions. Performs no I/O of its own.
//!
//! Each root is compared with its own record from the last synchronization, so roots never
//! need a common clock. Records that belong to the same synchronized version of an item
//! share a `version` number; a root whose copy failed keeps its older number and is
//! recognised as outdated next time.

use crate::filter::{FilterSet, Status};
use crate::i18n::Text;
use crate::scan::{Block, Scan};
use crate::storage::{Caps, Entry, Kind};
use crate::text;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// FAT stores times in steps of two seconds.
const TIME_TOLERANCE: i64 = 2_000_000_000;
const HOUR: i64 = 3_600_000_000_000;
/// Jobs smaller than this never trigger the "more than half" warnings.
const MIN_ITEMS_FOR_RATIO: usize = 10;

/// What one root looked like after the last synchronization of an item.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub rel: String,
    pub entry: Entry,
    pub version: i64,
}

/// `records[key][root]`
pub type Records = HashMap<String, Vec<Option<Record>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SideState {
    Unchanged,
    Modified,
    New,
    Deleted,
    Absent,
    /// Copied here since the analysis.
    Synced,
}

#[derive(Debug, Clone)]
pub struct Side {
    pub rel: Option<String>,
    pub entry: Option<Entry>,
    pub state: SideState,
    pub version: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", content = "root", rename_all = "snake_case")]
pub enum Action {
    Nothing,
    /// Make every other root like this one.
    CopyFrom(usize),
    DeleteAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    New,
    Changed,
    Deleted,
    Unchanged,
    Excluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// Different changes on more than one root.
    ModifiedTwice,
    ModifiedAndDeleted,
    /// A file on one root, a folder on another.
    KindMismatch,
    /// Equal sizes and times, but the contents differ. Only found by reading them.
    Contents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    Pending,
    Done,
    Failed,
    Skipped,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub key: String,
    /// Spelling to show and to use for new copies.
    pub rel: String,
    pub kind: Kind,
    pub sides: Vec<Side>,
    /// `equal[i]`: root `i` holds the same version as the reference root of its group.
    group: Vec<Option<usize>>,
    pub status: ItemStatus,
    pub question: Option<Question>,
    pub dest_newer: bool,
    pub proposed: Action,
    pub action: Action,
    pub overridden: bool,
    pub progress: Progress,
    pub note: Option<Text>,
}

impl Item {
    /// Roots that `action` would write to or delete from.
    pub fn targets(&self, rules: &Rules) -> Vec<usize> {
        match self.action {
            Action::Nothing => Vec::new(),
            Action::DeleteAll => {
                (0..self.sides.len()).filter(|i| self.sides[*i].entry.is_some()).collect()
            }
            Action::CopyFrom(s) => (0..self.sides.len())
                .filter(|t| *t != s)
                .filter(|t| match &self.sides[*t].entry {
                    None => true,
                    Some(_) if self.sides[*t].state == SideState::Synced => true,
                    Some(_) => {
                        self.group[*t] != self.group[s]
                            && (rules.propagate_modifications || self.overridden)
                    }
                })
                .collect(),
        }
    }

    /// All roots hold the same version already.
    pub fn in_sync(&self) -> bool {
        self.group.iter().all(|g| g.is_some() && *g == self.group[0])
    }

    /// Number of the recorded version, if all roots still look exactly like it.
    pub fn recorded(&self) -> Option<i64> {
        let v = self.sides[0].version;
        v.filter(|_| self.sides.iter().all(|s| s.state == SideState::Unchanged && s.version == v))
    }

    /// Roots holding the same version as `root`, including itself.
    pub fn same_as(&self, root: usize) -> Vec<usize> {
        (0..self.sides.len())
            .filter(|i| self.sides[*i].entry.is_some() && self.group[*i] == self.group[root])
            .collect()
    }

    /// Needs its records refreshed although no data has to move.
    pub fn needs_record(&self) -> bool {
        self.in_sync()
            && self.sides.iter().any(|s| s.state != SideState::Unchanged || s.version != self.sides[0].version)
    }

    /// The contents turned out to be different, although nothing else shows it. Roots with the
    /// same number in `groups` hold the same contents. Nothing is proposed: that takes somebody
    /// who knows the file.
    pub fn found_different(&mut self, groups: &[usize], note: Text) {
        self.group = groups.iter().zip(&self.sides).map(|(g, s)| s.entry.as_ref().map(|_| *g)).collect();
        self.status = ItemStatus::Changed;
        self.question = Some(Question::Contents);
        (self.proposed, self.action, self.overridden) = (Action::Nothing, Action::Nothing, false);
        self.note = Some(note);
    }

    /// Choose a different action. Returns `false` and changes nothing if that is not possible.
    /// Copying from a root that lacks the item is refused: a copy must never turn into a deletion.
    pub fn choose(&mut self, action: Action) -> bool {
        let possible = self.status != ItemStatus::Excluded
            && match action {
                Action::CopyFrom(s) => self.sides.get(s).is_some_and(|x| x.entry.is_some()),
                Action::Nothing | Action::DeleteAll => true,
            };
        if possible {
            self.action = action;
            self.overridden = action != self.proposed;
        }
        possible
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Rules {
    pub source: Option<usize>,
    pub propagate_deletions: bool,
    pub propagate_modifications: bool,
    pub ignore_dst: bool,
}

/// Compare the contents of one item on two roots. Only asked when sizes are equal and
/// times cannot be compared. `None` means it could not be determined.
pub type SameContent<'a> = &'a dyn Fn(usize, &str, usize, &str) -> Option<bool>;

#[derive(Debug, Default)]
pub struct Plan {
    pub items: Vec<Item>,
    /// Records of items that no longer exist anywhere.
    pub forgotten: Vec<String>,
    /// Files that had a record on every root before this analysis.
    pub known_files: usize,
    /// Roots that held files after the last synchronization and hold none now.
    pub emptied_roots: Vec<usize>,
}

impl Plan {
    pub fn deletions(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.kind == Kind::File && i.action == Action::DeleteAll)
            .count()
    }

    /// Conflicts for which nothing will be done.
    pub fn undecided(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.question.is_some() && i.action == Action::Nothing && i.status != ItemStatus::Excluded)
            .count()
    }

    pub fn substantial_difference(&self) -> bool {
        let files = || self.items.iter().filter(|i| i.kind == Kind::File && i.status != ItemStatus::Excluded);
        let total = files().count();
        let differing = files().filter(|i| i.status != ItemStatus::Unchanged).count();
        total >= MIN_ITEMS_FOR_RATIO && differing * 2 > total
    }

    pub fn mass_deletion(&self) -> bool {
        let n = self.deletions();
        n > 0
            && (!self.emptied_roots.is_empty()
                || (n >= MIN_ITEMS_FOR_RATIO && n * 2 > self.known_files))
    }
}

pub fn build(
    scans: &[Scan],
    records: &Records,
    caps: &[Caps],
    rules: &Rules,
    filters: &FilterSet,
    same_content: SameContent,
) -> Plan {
    let n = scans.len();
    let mut plan = Plan::default();
    let mut blocked: HashMap<&str, &Block> = HashMap::new();
    for s in scans {
        blocked.extend(s.blocked.iter().map(|(k, (b, _))| (k.as_str(), b)));
    }

    let mut keys: HashSet<&str> = records.keys().map(String::as_str).collect();
    for s in scans {
        keys.extend(s.items.keys().map(String::as_str));
        keys.extend(s.blocked.keys().map(String::as_str));
    }
    let mut keys: Vec<&str> = keys.into_iter().collect();
    keys.sort_unstable();

    for key in keys {
        let recs = records.get(key);
        let rec = |i: usize| recs.and_then(|r| r.get(i)).and_then(|r| r.as_ref());
        let sides: Vec<Side> = (0..n)
            .map(|i| {
                let found = scans[i].items.get(key).or_else(|| scans[i].blocked.get(key).map(|(_, f)| f));
                let state = match (found, rec(i)) {
                    (Some(f), Some(r)) if f.entry.same_version(&r.entry) => SideState::Unchanged,
                    (Some(f), Some(r)) if rules.ignore_dst && hour_apart(&f.entry, &r.entry) => {
                        SideState::Unchanged
                    }
                    (Some(_), Some(_)) => SideState::Modified,
                    (Some(_), None) => SideState::New,
                    (None, Some(_)) => SideState::Deleted,
                    (None, None) => SideState::Absent,
                };
                Side {
                    rel: found.map(|f| f.rel.clone()),
                    entry: found.map(|f| f.entry.clone()),
                    state,
                    version: rec(i).map(|r| r.version),
                }
            })
            .collect();

        if recs.is_some() && (0..n).any(|i| rec(i).is_some_and(|r| r.entry.kind == Kind::File)) {
            plan.known_files += 1;
        }

        let block = blocking(key, &blocked);
        if sides.iter().all(|s| s.entry.is_none()) {
            // Unknown contents are not the same as absent contents.
            if block.is_none() {
                plan.forgotten.push(key.to_string());
            }
            continue;
        }

        let first = sides.iter().position(|s| s.entry.is_some()).unwrap_or(0);
        let preferred = rules.source.filter(|s| sides[*s].entry.is_some()).unwrap_or(first);
        let mut item = Item {
            key: key.to_string(),
            rel: sides[preferred].rel.clone().unwrap_or_default(),
            kind: sides[preferred].entry.as_ref().map_or(Kind::File, |e| e.kind),
            group: vec![None; n],
            sides,
            status: ItemStatus::Unchanged,
            question: None,
            dest_newer: false,
            proposed: Action::Nothing,
            action: Action::Nothing,
            overridden: false,
            progress: Progress::Pending,
            note: None,
        };

        if let Some(b) = block {
            item.status = ItemStatus::Excluded;
            item.note = Some(match b {
                Block::Excluded(why) => why.clone(),
                Block::Special => text!("note.special"),
                Block::NameClash => text!("note.name_clash"),
                Block::Unreadable(e) => text!("note.unreadable", error = e.clone()),
            });
            plan.items.push(item);
            continue;
        }

        assign_groups(&mut item, caps, rules, same_content);
        decide(&mut item, caps, rules);

        let status = match item.status {
            ItemStatus::New => Status::New,
            ItemStatus::Changed => Status::Changed,
            ItemStatus::Deleted => Status::Deleted,
            _ => Status::Unchanged,
        };
        let entries: Vec<&Entry> = item.sides.iter().filter_map(|s| s.entry.as_ref()).collect();
        if let Some(why) = filters.excludes(&item.rel, item.kind, &entries, status) {
            item.status = ItemStatus::Excluded;
            item.note = Some(why);
            item.action = Action::Nothing;
            item.question = None;
            item.dest_newer = false;
        }
        item.proposed = item.action;
        plan.items.push(item);
    }

    keep_needed_folders(&mut plan.items);
    plan.emptied_roots = (0..n)
        .filter(|i| {
            scans[*i].items.values().all(|f| f.entry.kind != Kind::File)
                && records.values().any(|r| {
                    r.get(*i).and_then(|r| r.as_ref()).is_some_and(|r| r.entry.kind == Kind::File)
                })
        })
        .collect();
    plan
}

/// The block that covers a key itself or one of its ancestors.
fn blocking<'a>(key: &str, blocked: &HashMap<&str, &'a Block>) -> Option<&'a Block> {
    if blocked.is_empty() {
        return None;
    }
    let mut k = key;
    loop {
        if let Some(b) = blocked.get(k) {
            return Some(b);
        }
        k = k.rsplit_once('/')?.0;
    }
}

/// Some file systems store times less precisely than others.
pub fn same_time(a: i64, b: i64) -> bool {
    a.abs_diff(b) <= TIME_TOLERANCE as u64
}

pub(crate) fn hour_apart(a: &Entry, b: &Entry) -> bool {
    a.kind == b.kind
        && a.size == b.size
        && ((a.mtime - b.mtime).abs() - HOUR).abs() <= TIME_TOLERANCE
}

fn assign_groups(item: &mut Item, caps: &[Caps], rules: &Rules, same_content: SameContent) {
    let n = item.sides.len();
    for i in 0..n {
        if item.sides[i].entry.is_none() {
            continue;
        }
        let twin = (0..i).find(|j| item.group[*j] == Some(*j) && equal(item, *j, i, caps, rules, same_content));
        item.group[i] = Some(twin.unwrap_or(i));
    }
}

fn equal(item: &Item, i: usize, j: usize, caps: &[Caps], rules: &Rules, same_content: SameContent) -> bool {
    let (a, b) = (&item.sides[i], &item.sides[j]);
    let (Some(ea), Some(eb)) = (&a.entry, &b.entry) else { return false };
    if ea.kind != eb.kind {
        return false;
    }
    if ea.kind == Kind::Folder {
        return true;
    }
    if a.state == SideState::Unchanged && b.state == SideState::Unchanged {
        return a.version == b.version;
    }
    if ea.size != eb.size {
        return false;
    }
    if caps[i].keeps_mtime && caps[j].keeps_mtime {
        return same_time(ea.mtime, eb.mtime) || (rules.ignore_dst && hour_apart(ea, eb));
    }
    match (&a.rel, &b.rel) {
        // When in doubt the versions count as different, which asks the user.
        (Some(ra), Some(rb)) => same_content(i, ra, j, rb).unwrap_or(false),
        _ => false,
    }
}

fn decide(item: &mut Item, caps: &[Caps], rules: &Rules) {
    if item.in_sync() {
        return;
    }
    let present: Vec<usize> = (0..item.sides.len()).filter(|i| item.sides[*i].entry.is_some()).collect();
    let kind = |i: usize| item.sides[i].entry.as_ref().map(|e| e.kind);
    if present.iter().any(|i| kind(*i) != kind(present[0])) {
        item.status = ItemStatus::Changed;
        item.question = Some(Question::KindMismatch);
        return;
    }
    match rules.source {
        Some(s) => decide_one_way(item, s, &present, caps, rules),
        None => decide_all_way(item, &present, rules),
    }
    // A copy that would not write anywhere is no action at all.
    if matches!(item.action, Action::CopyFrom(_)) && item.targets(rules).is_empty() {
        item.action = Action::Nothing;
    }
}

fn decide_all_way(item: &mut Item, present: &[usize], rules: &Rules) {
    let state = |i: usize| item.sides[i].state;
    let changed: Vec<usize> = present
        .iter()
        .copied()
        .filter(|i| matches!(state(*i), SideState::New | SideState::Modified))
        .collect();
    let deleted_version =
        item.sides.iter().filter(|s| s.state == SideState::Deleted).filter_map(|s| s.version).max();

    if changed.is_empty() {
        let latest = present.iter().copied().max_by_key(|i| (item.sides[*i].version, std::cmp::Reverse(*i)));
        let Some(latest) = latest else { return };
        match deleted_version {
            // The version that was deleted is the current one.
            Some(v) if Some(v) >= item.sides[latest].version => {
                item.status = ItemStatus::Deleted;
                item.action = if rules.propagate_deletions { Action::DeleteAll } else { Action::Nothing };
            }
            // An earlier copy failed: that root is behind, or an outdated copy was deleted.
            _ => {
                let missing = present.len() < item.sides.len();
                item.status = if missing { ItemStatus::New } else { ItemStatus::Changed };
                item.action = Action::CopyFrom(latest);
            }
        }
        return;
    }

    let first = changed[0];
    let all_same = changed.iter().all(|i| item.group[*i] == item.group[first]);
    let only_new = present.iter().all(|i| state(*i) == SideState::New) && deleted_version.is_none();
    item.status = if only_new && all_same { ItemStatus::New } else { ItemStatus::Changed };
    item.action = Action::CopyFrom(first);
    if !all_same {
        item.question = Some(Question::ModifiedTwice);
        item.action = newest(item, &changed).map_or(Action::Nothing, Action::CopyFrom);
    } else if deleted_version.is_some() {
        item.question = Some(Question::ModifiedAndDeleted);
    }
}

fn decide_one_way(item: &mut Item, s: usize, present: &[usize], caps: &[Caps], rules: &Rules) {
    let others = || present.iter().copied().filter(|i| *i != s);
    let source = &item.sides[s];
    if let Some(src) = &source.entry {
        item.dest_newer = others().any(|t| {
            let side = &item.sides[t];
            // Some storages only know when a file was sent to them.
            let comparable = caps[s].keeps_mtime && caps[t].keeps_mtime;
            item.group[t] != item.group[s]
                && (side.state == SideState::Modified
                    || comparable && side.entry.as_ref().is_some_and(|e| e.mtime > src.mtime + TIME_TOLERANCE))
        }) && rules.propagate_modifications;
        item.status = if others().next().is_none() { ItemStatus::New } else { ItemStatus::Changed };
        item.action = Action::CopyFrom(s);
    } else if source.state == SideState::Deleted {
        if others().all(|t| item.sides[t].state == SideState::Unchanged) {
            item.status = ItemStatus::Deleted;
            item.action = if rules.propagate_deletions { Action::DeleteAll } else { Action::Nothing };
        } else {
            item.status = ItemStatus::Changed;
            item.question = Some(Question::ModifiedAndDeleted);
        }
    } else {
        // Never was on the source: not this job's business.
        item.status = ItemStatus::New;
        item.note = Some(text!("note.only_in_destination"));
    }
}

/// The most recent of several versions, or `None` when that is not clear.
fn newest(item: &Item, among: &[usize]) -> Option<usize> {
    let time = |i: usize| item.sides[i].entry.as_ref().map_or(i64::MIN, |e| e.mtime);
    let best = among.iter().copied().max_by_key(|i| time(*i))?;
    let unique = among
        .iter()
        .all(|i| item.group[*i] == item.group[best] || time(best) - time(*i) > TIME_TOLERANCE);
    unique.then_some(best)
}

/// A folder must not be deleted while something inside it stays.
fn keep_needed_folders(items: &mut [Item]) {
    let mut needed: HashSet<String> = HashSet::new();
    for i in items.iter().filter(|i| i.action != Action::DeleteAll) {
        let mut k = i.key.as_str();
        while let Some((p, _)) = k.rsplit_once('/') {
            if !needed.insert(p.to_string()) {
                break;
            }
            k = p;
        }
    }
    for i in items.iter_mut() {
        if i.kind == Kind::Folder && i.action == Action::DeleteAll && needed.contains(&i.key) {
            i.action = Action::Nothing;
            i.proposed = Action::Nothing;
            i.note = Some(text!("note.folder_needed"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Found;

    const SEC: i64 = 1_000_000_000;

    fn file(size: u64, sec: i64) -> Entry {
        Entry { name: "f".into(), kind: Kind::File, size, mtime: sec * SEC, attrs: 0, tag: None }
    }
    fn folder() -> Entry {
        Entry { kind: Kind::Folder, ..file(0, 0) }
    }
    const CAPS: Caps = Caps { keeps_mtime: true, case_insensitive: true, atomic_write: false, checks_writes: false, checks_reads: false };
    const ALL: Rules =
        Rules { source: None, propagate_deletions: true, propagate_modifications: true, ignore_dst: false };
    const ONE: Rules = Rules { source: Some(0), ..ALL };

    /// `now[root]` and `before[root]` for a single item called `f`.
    fn one(now: &[Option<Entry>], before: &[Option<Entry>], rules: &Rules) -> Option<Item> {
        let before = before.iter().map(|e| e.clone().map(|e| (e, 1))).collect::<Vec<_>>();
        versioned(now, &before, rules)
    }

    fn versioned(now: &[Option<Entry>], before: &[Option<(Entry, i64)>], rules: &Rules) -> Option<Item> {
        let scans: Vec<Scan> = now
            .iter()
            .map(|e| {
                let mut s = Scan::default();
                if let Some(e) = e {
                    s.items.insert("f".into(), Found { rel: "f".into(), entry: e.clone() });
                }
                s
            })
            .collect();
        let mut records = Records::new();
        if before.iter().any(Option::is_some) {
            let r = before
                .iter()
                .map(|e| e.clone().map(|(entry, version)| Record { rel: "f".into(), entry, version }))
                .collect();
            records.insert("f".into(), r);
        }
        let caps = vec![CAPS; now.len()];
        build(&scans, &records, &caps, rules, &FilterSet::default(), &|_, _, _, _| None).items.pop()
    }

    fn v(n: i64) -> Option<Entry> {
        Some(file(n as u64, n * 100))
    }

    #[test]
    fn all_way_basic_changes() {
        let i = one(&[v(1), None], &[None, None], &ALL).unwrap();
        assert_eq!((i.status, i.action), (ItemStatus::New, Action::CopyFrom(0)));
        let i = one(&[v(1), v(2)], &[v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.status, i.action, i.question), (ItemStatus::Changed, Action::CopyFrom(1), None));
        let i = one(&[v(1), None], &[v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.status, i.action), (ItemStatus::Deleted, Action::DeleteAll));
        assert_eq!(i.targets(&ALL), vec![0]);
        let i = one(&[v(1), v(1)], &[v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.status, i.needs_record()), (ItemStatus::Unchanged, false));
    }

    #[test]
    fn an_older_file_that_replaced_a_newer_one_is_still_the_change() {
        // Restoring an old backup makes the time go backwards; the record tells it apart.
        let i = one(&[v(1), v(5)], &[v(5), v(5)], &ALL).unwrap();
        assert_eq!((i.action, i.question), (Action::CopyFrom(0), None));
    }

    #[test]
    fn conflicts_are_questionable() {
        let i = one(&[v(2), v(3)], &[v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.question, i.action), (Some(Question::ModifiedTwice), Action::CopyFrom(1)));
        let i = one(&[v(2), v(3)], &[None, None], &ALL).unwrap();
        assert_eq!(i.question, Some(Question::ModifiedTwice));
        // Same time, different size: no basis for a proposal.
        let i = one(&[Some(file(5, 9)), Some(file(6, 9))], &[v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.question, i.action), (Some(Question::ModifiedTwice), Action::Nothing));
        // The same change made on both sides is no conflict.
        let i = one(&[v(2), v(2)], &[v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.question, i.status, i.needs_record()), (None, ItemStatus::Unchanged, true));
    }

    #[test]
    fn a_modified_file_beats_a_deletion() {
        for (now, src) in [([v(2), None], 0), ([None, v(2)], 1)] {
            let i = one(&now, &[v(1), v(1)], &ALL).unwrap();
            assert_eq!((i.question, i.action), (Some(Question::ModifiedAndDeleted), Action::CopyFrom(src)));
        }
    }

    #[test]
    fn switches_limit_what_happens() {
        let keep = Rules { propagate_deletions: false, ..ALL };
        assert_eq!(one(&[v(1), None], &[v(1), v(1)], &keep).unwrap().action, Action::Nothing);
        let no_mod = Rules { propagate_modifications: false, ..ALL };
        assert_eq!(one(&[v(2), v(1)], &[v(1), v(1)], &no_mod).unwrap().action, Action::Nothing);
        assert_eq!(one(&[v(1), None], &[None, None], &no_mod).unwrap().action, Action::CopyFrom(0));
    }

    #[test]
    fn one_way() {
        let i = one(&[v(1), None], &[None, None], &ONE).unwrap();
        assert_eq!(i.action, Action::CopyFrom(0));
        // Deleted in the destination: restored from the source.
        assert_eq!(one(&[v(1), None], &[v(1), v(1)], &ONE).unwrap().action, Action::CopyFrom(0));
        // Changed in the destination: overwritten, with a warning.
        let i = one(&[v(1), v(2)], &[v(1), v(1)], &ONE).unwrap();
        assert_eq!((i.action, i.dest_newer), (Action::CopyFrom(0), true));
        // Deleted on the source.
        assert_eq!(one(&[None, v(1)], &[v(1), v(1)], &ONE).unwrap().action, Action::DeleteAll);
        let i = one(&[None, v(2)], &[v(1), v(1)], &ONE).unwrap();
        assert_eq!((i.action, i.question), (Action::Nothing, Some(Question::ModifiedAndDeleted)));
        // Never on the source: untouched even with deletions on.
        assert_eq!(one(&[None, v(1)], &[None, None], &ONE).unwrap().action, Action::Nothing);
        assert_eq!(one(&[None, v(1)], &[None, v(1)], &ONE).unwrap().action, Action::Nothing);
    }

    #[test]
    fn three_roots() {
        let i = one(&[v(1), v(2), v(1)], &[v(1), v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.action, i.targets(&ALL)), (Action::CopyFrom(1), vec![0, 2]));
        let i = one(&[v(1), None, v(1)], &[v(1), v(1), v(1)], &ALL).unwrap();
        assert_eq!((i.action, i.targets(&ALL)), (Action::DeleteAll, vec![0, 2]));
        // A folder that was added to the job receives everything.
        let i = one(&[v(1), v(1), None], &[v(1), v(1), None], &ALL).unwrap();
        assert_eq!((i.action, i.targets(&ALL)), (Action::CopyFrom(0), vec![2]));
    }

    #[test]
    fn a_root_that_missed_an_update_catches_up() {
        let old = |n| v(n).map(|e| (e, 1));
        let new = |n| v(n).map(|e| (e, 2));
        let i = versioned(&[v(2), v(2), v(1)], &[new(2), new(2), old(1)], &ALL).unwrap();
        assert_eq!((i.action, i.targets(&ALL), i.question), (Action::CopyFrom(0), vec![2], None));
        // Deleting the outdated copy must not delete the current ones.
        let i = versioned(&[v(2), v(2), None], &[new(2), new(2), old(1)], &ALL).unwrap();
        assert_eq!(i.action, Action::CopyFrom(0));
    }

    #[test]
    fn times() {
        let near = Some(Entry { mtime: 100 * SEC + SEC, ..file(1, 100) });
        assert_eq!(one(&[v(1), near], &[None, None], &ALL).unwrap().status, ItemStatus::Unchanged);
        let hour = Some(file(1, 100 + 3600));
        assert!(one(&[v(1), hour.clone()], &[None, None], &ALL).unwrap().question.is_some());
        let dst = Rules { ignore_dst: true, ..ALL };
        assert_eq!(one(&[v(1), hour.clone()], &[None, None], &dst).unwrap().status, ItemStatus::Unchanged);
        assert_eq!(one(&[v(1), hour], &[v(1), v(1)], &dst).unwrap().status, ItemStatus::Unchanged);
    }

    #[test]
    fn file_versus_folder_is_left_to_the_user() {
        let i = one(&[v(1), Some(folder())], &[None, None], &ALL).unwrap();
        assert_eq!((i.question, i.action), (Some(Question::KindMismatch), Action::Nothing));
    }

    #[test]
    fn choosing_a_copy_never_deletes() {
        let mut i = one(&[v(1), None], &[None, None], &ALL).unwrap();
        assert!(!i.choose(Action::CopyFrom(1)), "there is nothing to copy");
        assert!(!i.choose(Action::CopyFrom(9)));
        assert_eq!((i.action, i.overridden), (Action::CopyFrom(0), false));
        assert!(i.choose(Action::DeleteAll) && i.overridden);
        assert!(i.choose(Action::CopyFrom(0)) && !i.overridden);
    }

    /// Every combination of two roots with absent / v1 / v2 / v3 now and absent / v1 before.
    /// Checks invariants instead of individual results.
    #[test]
    fn no_combination_loses_unsaved_data() {
        let versions = [None, v(1), v(2), v(3)];
        let records = [None, v(1)];
        for rules in [ALL, ONE] {
            for a in &versions {
                for b in &versions {
                    for ra in &records {
                        for rb in &records {
                            let now = [a.clone(), b.clone()];
                            let Some(i) = one(&now, &[ra.clone(), rb.clone()], &rules) else {
                                assert!(a.is_none() && b.is_none());
                                continue;
                            };
                            let ctx = format!("{rules:?} now={now:?} before={ra:?},{rb:?} -> {i:?}");
                            for t in i.targets(&rules) {
                                let side = &i.sides[t];
                                let unsaved = matches!(side.state, SideState::New | SideState::Modified);
                                // Overwriting or deleting unsaved data must always be flagged.
                                if side.entry.is_some() && unsaved {
                                    assert!(i.question.is_some() || i.dest_newer || rules.source.is_some(), "{ctx}");
                                    assert_ne!(i.action, Action::DeleteAll, "{ctx}");
                                }
                            }
                            // Deletion requires proof of an earlier synchronization.
                            if i.action == Action::DeleteAll {
                                assert!(i.sides.iter().any(|s| s.state == SideState::Deleted), "{ctx}");
                            }
                        }
                    }
                }
            }
        }
    }

    fn tree(paths: &[(&str, Entry)]) -> Scan {
        let mut s = Scan::default();
        for (p, e) in paths {
            s.items.insert(p.to_string(), Found { rel: p.to_string(), entry: e.clone() });
        }
        s
    }

    fn synced(paths: &[(&str, Entry)]) -> Records {
        paths
            .iter()
            .map(|(p, e)| {
                let r = Some(Record { rel: p.to_string(), entry: e.clone(), version: 1 });
                (p.to_string(), vec![r.clone(), r])
            })
            .collect()
    }

    fn plan(a: Scan, b: Scan, rec: &Records) -> Plan {
        build(&[a, b], rec, &[CAPS, CAPS], &ALL, &FilterSet::default(), &|_, _, _, _| None)
    }

    #[test]
    fn unreadable_folder_protects_its_contents() {
        let all = [("d", folder()), ("d/x", file(1, 1)), ("d/s/y", file(1, 1))];
        let mut a = Scan::default();
        a.blocked.insert(
            "d".into(),
            (Block::Unreadable("denied".into()), Found { rel: "d".into(), entry: folder() }),
        );
        let p = plan(a, tree(&all), &synced(&all));
        assert_eq!(p.deletions(), 0);
        assert!(p.items.iter().all(|i| i.action == Action::Nothing && i.status == ItemStatus::Excluded));
        assert!(p.forgotten.is_empty());
    }

    #[test]
    fn folder_with_a_new_file_survives_its_deletion() {
        let old = [("d", folder()), ("d/x", file(1, 1))];
        let b = tree(&[("d", folder()), ("d/x", file(1, 1)), ("d/new", file(1, 1))]);
        let p = plan(Scan::default(), b, &synced(&old));
        let act = |k: &str| p.items.iter().find(|i| i.key == k).unwrap().action;
        assert_eq!(act("d"), Action::Nothing);
        assert_eq!(act("d/x"), Action::DeleteAll);
        assert_eq!(act("d/new"), Action::CopyFrom(1));
    }

    #[test]
    fn an_emptied_root_is_reported() {
        let old = [("x", file(1, 1))];
        let p = plan(Scan::default(), tree(&old), &synced(&old));
        assert_eq!(p.emptied_roots, vec![0]);
        assert!(p.mass_deletion());
        let two = [("x", file(1, 1)), ("y", file(1, 1))];
        assert!(!plan(tree(&old), tree(&two), &synced(&two)).mass_deletion());
    }

    /// Some storages show when a file was sent to them instead of when it was changed.
    #[test]
    fn times_that_a_storage_does_not_keep_are_no_reason_for_a_warning() {
        const CLOUD: Caps = Caps { keeps_mtime: false, ..CAPS };
        let version = |size, sec, tag: &str| Entry { tag: Some(tag.into()), ..file(size, sec) };
        let scan = |entry: Entry| Scan { items: HashMap::from([("f".into(), Found { rel: "f".into(), entry })]), ..Default::default() };
        let record = |entry: Entry| Some(Record { rel: "f".into(), entry, version: 1 });
        let records = Records::from([("f".into(), vec![record(version(1, 10, "a")), record(version(1, 100, "x"))])]);
        let newer = |caps: [Caps; 2], there: &str| {
            // Changed here, at a time before it was sent there last.
            let scans = [scan(version(2, 50, "b")), scan(version(1, 100, there))];
            build(&scans, &records, &caps, &ONE, &FilterSet::default(), &|_, _, _, _| None).items[0].dest_newer
        };
        assert!(newer([CAPS, CAPS], "x"));
        assert!(!newer([CAPS, CLOUD], "x"));
        assert!(newer([CAPS, CLOUD], "y"), "somebody has changed it there");
    }
}
