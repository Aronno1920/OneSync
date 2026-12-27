//! Inclusion and exclusion filters.
//!
//! Patterns are relative to the synchronization root. A leading separator anchors the
//! pattern to the root; otherwise it matches the last components of a path at any depth.
//! `*` and `?` never match a separator.
//!
//! Precedence, in this order:
//! 1. A folder that an exclusion filter matches is left out with everything in it.
//! 2. An item that an exclusion filter matches is left out, whatever the inclusion filters say.
//! 3. Without inclusion filters everything else takes part.
//! 4. Otherwise an item takes part when at least one inclusion filter matches it, or when it
//!    is inside a folder that an inclusion filter names without `*` and `?`.
//!
//! The order of the filters in a list has no meaning. Scanning, comparison, the list of
//! results and synchronization all use the one decision made here, and so does the
//! check that shows the user what happens to a path.

use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::model::{ApplyTo, AttributeFilter, Filter, Tri};
use crate::storage::{attr, check_rel, is_reserved, join, Entry, Kind};
use crate::text;
use serde::Serialize;

/// Change status of an item, as far as filters are concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    New,
    Changed,
    Deleted,
    Unchanged,
}

#[derive(Debug, Clone)]
struct Pattern {
    anchored: bool,
    parts: Vec<Vec<char>>,
}

impl Pattern {
    fn parse(text: &str) -> Self {
        let text = text.trim().replace('\\', "/").to_lowercase();
        let anchored = text.starts_with('/');
        let parts = text
            .split('/')
            .filter(|p| !p.is_empty())
            // DOS convention: `*.*` means every name, with or without an extension.
            .map(|p| if p == "*.*" { vec!['*'] } else { p.chars().collect() })
            .collect();
        Self { anchored, parts }
    }

    fn is_literal(&self) -> bool {
        self.parts.iter().flatten().all(|c| *c != '*' && *c != '?')
    }

    /// `path` holds lower-case components.
    fn matches(&self, path: &[Vec<char>]) -> bool {
        let n = self.parts.len();
        if n == 0 || path.len() < n || (self.anchored && path.len() != n) {
            return false;
        }
        self.parts.iter().zip(&path[path.len() - n..]).all(|(p, t)| wildcard(p, t))
    }

    /// Whether something inside this folder can match an anchored pattern.
    fn leads_through(&self, folder: &[Vec<char>]) -> bool {
        self.anchored
            && self.parts.len() > folder.len()
            && self.parts.iter().zip(folder).all(|(p, t)| wildcard(p, t))
    }
}

/// Iterative `*` / `?` matching, linear in practice and free of deep recursion.
fn wildcard(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    No,
    /// Depends on properties that are not known, such as the size.
    Maybe,
    Yes,
}

