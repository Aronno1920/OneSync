//! Copies that are made once, on the command line. Each is a one-way job that exists only in
//! memory: nothing is added to the settings, and nothing is ever deleted at the destination.

use crate::error::{Error, Result};
use crate::model::{ApplyTo, Filter, Job, Location, Root};
use crate::text;
use std::path::{Path, PathBuf};

/// Seconds before another attempt, growing with their number. Somebody is waiting for the result.
const RETRY: u64 = 5;

/// Copies everything in the folder `from`, or the file `from`, into the folder `to`. The same
/// paths always make a job with the same ID, so that an interrupted copy can be continued.
pub fn copy(from: &str, to: &str) -> Result<Job> {
    let (a, b) = (absolute(from)?, absolute(to)?);
    let about = std::fs::metadata(&a).map_err(|e| Error::io(e, a.display()))?;
    if std::fs::metadata(&b).is_ok_and(|m| !m.is_dir()) {
        return Err(Error::other(text!("error.no_folder", path = b.display().to_string())));
    }
    let id = identity(&a, &b);
    let mut include = Vec::new();
    let folder = match (about.is_dir(), a.parent(), a.file_name()) {
        (false, Some(folder), Some(name)) => {
            include.push(Filter::new(&format!("\\{}", name.to_string_lossy()), ApplyTo::Files));
            folder
        }
        _ => &a,
    };
    let root = |side: &str, path: &Path| Root {
        id: format!("{id}-{side}"),
        location: Location::Folder { path: path.display().to_string(), login: String::new(), password: String::new() },
    };
    let mut job = Job {
        name: format!("{} \u{2192} {}", a.display(), b.display()),
        roots: vec![root("from", folder), root("to", &b)],
        source: Some(0),
        propagate_deletions: false,
        include,
        ..Default::default()
    };
    job.id = id;
    job.handling.retry_delay_sec = RETRY;
    Ok(job)
}

/// Only one file at the top of the source takes part, and nothing is deleted. Then it does not
/// matter if one of the folders is inside the other.
pub fn is_single_file(job: &Job) -> bool {
    let at_the_top = |f: &Filter| {
        let name = f.pattern.strip_prefix('\\').unwrap_or_default();
        f.apply_to == ApplyTo::Files && !name.is_empty() && !name.contains(['\\', '/', '*', '?'])
    };
    job.source.is_some() && !job.propagate_deletions && matches!(&job.include[..], [f] if at_the_top(f))
}

fn absolute(path: &str) -> Result<PathBuf> {
    let path = std::path::absolute(path).map_err(|e| Error::io(e, path))?;
    // Without a separator at the end, except for the top of a drive.
    Ok(path.components().collect())
}

fn identity(a: &Path, b: &Path) -> String {
    let name = |p: &Path| match cfg!(windows) {
        true => p.to_string_lossy().to_lowercase(),
        false => p.to_string_lossy().into_owned(),
    };
    blake3::hash(format!("copy\0{}\0{}", name(a), name(b)).as_bytes()).to_hex()[..32].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_paths_are_the_same_job() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        std::fs::create_dir(path("a")).unwrap();
        std::fs::write(path("a/f.txt"), "x").unwrap();
        let first = copy(&path("a"), &path("b")).unwrap();
        let end = std::path::MAIN_SEPARATOR;
        let again = copy(&format!("{}{end}", path("a")), &format!("{}{end}", path("b"))).unwrap();
        assert_eq!((&first.id, &first.roots), (&again.id, &again.roots));
        assert_ne!(first.id, copy(&path("a"), &path("c")).unwrap().id);
        assert_eq!((first.source, first.propagate_deletions, first.include.len()), (Some(0), false, 0));
        assert!(!is_single_file(&first));

        let file = copy(&path("a/f.txt"), &path("b")).unwrap();
        assert_eq!((&file.roots[0].location, file.include[0].pattern.as_str()), (&first.roots[0].location, "\\f.txt"));
        assert!(file.id != first.id && is_single_file(&file));

        assert!(matches!(copy(&path("missing"), &path("b")), Err(Error::NotFound(_))));
        assert!(copy(&path("a"), &path("a/f.txt")).is_err(), "the destination is a file");
    }

    #[test]
    fn only_a_single_name_is_a_single_file() {
        let with = |pattern: &str, change: fn(&mut Job)| {
            let mut job = Job { source: Some(0), propagate_deletions: false, ..Default::default() };
            job.include = vec![Filter::new(pattern, ApplyTo::Files)];
            change(&mut job);
            is_single_file(&job)
        };
        assert!(with("\\f.txt", |_| {}));
        for pattern in ["f.txt", "\\*.txt", "\\a\\f.txt", "\\f?", "\\"] {
            assert!(!with(pattern, |_| {}), "{pattern}");
        }
        assert!(!with("\\f.txt", |j| j.source = None));
        assert!(!with("\\f.txt", |j| j.propagate_deletions = true));
        assert!(!with("\\f.txt", |j| j.include.push(Filter::default())));
        assert!(!with("\\f.txt", |j| j.include[0].apply_to = ApplyTo::FilesAndFolders));
    }
}
