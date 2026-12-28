//! The two places of a measurement: a folder, or a server that OneSync can use.

use crate::{data, Result};
use onesync_core::model::Location;
use onesync_core::storage::{self, join, Control, Kind, SharedStorage};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone)]
pub struct Site {
    pub location: Location,
    /// If programs can open it like a folder.
    pub path: Option<PathBuf>,
}

impl Site {
    /// A folder, or a file with a location as it stands in an exported job.
    pub fn parse(text: &str) -> Result<Self> {
        if text.ends_with(".json") {
            let mut location: Location = serde_json::from_str(&std::fs::read_to_string(text)?)?;
            if let Location::Sftp { host, port, host_key, .. } = &mut location {
                if host_key == "ask" {
                    *host_key = storage::sftp::host_key(host, *port)?;
                }
            }
            return Ok(Self { location, path: None });
        }
        Ok(Self::folder(&std::path::absolute(text)?))
    }

    pub fn folder(path: &Path) -> Self {
        let location = Location::Folder { path: path.to_string_lossy().into(), login: String::new(), password: String::new() };
        Self { location, path: Some(path.into()) }
    }

    pub fn inside(&self, name: &str) -> Self {
        if let Some(p) = &self.path {
            return Self::folder(&p.join(name));
        }
        let mut location = self.location.clone();
        match &mut location {
            Location::Sftp { path, .. } | Location::Webdav { url: path, .. } => *path = format!("{}/{name}", path.trim_end_matches('/')),
            Location::S3 { prefix: path, .. } | Location::Onesync { folder: path, .. } => *path = join(path.trim_matches('/'), name),
            _ => {}
        }
        Self { location, path: None }
    }

    pub fn open(&self) -> Result<SharedStorage> {
        Ok(storage::open(&self.location, chrono::Local::now())?.0)
    }

    pub fn create(&self) -> Result<()> {
        Ok(self.open()?.create_root()?)
    }

    /// All files and folders in it.
    fn items(&self) -> Result<(Vec<String>, Vec<String>)> {
        let st = self.open()?;
        let (mut files, mut dirs, mut todo) = (vec![], vec![], vec![]);
        if st.root_exists()? {
            todo.push(String::new());
        }
        let mut tree = st.tree(&Control::default(), &|_| {})?;
        while let Some(dir) = todo.pop() {
            let list = match tree.as_mut().and_then(|t| t.remove(&dir)) {
                Some(l) => l,
                None => st.list(&dir)?,
            };
            for e in list {
                let rel = join(&dir, &e.name);
                if e.kind == Kind::Folder {
                    dirs.push(rel.clone());
                    todo.push(rel);
                } else {
                    files.push(rel);
                }
            }
        }
        Ok((files, dirs))
    }

    pub fn count(&self) -> Result<usize> {
        match &self.path {
            Some(p) => Ok(data::files(p)?.len()),
            None => Ok(self.items()?.0.len()),
        }
    }

    pub fn has(&self, name: &str) -> Result<bool> {
        let st = self.open()?;
        Ok(st.root_exists()? && st.stat(name)?.is_some())
    }

    pub fn hash(&self, name: &str) -> Result<blake3::Hash> {
        Ok(storage::checksum(&*self.open()?, name, &Control::default())?)
    }

    /// Delete it with everything in it.
    pub fn remove(&self) -> Result<()> {
        if let Some(p) = &self.path {
            return Ok(data::remove(p)?);
        }
        let (files, mut dirs) = self.items()?;
        let st = self.open()?;
        let left = Mutex::new(files);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| loop {
                    let Some(f) = left.lock().unwrap().pop() else { return };
                    let _ = st.delete_file(&f);
                });
            }
        });
        dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
        dirs.iter().for_each(|d| drop(st.delete_dir(d)));
        Ok(())
    }
}

/// A place of our own inside one that somebody else has chosen. Disappears with everything in it.
pub struct Area(pub Site);

impl Area {
    pub fn new(inside: &Site, name: &str) -> Result<Self> {
        let own = inside.inside(&format!("onesync-bench-{}-{name}", std::process::id()));
        own.create()?;
        Ok(Self(own))
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        if let Err(e) = self.0.remove() {
            eprintln!("Please delete {} yourself: {e}", self.0.location.display());
        }
    }
}