/// What is known about an item besides its path: its present versions and what happened to it.
type Facts<'a> = Option<(&'a [&'a Entry], Status)>;

#[derive(Debug, Clone)]
struct Compiled {
    filter: Filter,
    pattern: Pattern,
    any_status: bool,
    /// Only the path and the kind matter.
    unconditional: bool,
}

impl Compiled {
    fn new(f: &Filter) -> Self {
        let any_status = f.on_new && f.on_changed && f.on_deleted;
        let mut plain = Filter::new(&f.pattern, f.apply_to);
        (plain.on_new, plain.on_changed, plain.on_deleted) = (f.on_new, f.on_changed, f.on_deleted);
        Self { pattern: Pattern::parse(&f.pattern), any_status, unconditional: any_status && plain == *f, filter: f.clone() }
    }

    fn applies_to(&self, kind: Kind) -> bool {
        match self.filter.apply_to {
            ApplyTo::FilesAndFolders => true,
            ApplyTo::Files | ApplyTo::FilesInSubfolders => kind == Kind::File,
            ApplyTo::Folders => kind == Kind::Folder,
        }
    }

    /// Names a folder that stands for its entire content.
    fn names_a_folder(&self) -> bool {
        self.pattern.is_literal()
            && !self.pattern.parts.is_empty()
            && matches!(self.filter.apply_to, ApplyTo::FilesAndFolders | ApplyTo::Folders)
            && (self.pattern.anchored || self.unconditional)
    }

    /// Names a folder that this path is in, as `\My Pictures\Summer 2005` does for its photos.
    fn names_a_parent(&self, path: &[Vec<char>]) -> bool {
        self.names_a_folder() && (1..path.len()).any(|n| self.pattern.matches(&path[..n]))
    }

    fn status_ok(&self, status: Status) -> bool {
        self.any_status
            || match status {
                Status::New => self.filter.on_new,
                Status::Changed => self.filter.on_changed,
                Status::Deleted => self.filter.on_deleted,
                Status::Unchanged => false,
            }
    }

    fn entry_ok(&self, e: &Entry, now: i64) -> bool {
        let f = &self.filter;
        let mtime = e.mtime.div_euclid(1_000_000_000);
        ATTRIBUTES.iter().all(|(want, mask, _)| match want(&f.attributes) {
            Tri::Any => true,
            Tri::Set => e.attrs & mask != 0,
            Tri::Unset => e.attrs & mask == 0,
        }) && f.modified_within_min.is_none_or(|m| mtime >= now - m as i64 * 60)
            && f.modified_after.is_none_or(|t| mtime >= t)
            && f.modified_before.is_none_or(|t| mtime <= t)
            // Sizes say nothing about folders, so size limits never match them.
            && f.min_size.is_none_or(|s| e.kind == Kind::File && e.size >= s)
            && f.max_size.is_none_or(|s| e.kind == Kind::File && e.size <= s)
    }

    fn matches(&self, path: &[Vec<char>], kind: Kind, facts: Facts, now: i64) -> Hit {
        if !self.applies_to(kind) || !self.pattern.matches(path) {
            return Hit::No;
        }
        match facts {
            _ if self.unconditional => Hit::Yes,
            None => Hit::Maybe,
            Some((entries, status)) if self.status_ok(status) && entries.iter().any(|e| self.entry_ok(e, now)) => {
                Hit::Yes
            }
            Some(_) => Hit::No,
        }
    }
}

type Attribute = (fn(&AttributeFilter) -> Tri, u32, &'static str);
const ATTRIBUTES: [Attribute; 6] = [
    (|a| a.read_only, attr::READ_ONLY, "filter.attribute.read_only"),
    (|a| a.archive, attr::ARCHIVE, "filter.attribute.archive"),
    (|a| a.hidden, attr::HIDDEN, "filter.attribute.hidden"),
    (|a| a.system, attr::SYSTEM, "filter.attribute.system"),
    (|a| a.compressed, attr::COMPRESSED, "filter.attribute.compressed"),
    (|a| a.encrypted, attr::ENCRYPTED, "filter.attribute.encrypted"),
];

#[derive(Debug, Clone, PartialEq)]
pub enum FolderScan {
    /// Neither the folder nor its contents take part, for this reason.
    Skip(Text),
    /// The folder is synchronized.
    Include,
    /// Only look inside; the folder itself matches no inclusion filter.
    Traverse,
}

enum Decision {
    In,
    /// Only for folders: something inside may take part.
    Through,
    Out(Text),
    /// Not certain without knowing more about the item.
    Depends(Text),
}

/// Answer to the question what the filters do with a path.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Trial {
    pub verdict: Verdict,
    pub why: Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    In,
    Out,
    Depends,
}

/// A job's filters, prepared for matching.
#[derive(Debug, Clone, Default)]
pub struct FilterSet {
    include: Vec<Compiled>,
    exclude: Vec<Compiled>,
    now: i64,
}

impl FilterSet {
    pub fn new(include: &[Filter], exclude: &[Filter]) -> Self {
        let compile = |list: &[Filter]| {
            list.iter()
                .filter(|f| !f.pattern.trim().is_empty())
                .map(Compiled::new)
                .collect()
        };
        Self { include: compile(include), exclude: compile(exclude), now: chrono::Utc::now().timestamp() }
    }

    fn split(rel: &str) -> Vec<Vec<char>> {
        rel.to_lowercase().split('/').map(|c| c.chars().collect()).collect()
    }

    /// The one place where filters are evaluated. `scanning` asks whether to enter a folder:
    /// filters that depend on the change status cannot be evaluated yet and keep it open.
    fn decide(&self, path: &[Vec<char>], kind: Kind, facts: Facts, scanning: bool) -> Decision {
        // The pattern of the first filter with this result.
        let find = |list: &[Compiled], hit: Hit| -> Option<String> {
            list.iter()
                .find(|c| (!scanning || c.any_status) && c.matches(path, kind, facts, self.now) == hit)
                .map(|c| c.filter.pattern.trim().to_string())
        };
        if let Some(rule) = find(&self.exclude, Hit::Yes) {
            return Decision::Out(text!("filter.why.excluded", rule = rule));
        }
        let included = if self.include.is_empty() {
            Decision::In
        } else if find(&self.include, Hit::Yes).is_some()
            || (scanning && self.include.iter().any(|c| !c.any_status))
            || self.include.iter().any(|c| c.names_a_parent(path))
        {
            Decision::In
        } else if scanning && self.include.iter().any(|c| {
            c.filter.apply_to == ApplyTo::FilesInSubfolders
                || c.pattern.leads_through(path)
                || (c.names_a_folder() && !c.pattern.anchored)
        }) {
            Decision::Through
        } else if let Some(rule) = find(&self.include, Hit::Maybe) {
            Decision::Depends(text!("filter.why.depends", rule = rule))
        } else {
            Decision::Out(text!("filter.why.not_included"))
        };
        match (included, find(&self.exclude, Hit::Maybe)) {
            (Decision::Out(why), _) => Decision::Out(why),
            (_, Some(rule)) => Decision::Depends(text!("filter.why.depends", rule = rule)),
            (d, None) => d,
        }
    }

    /// Decide during scanning whether to enter a folder.
    pub fn folder(&self, rel: &str, entry: &Entry) -> FolderScan {
        match self.decide(&Self::split(rel), Kind::Folder, Some((&[entry], Status::Unchanged)), true) {
            Decision::Out(why) => FolderScan::Skip(why),
            Decision::Through => FolderScan::Traverse,
            Decision::In | Decision::Depends(_) => FolderScan::Include,
        }
    }

    /// Final decision for one item: why it is left out, or `None` when it takes part.
    /// `entries` are its present versions, or the last known version when it no longer
    /// exists anywhere.
    pub fn excludes(&self, rel: &str, kind: Kind, entries: &[&Entry], status: Status) -> Option<Text> {
        if self.include.is_empty() && self.exclude.is_empty() {
            return None;
        }
        match self.decide(&Self::split(rel), kind, Some((entries, status)), false) {
            Decision::Out(why) => Some(why),
            _ => None,
        }
    }

    /// Whether any inclusion pattern matches the name alone, for searching.
    pub fn matches_name(&self, rel: &str) -> bool {
        let path = Self::split(rel);
        self.include.iter().any(|c| c.pattern.matches(&path))
    }

    /// What happens to a path, going down from the root exactly as a synchronization does.
    pub fn explain(&self, rel: &str, kind: Kind) -> Trial {
        let names: Vec<&str> = rel.split('/').collect();
        let path = Self::split(rel);
        let shown = |n: usize| names[..n].join("\\");
        let mut open: Option<Text> = None;
        for n in 1..=names.len() {
            if is_reserved(&names[..n - 1].iter().fold(String::new(), |d, c| join(&d, c)), names[n - 1]) {
                return Trial { verdict: Verdict::Out, why: text!("filter.why.reserved", name = names[n - 1]) };
            }
            let last = n == names.len();
            if last && kind == Kind::File {
                break;
            }
            match self.decide(&path[..n], Kind::Folder, None, true) {
                Decision::Out(why) if last => return Trial { verdict: Verdict::Out, why },
                Decision::Out(why) => {
                    let why = text!("filter.why.folder", folder = shown(n), why = why);
                    return Trial { verdict: Verdict::Out, why };
                }
                Decision::Depends(why) => open = open.or(Some(why)),
                Decision::Through if last => {
                    return Trial { verdict: Verdict::Out, why: text!("filter.why.through") };
                }
                Decision::In | Decision::Through => {}
            }
        }
        let (verdict, why) = match self.decide(&path, kind, None, false) {
            Decision::Out(why) => (Verdict::Out, why),
            Decision::Depends(why) => (Verdict::Depends, why),
            Decision::In | Decision::Through => match open {
                Some(why) => (Verdict::Depends, why),
                None => {
                    let rule = self.include.iter().find(|c| {
                        c.matches(&path, kind, None, self.now) == Hit::Yes || c.names_a_parent(&path)
                    });
                    let why = match rule {
                        Some(c) => text!("filter.why.included", rule = c.filter.pattern.trim()),
                        None => text!("filter.why.no_match"),
                    };
                    (Verdict::In, why)
                }
            },
        };
        Trial { verdict, why }
    }
}

// ---------------------------------------------------------------- help for the user

/// [`FilterSet::explain`] for a path as somebody would type or paste it: relative, or a full
/// path inside one of the synchronized `folders`.
pub fn try_path(include: &[Filter], exclude: &[Filter], folders: &[String], path: &str, kind: Kind) -> Result<Trial> {
    let plain = |s: &str| s.trim().trim_matches('"').replace('\\', "/");
    let mut rel = plain(path);
    if rel.starts_with("//") || rel.get(1..2) == Some(":") {
        let inside = folders.iter().filter(|f| !f.trim().is_empty()).find_map(|f| {
            let folder = format!("{}/", plain(f).trim_end_matches('/'));
            let start = rel.get(..folder.len())?;
            (start.to_lowercase() == folder.to_lowercase()).then(|| rel[folder.len()..].to_string())
        });
        rel = inside.ok_or_else(|| Error::other(text!("filter.try.outside")))?;
    }
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return Err(Error::other(text!("filter.try.empty")));
    }
    check_rel(rel)?;
    Ok(FilterSet::new(include, exclude).explain(rel, kind))
}

