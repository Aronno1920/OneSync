//! Loading, saving, exporting and importing settings.

use crate::error::{Error, Result};
use crate::i18n::{self, Text};
use crate::model::{new_id, AppSettings, Job, Profile};
use crate::secret;
use crate::text;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Where settings, sync state and logs live.
#[derive(Debug, Clone)]
pub struct DataDir(pub PathBuf);

impl DataDir {
    /// `--data-dir`, then a `OneSyncData` folder next to the program (portable use), then
    /// the user's application data.
    pub fn locate(explicit: Option<PathBuf>) -> Result<Self> {
        let dir = Self::find(explicit).ok_or_else(|| Error::other(text!("error.no_data_folder")))?;
        fs::create_dir_all(&dir.0).map_err(|e| Error::io(e, dir.0.display()))?;
        Ok(dir)
    }

    /// The same place, which may not exist yet.
    fn find(explicit: Option<PathBuf>) -> Option<Self> {
        let portable = std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.parent()?.join("OneSyncData")))
            .filter(|p| p.is_dir());
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))
        };
        explicit.or(portable).or_else(|| base.map(|b| b.join("OneSync"))).map(Self)
    }

    /// The language that is set there, for messages before or without opening the settings.
    /// Creates nothing.
    pub fn language(explicit: Option<PathBuf>) -> String {
        let text = Self::find(explicit).and_then(|d| fs::read_to_string(d.settings()).ok());
        let settings = text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        settings.and_then(|s| Some(s["settings"]["language"].as_str()?.into())).unwrap_or_else(|| i18n::SYSTEM.into())
    }
    pub fn settings(&self) -> PathBuf {
        self.0.join("settings.json")
    }
    pub fn database(&self) -> PathBuf {
        self.0.join("state.db")
    }
    pub fn log(&self) -> PathBuf {
        self.0.join("onesync.log")
    }
    pub fn locks(&self) -> PathBuf {
        self.0.join("locks")
    }
}

/// Returns the profile and notes for the user about anything that needs attention.
pub fn load(path: &Path) -> Result<(Profile, Vec<Text>)> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Profile::default(), vec![])),
        Err(e) => return Err(Error::io(e, path.display())),
    };
    // Never continue with empty settings after a parse error: saving would lose all jobs.
    let mut profile: Profile = serde_json::from_str(&text)
        .map_err(|e| {
            Error::other(text!("error.settings_damaged", path = path.display().to_string(), error = e.to_string()))
        })?;
    let mut notes = Vec::new();
    for job in &mut profile.jobs {
        for root in &mut job.roots {
            for s in root.location.secrets_mut() {
                match secret::unprotect(s) {
                    Ok(v) => *s = v,
                    Err(e) => {
                        notes.push(text!("log.job", job = job.name.as_str(), text = e));
                        s.clear();
                    }
                }
            }
        }
    }
    Ok((profile, notes))
}

pub fn save(path: &Path, profile: &Profile) -> Result<()> {
    let mut copy = profile.clone();
    for s in copy.jobs.iter_mut().flat_map(|j| &mut j.roots).flat_map(|r| r.location.secrets_mut()) {
        *s = secret::protect(s)?;
    }
    write_atomic(path, &to_json(&copy)?)
}

fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string_pretty(value).map_err(|e| Error::other(e.to_string()))
}

fn write_atomic(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let io = |e| Error::io(e, path.display());
    let mut f = fs::File::create(&tmp).map_err(io)?;
    f.write_all(text.as_bytes()).map_err(io)?;
    f.sync_all().map_err(io)?;
    drop(f);
    fs::rename(&tmp, path).map_err(io)
}

/// Contents of an export file. Passwords and keys are never exported.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "onesync_export", rename_all = "snake_case")]
pub enum Export {
    Application { settings: AppSettings },
    Profile { profile: Profile },
    Job { job: Box<Job> },
}

impl Export {
    pub fn write(mut self, path: &Path) -> Result<()> {
        let jobs: Vec<&mut Job> = match &mut self {
            Export::Application { .. } => vec![],
            Export::Profile { profile } => profile.jobs.iter_mut().collect(),
            Export::Job { job } => vec![job],
        };
        jobs.into_iter()
            .flat_map(|j| &mut j.roots)
            .flat_map(|r| r.location.secrets_mut())
            .for_each(String::clear);
        write_atomic(path, &to_json(&self)?)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(|e| Error::io(e, path.display()))?;
        let mut export: Export = serde_json::from_str(&text)
            .map_err(|e| Error::other(text!("error.no_export_file", error = e.to_string())))?;
        // New identities, so imported jobs can never share sync state with existing ones.
        match &mut export {
            Export::Application { .. } => {}
            Export::Job { job } => renew(job),
            Export::Profile { profile } => {
                for job in &mut profile.jobs {
                    let old = job.id.clone();
                    renew(job);
                    for g in &mut profile.groups {
                        g.jobs.iter_mut().filter(|j| **j == old).for_each(|j| *j = job.id.clone());
                    }
                }
            }
        }
        Ok(export)
    }
}

fn renew(job: &mut Job) {
    job.id = new_id();
    job.roots.iter_mut().for_each(|r| r.id = new_id());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Group, Location, Root};

    fn profile() -> Profile {
        let mut job = Job { name: "J".into(), ..Default::default() };
        job.roots[0].location =
            Location::Webdav { url: "https://h/x".into(), login: "u".into(), password: "hunter2".into() };
        let group = Group { id: "g".into(), name: "G".into(), jobs: vec![job.id.clone()] };
        Profile { jobs: vec![job], groups: vec![group], ..Default::default() }
    }

    #[test]
    fn saved_settings_hide_passwords_and_load_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let p = profile();
        save(&path, &p).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("hunter2"));
        let (q, notes) = load(&path).unwrap();
        assert_eq!((q, notes.len()), (p, 0));
    }

    #[test]
    fn damaged_settings_are_an_error_and_stay_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, "{ broken").unwrap();
        assert!(load(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ broken");
        // Unknown and missing fields are fine.
        fs::write(&path, r#"{"jobs":[{"name":"x","future":1}]}"#).unwrap();
        assert_eq!(load(&path).unwrap().0.jobs[0].name, "x");
    }

    #[test]
    fn exports_drop_passwords_and_get_new_identities() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.json");
        let p = profile();
        Export::Profile { profile: p.clone() }.write(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("hunter2"));
        let Export::Profile { profile: q } = Export::read(&path).unwrap() else { panic!() };
        assert_ne!(q.jobs[0].id, p.jobs[0].id);
        assert_eq!(q.groups[0].jobs[0], q.jobs[0].id);
        let _ = Root::default();
    }
}
