//! Command line options, compatible with those of Allway Sync.

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::model::Job;
use crate::text;
use std::path::PathBuf;

/// Every option with the key of its value, if it has one, and of its description.
const OPTIONS: [(&str, &str, &str); 13] = [
    ("-s", "cli.value.some_jobs", "cli.option.s"),
    ("-sg", "cli.value.groups", "cli.option.sg"),
    ("-a", "cli.value.some_jobs", "cli.option.a"),
    ("--check", "cli.value.some_jobs", "cli.option.check"),
    ("-setcur_job", "cli.value.job", "cli.option.setcur_job"),
    ("-e", "", "cli.option.e"),
    ("-es", "", "cli.option.es"),
    ("-m", "", "cli.option.m"),
    ("-l", "", "cli.option.l"),
    ("-lf", "cli.value.folder", "cli.option.lf"),
    ("-p", "", "cli.option.p"),
    ("-r", "", "cli.option.r"),
    ("--data-dir", "cli.value.folder", "cli.option.data_dir"),
];

/// Description of the options. `more` are options that only one of the programs has.
pub fn help(more: &[(&'static str, &'static str)]) -> String {
    let own = OPTIONS.iter().map(|(name, value, about)| {
        let value = if value.is_empty() { String::new() } else { format!(" {}", Text::key(value)) };
        (format!("{name}{value}"), Text::key(about))
    });
    let all: Vec<(String, Text)> = more.iter().map(|(n, about)| (n.to_string(), Text::key(about))).chain(own).collect();
    let width = all.iter().map(|(n, _)| n.chars().count()).max().unwrap_or(0) + 2;
    let mut out: String = all.iter().map(|(n, about)| format!("  {n:width$}{about}\n")).collect();
    out += &format!("\n{}", text!("cli.jobs_note"));
    out
}

/// Which jobs an option refers to.
#[derive(Debug, Clone, PartialEq)]
pub enum Which {
    All,
    Named(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options {
    pub synchronize: Option<Which>,
    pub groups: Vec<String>,
    pub analyze: Option<Which>,
    pub check: Option<Which>,
    pub current: Option<String>,
    pub exit: bool,
    pub exit_on_success: bool,
    pub minimized: bool,
    pub light: bool,
    pub log_dir: Option<PathBuf>,
    pub pause: bool,
    pub resume: bool,
    pub data_dir: Option<PathBuf>,
    /// Options this module does not know, for the caller to interpret or refuse.
    pub other: Vec<String>,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Options> {
    let mut o = Options::default();
    let mut args = args.into_iter().peekable();
    while let Some(a) = args.next() {
        // Everything up to the next option. Commas may be attached to either word.
        let mut values = || {
            let mut v = Vec::new();
            while let Some(x) = args.next_if(|x| !x.starts_with('-')) {
                v.extend(x.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
            }
            v
        };
        let which = |v: Vec<String>| if v.is_empty() { Which::All } else { Which::Named(v) };
        match a.to_lowercase().as_str() {
            "-s" => o.synchronize = Some(which(values())),
            "-sg" => {
                o.groups = values();
                if o.groups.is_empty() {
                    return Err(Error::other(text!("cli.needs_group", option = "-sg")));
                }
            }
            "-a" => o.analyze = Some(which(values())),
            "--check" => o.check = Some(which(values())),
            "-setcur_job" => o.current = values().into_iter().next(),
            "-e" => o.exit = true,
            "-es" => o.exit_on_success = true,
            "-m" => o.minimized = true,
            "-l" => o.light = true,
            "-p" => o.pause = true,
            "-r" => o.resume = true,
            "-lf" | "--data-dir" => {
                let dir = args.next().map(PathBuf::from);
                let dir = dir.ok_or_else(|| Error::other(text!("cli.needs_folder", option = a.as_str())))?;
                if a.eq_ignore_ascii_case("-lf") {
                    o.log_dir = Some(dir);
                } else {
                    o.data_dir = Some(dir);
                }
            }
            _ => o.other.push(a),
        }
    }
    Ok(o)
}

impl Options {
    pub fn jobs_to_synchronize(&self, eng: &Engine) -> Result<Vec<Job>> {
        let mut jobs = match &self.synchronize {
            None => vec![],
            Some(w) => resolve(eng, w)?,
        };
        for j in eng.group_jobs(&self.groups)? {
            if !jobs.iter().any(|x| x.id == j.id) {
                jobs.push(j);
            }
        }
        Ok(jobs)
    }

    pub fn jobs_to_analyze(&self, eng: &Engine) -> Result<Vec<Job>> {
        self.analyze.as_ref().map_or(Ok(vec![]), |w| resolve(eng, w))
    }

    pub fn jobs_to_check(&self, eng: &Engine) -> Result<Vec<Job>> {
        self.check.as_ref().map_or(Ok(vec![]), |w| resolve(eng, w))
    }
}

fn resolve(eng: &Engine, which: &Which) -> Result<Vec<Job>> {
    match which {
        Which::All => Ok(eng.profile().jobs),
        Which::Named(names) => eng.find_jobs(names),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Options {
        parse(args.iter().map(|s| s.to_string())).unwrap()
    }

    /// The examples from the Allway Sync manual, "Command line options".
    #[test]
    fn manual_examples() {
        let named = |v: &[&str]| Some(Which::Named(v.iter().map(|s| s.to_string()).collect()));
        assert_eq!(p(&["-s", "My Documents"]).synchronize, named(&["My Documents"]));
        let many = p(&["-s", "My Documents,", "43A1B297B90946189FD2CD8129AE3190,", "My Pictures"]);
        assert_eq!(many.synchronize, named(&["My Documents", "43A1B297B90946189FD2CD8129AE3190", "My Pictures"]));
        assert_eq!(p(&["-s"]).synchronize, Some(Which::All));
        let o = p(&["-s", "My Documents", "-e"]);
        assert!(o.exit && !o.exit_on_success);
        assert!(p(&["-s", "My Documents", "-m"]).minimized);
        let o = p(&["-s", "-lf", r"c:\logs"]);
        assert_eq!((o.synchronize, o.log_dir), (Some(Which::All), Some(r"c:\logs".into())));
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(parse(["-sg".to_string()]).is_err());
        assert!(parse(["-lf".to_string()]).is_err());
        assert_eq!(p(&["-x", "-e"]).other, ["-x"]);
        assert_eq!(p(&["--check", "-e"]).check, Some(Which::All));
    }
}