/// What is wrong with a filter, or `None` when it can be used.
pub fn problem(f: &Filter) -> Option<Text> {
    let text = f.pattern.trim();
    let slashes = text.replace('/', "\\");
    if slashes.trim_matches('\\').is_empty() {
        return Some(text!("filter.problem.empty"));
    }
    let drive = slashes.trim_start_matches('\\').get(1..2) == Some(":");
    if cfg!(windows) && (slashes.starts_with(r"\\") || drive) {
        return Some(text!("filter.problem.absolute"));
    }
    if let Some(c) = text.chars().find(|c| c.is_control() || (cfg!(windows) && r#":<>|""#.contains(*c))) {
        return Some(text!("filter.problem.character", character = c.to_string()));
    }
    for part in slashes.split('\\').filter(|p| !p.is_empty()) {
        if part == "." || part == ".." {
            return Some(text!("filter.problem.dots"));
        }
        if part.contains("**") {
            return Some(text!("filter.problem.double_star"));
        }
        if cfg!(windows) && part.ends_with(['.', ' ']) {
            return Some(text!("filter.problem.ending", part = part));
        }
    }
    if !(f.on_new || f.on_changed || f.on_deleted) {
        return Some(text!("filter.problem.no_status"));
    }
    let sizes = f.min_size.is_some() || f.max_size.is_some();
    if sizes && f.apply_to == ApplyTo::Folders {
        return Some(text!("filter.problem.folder_size"));
    }
    if f.min_size.zip(f.max_size).is_some_and(|(min, max)| min > max) {
        return Some(text!("filter.problem.sizes"));
    }
    if f.modified_after.zip(f.modified_before).is_some_and(|(after, before)| after > before) {
        return Some(text!("filter.problem.dates"));
    }
    None
}

/// The effect of a filter in one sentence.
pub fn describe(f: &Filter, including: bool) -> Text {
    let c = Compiled::new(f);
    let pattern = || f.pattern.trim().to_string();
    let everything = c.pattern.parts == [['*']] && !c.pattern.anchored;
    let folders = matches!(f.apply_to, ApplyTo::Folders | ApplyTo::FilesAndFolders);
    let what = match (f.apply_to, everything) {
        (ApplyTo::Files | ApplyTo::FilesInSubfolders, false) => text!("filter.what.files", pattern = pattern()),
        (ApplyTo::Files | ApplyTo::FilesInSubfolders, true) => text!("filter.what.all_files"),
        (ApplyTo::Folders, false) => text!("filter.what.folders", pattern = pattern()),
        (ApplyTo::Folders, true) => text!("filter.what.all_folders"),
        (ApplyTo::FilesAndFolders, false) => text!("filter.what.both", pattern = pattern()),
        (ApplyTo::FilesAndFolders, true) => text!("filter.what.everything"),
    };
    let place = if c.pattern.anchored {
        text!("filter.where.here")
    } else if including && !c.names_a_folder() && f.apply_to != ApplyTo::FilesInSubfolders {
        text!("filter.where.included_folders")
    } else {
        text!("filter.where.anywhere")
    };
    let mut parts = vec![what, place];
    if folders && (!including || c.names_a_folder()) {
        parts.push(text!("filter.where.with_content"));
    }
    parts.extend(conditions(f));
    parts.into_iter().reduce(|a, b| text!("filter.and", a = a, b = b)).unwrap_or_default()
}

/// The restrictions of a filter besides its pattern.
fn conditions(f: &Filter) -> Vec<Text> {
    let mut out = Vec::new();
    if !(f.on_new && f.on_changed && f.on_deleted) {
        let states = [
            (f.on_new, "filter.status.new"),
            (f.on_changed, "filter.status.changed"),
            (f.on_deleted, "filter.status.deleted"),
        ];
        out.extend(states.into_iter().filter(|(on, _)| *on).map(|(_, key)| Text::key(key)));
    }
    for (want, _, key) in ATTRIBUTES {
        match want(&f.attributes) {
            Tri::Any => {}
            Tri::Set => out.push(text!("filter.attribute.with", attribute = Text::key(key))),
            Tri::Unset => out.push(text!("filter.attribute.without", attribute = Text::key(key))),
        }
    }
    let date = |t: i64| {
        let t = chrono::DateTime::from_timestamp(t, 0).unwrap_or_default();
        t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()
    };
    let size = |bytes: u64| {
        let units = [(1u64 << 30, "GB"), (1 << 20, "MB"), (1 << 10, "KB")];
        match units.into_iter().find(|(unit, _)| bytes >= *unit && bytes % unit == 0) {
            Some((unit, name)) => format!("{} {name}", bytes / unit),
            None => format!("{bytes} B"),
        }
    };
    out.extend(f.modified_within_min.map(|m| text!("filter.time.within", n = m)));
    out.extend(f.modified_after.map(|t| text!("filter.time.after", time = date(t))));
    out.extend(f.modified_before.map(|t| text!("filter.time.before", time = date(t))));
    out.extend(f.min_size.map(|s| text!("filter.size.min", size = size(s))));
    out.extend(f.max_size.map(|s| text!("filter.size.max", size = size(s))));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: Kind) -> Entry {
        Entry { name: String::new(), kind, size: 100, mtime: 0, attrs: 0, tag: None }
    }

    fn m(pattern: &str, path: &str) -> bool {
        Pattern::parse(pattern).matches(&FilterSet::split(path))
    }

    fn accepts(f: &FilterSet, rel: &str, e: &Entry, status: Status) -> bool {
        f.excludes(rel, e.kind, &[e], status).is_none()
    }

    fn skips(f: &FilterSet, rel: &str) -> bool {
        matches!(f.folder(rel, &entry(Kind::Folder)), FolderScan::Skip(_))
    }

    /// The example table from the Allway Sync manual, "How to filter files and folders".
    #[test]
    fn manual_examples() {
        let path = "New/book1.txt";
        for p in [r"\New\*.txt", "book1.txt", "*.txt", r"\*\*.txt", r"New\book1.txt"] {
            assert!(m(p, path), "{p} should match");
        }
        for p in [
            r"\book1.txt",
            r"\*.txt",
            r"\*\*\book1.txt",
            r"\Books\New\book1.txt",
            r"c:\My Documents\Books\New\book1.txt",
        ] {
            assert!(!m(p, path), "{p} should not match");
        }
    }

    #[test]
    fn wildcards() {
        assert!(m("*.*", "Makefile"));
        assert!(m("a*b*c", "aXXbYYbZc"));
        assert!(!m("a*b*c", "aXXbYY"));
        assert!(m("file?.txt", "file1.txt"));
        assert!(!m("file?.txt", "file10.txt"));
        assert!(m("*.TXT", "readme.txt"));
        assert!(m("ünï*", "ÜNÏcode"));
        assert!(!m("", "anything"));
    }

    #[test]
    fn exclusion_wins_over_inclusion() {
        let f = FilterSet::new(
            &[Filter::new("*", ApplyTo::FilesAndFolders)],
            &[Filter::new("*.tmp", ApplyTo::Files)],
        );
        let e = entry(Kind::File);
        assert!(accepts(&f, "a.txt", &e, Status::New));
        assert_eq!(
            f.excludes("a.tmp", Kind::File, &[&e], Status::New),
            Some(text!("filter.why.excluded", rule = "*.tmp"))
        );
        // Even a file that is named explicitly.
        let f = FilterSet::new(&[Filter::new(r"\a.tmp", ApplyTo::Files)], &[Filter::new("*.tmp", ApplyTo::Files)]);
        assert!(!accepts(&f, "a.tmp", &e, Status::New));
    }

    #[test]
    fn files_only_inclusion_does_not_enter_folders() {
        let only_files = FilterSet::new(&[Filter::new("*.txt", ApplyTo::Files)], &[]);
        assert!(skips(&only_files, "sub"));
        let deep = FilterSet::new(&[Filter::new("*.txt", ApplyTo::FilesInSubfolders)], &[]);
        assert_eq!(deep.folder("sub", &entry(Kind::Folder)), FolderScan::Traverse);
        assert!(accepts(&deep, "sub/x/a.txt", &entry(Kind::File), Status::New));
        assert!(!accepts(&deep, "sub/x", &entry(Kind::Folder), Status::New));
        // The way of Allway Sync to include some files in all folders.
        let both = FilterSet::new(&[Filter::new("*", ApplyTo::Folders), Filter::new("*.txt", ApplyTo::Files)], &[]);
        assert_eq!(both.folder("sub", &entry(Kind::Folder)), FolderScan::Include);
        assert!(accepts(&both, "sub/a.txt", &entry(Kind::File), Status::New));
        assert!(!accepts(&both, "sub/a.doc", &entry(Kind::File), Status::New));
    }

    #[test]
    fn literal_folder_inclusion_brings_its_content() {
        let d = entry(Kind::Folder);
        let e = entry(Kind::File);
        let f = FilterSet::new(&[Filter::new(r"\Pics\Summer", ApplyTo::FilesAndFolders)], &[]);
        assert_eq!(f.folder("Pics", &d), FolderScan::Traverse);
        assert_eq!(f.folder("Pics/Summer", &d), FolderScan::Include);
        assert!(skips(&f, "Pics/Winter") && skips(&f, "Other"));
        assert!(accepts(&f, "Pics/Summer/a/b.jpg", &e, Status::New));
        assert!(!accepts(&f, "Pics/b.jpg", &e, Status::New));
        // Without the leading separator, wherever the folder is.
        let f = FilterSet::new(&[Filter::new("Summer", ApplyTo::Folders)], &[Filter::new("*.tmp", ApplyTo::Files)]);
        assert_eq!(f.folder("Pics", &d), FolderScan::Traverse);
        assert_eq!(f.folder("Pics/Summer", &d), FolderScan::Include);
        assert_eq!(f.folder("Pics/Summer/a", &d), FolderScan::Include);
        assert!(accepts(&f, "Pics/Summer/a/b.jpg", &e, Status::New));
        assert!(!accepts(&f, "Pics/Summer/a/b.tmp", &e, Status::New));
        assert!(!accepts(&f, "Pics/b.jpg", &e, Status::New));
    }

    #[test]
    fn a_path_with_wildcards_is_found_without_including_its_folders() {
        let f = FilterSet::new(&[Filter::new(r"\Docs\20*\*.txt", ApplyTo::Files)], &[]);
        assert_eq!(f.folder("Docs", &entry(Kind::Folder)), FolderScan::Traverse);
        assert_eq!(f.folder("Docs/2026", &entry(Kind::Folder)), FolderScan::Traverse);
        assert!(skips(&f, "Docs/old") && skips(&f, "Docs/2026/more"));
        assert!(accepts(&f, "Docs/2026/a.txt", &entry(Kind::File), Status::New));
    }

    #[test]
    fn advanced_criteria() {
        let mut big = Filter::new("*", ApplyTo::Files);
        big.min_size = Some(1000);
        let f = FilterSet::new(&[], &[big]);
        let small = entry(Kind::File);
        let large = Entry { size: 5000, ..small.clone() };
        assert!(accepts(&f, "a", &small, Status::New));
        assert!(!accepts(&f, "a", &large, Status::New));

        let mut hidden = Filter::new("*", ApplyTo::FilesAndFolders);
        hidden.attributes.hidden = Tri::Set;
        let f = FilterSet::new(&[], &[hidden]);
        let h = Entry { attrs: attr::HIDDEN, ..small.clone() };
        assert!(!accepts(&f, "a", &h, Status::New));
        assert!(accepts(&f, "a", &small, Status::New));

        let mut deleted = Filter::new("*", ApplyTo::FilesAndFolders);
        deleted.on_new = false;
        deleted.on_changed = false;
        let f = FilterSet::new(&[], &[deleted]);
        assert!(!accepts(&f, "a", &small, Status::Deleted));
        assert!(accepts(&f, "a", &small, Status::New));
        // A status filter must not hide the folder during scanning.
        assert_eq!(f.folder("d", &entry(Kind::Folder)), FolderScan::Include);
    }

    #[test]
    fn mistakes_are_explained() {
        let key = |f: &Filter| match problem(f) {
            Some(Text::Entry { key, .. }) => key.strip_prefix("filter.problem.").unwrap().to_string(),
            _ => "fine".into(),
        };
        let plain = |p: &str| key(&Filter::new(p, ApplyTo::FilesAndFolders));
        for (pattern, want) in [
            ("*.tmp", "fine"),
            (r"\Pictures\Summer 2005\", "fine"),
            ("New/*.txt", "fine"),
            (".git", "fine"),
            ("ছবি?.jpg", "fine"),
            ("  ", "empty"),
            (r"\", "empty"),
            (r"C:\Users\x", "absolute"),
            (r"\\server\share\x", "absolute"),
            ("a|b", "character"),
            (r"..\x", "dots"),
            (r"\**\x", "double_star"),
            ("*.", "ending"),
        ] {
            assert_eq!(plain(pattern), want, "{pattern}");
        }
        let with = |change: fn(&mut Filter)| {
            let mut f = Filter::new("*", ApplyTo::Files);
            change(&mut f);
            key(&f)
        };
        assert_eq!(with(|f| (f.min_size, f.max_size) = (Some(2), Some(1))), "sizes");
        assert_eq!(with(|f| (f.min_size, f.max_size) = (Some(1), Some(1))), "fine");
        assert_eq!(with(|f| (f.modified_after, f.modified_before) = (Some(2), Some(1))), "dates");
        assert_eq!(with(|f| (f.on_new, f.on_changed, f.on_deleted) = (false, false, false)), "no_status");
        assert_eq!(with(|f| (f.apply_to, f.min_size) = (ApplyTo::Folders, Some(1))), "folder_size");
    }

    /// The check offered to the user must never disagree with what a synchronization does.
    /// Goes through many combinations of filters and paths, down from the root as `scan` does.
    #[test]
    fn the_explanation_is_what_happens() {
        let patterns = ["*", "a", "b", "*.t", r"\a", r"\a\b", r"\a\*.t", r"\*\b", r"a\b", r"\a\b\c.t", "c.t", "?"];
        let kinds = [ApplyTo::FilesAndFolders, ApplyTo::Files, ApplyTo::Folders, ApplyTo::FilesInSubfolders];
        let mut filters = vec![];
        for p in patterns {
            for k in kinds {
                filters.push(Filter::new(p, k));
            }
        }
        let paths = ["a", "b", "c.t", "a/b", "a/c.t", "b/a", "b/c.t", "a/b/c.t", "b/a/b", "b/a/b/c.t", "a/b/x"];
        let actual = |f: &FilterSet, rel: &str, kind: Kind| {
            let names: Vec<&str> = rel.split('/').collect();
            for n in 1..=names.len() {
                let last = n == names.len();
                if last && kind == Kind::File {
                    break;
                }
                match f.folder(&names[..n].join("/"), &entry(Kind::Folder)) {
                    FolderScan::Skip(_) => return Verdict::Out,
                    FolderScan::Traverse if last => return Verdict::Out,
                    _ => {}
                }
            }
            if accepts(f, rel, &entry(kind), Status::New) { Verdict::In } else { Verdict::Out }
        };
        let none: Vec<Filter> = vec![];
        let mut checked = 0;
        for (i, a) in filters.iter().enumerate() {
            for b in filters.iter().skip(i % 3).step_by(3) {
                let one = std::slice::from_ref(a);
                let other = std::slice::from_ref(b);
                let both = [a.clone(), b.clone()];
                for (inc, exc) in [(one, other), (&both[..], &none[..]), (&none[..], &both[..])] {
                    let f = FilterSet::new(inc, exc);
                    for p in paths {
                        for kind in [Kind::File, Kind::Folder] {
                            assert_eq!(f.explain(p, kind).verdict, actual(&f, p, kind), "{inc:?} {exc:?} {p} {kind:?}");
                            checked += 1;
                        }
                    }
                }
            }
        }
        assert!(checked > 20_000, "{checked}");
    }

    #[test]
    fn paths_can_be_tried_as_they_are_typed() {
        let folders = [String::new(), r"D:\Work\".to_string(), r"\\nas\work".to_string()];
        let rules = [Filter::new(r"\cache", ApplyTo::Folders)];
        let verdict = |p: &str| try_path(&[], &rules, &folders, p, Kind::File).map(|t| t.verdict).ok();
        for out in [r"cache\x", r"\cache\x", "cache/x", r"d:\work\Cache\x", r"\\NAS\work\cache\x", "\"D:\\Work\\cache\\x\""] {
            assert_eq!(verdict(out), Some(Verdict::Out), "{out}");
        }
        assert_eq!(verdict(r"D:\Work\a\cache\x"), Some(Verdict::In));
        for bad in ["", r"\", r"C:\x", r"D:\Workshop\x", r"..\x", r"\\other\share\x"] {
            assert_eq!(verdict(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_explanation_admits_what_it_cannot_know() {
        let mut big = Filter::new("*.iso", ApplyTo::Files);
        big.min_size = Some(1000);
        let f = FilterSet::new(&[], &[big.clone(), Filter::new(r"\cache", ApplyTo::Folders)]);
        assert_eq!(f.explain("a/x.iso", Kind::File).verdict, Verdict::Depends);
        assert_eq!(f.explain("a/x.txt", Kind::File).verdict, Verdict::In);
        assert_eq!(f.explain("Cache/x.iso", Kind::File).verdict, Verdict::Out);
        let f = FilterSet::new(&[big], &[]);
        assert_eq!(f.explain("x.iso", Kind::File).verdict, Verdict::Depends);
        assert_eq!(f.explain("x.txt", Kind::File).verdict, Verdict::Out);
        assert_eq!(FilterSet::default().explain("_ONESYNC/x", Kind::File).verdict, Verdict::Out);
    }

    #[test]
    fn the_explanation_names_the_rule() {
        let f = FilterSet::new(
            &[Filter::new("*.jpg", ApplyTo::FilesInSubfolders), Filter::new(r"\Docs", ApplyTo::FilesAndFolders)],
            &[Filter::new("cache", ApplyTo::Folders)],
        );
        let why = |rel: &str| f.explain(rel, Kind::File).why;
        assert_eq!(why("Pics/a.jpg"), text!("filter.why.included", rule = "*.jpg"));
        assert_eq!(why("Docs/new/a.txt"), text!("filter.why.included", rule = r"\Docs"));
        let inside = text!("filter.why.excluded", rule = "cache");
        assert_eq!(why("Docs/cache/a.jpg"), text!("filter.why.folder", folder = r"Docs\cache", why = inside));
        assert_eq!(FilterSet::default().explain("a", Kind::File).why, text!("filter.why.no_match"));
    }
}
