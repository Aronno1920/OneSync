//! OneSync without a window: for scripts, Windows Task Scheduler and unattended servers.
//!
//! Exit codes: 0 success, 1 at least one job had problems, 2 wrong usage or settings.

use onesync_core::cli;
use onesync_core::config::DataDir;
use onesync_core::engine::{Engine, Event};
use onesync_core::i18n;
use onesync_core::log::{stamp, Line};
use onesync_core::schedule::Scheduler;
use onesync_core::session::Goal;
use onesync_core::{text, Error, Result};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// Options that only this program has.
const OWN: [(&str, &str); 5] = [
    ("--list", "cli.option.list"),
    ("--daemon", "cli.option.daemon"),
    ("--quiet", "cli.option.quiet"),
    ("--no-window", "cli.option.no_window"),
    ("--help, --version", "cli.option.help"),
];

fn usage() {
    println!("{}\n\n  onesync-cli [{}]\n", text!("cli.title"), text!("cli.options"));
    println!("{}\n", cli::help(&OWN));
    println!("{}\n\n{}", text!("cli.window_note"), text!("cli.exit_codes"));
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("onesync-cli: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<bool> {
    i18n::set_language(&DataDir::language(None));
    let o = cli::parse(std::env::args().skip(1))?;
    i18n::set_language(&DataDir::language(o.data_dir.clone()));
    let has = |name: &str| o.other.iter().any(|x| x == name);
    if has("--help") || has("-h") {
        usage();
        return Ok(true);
    }
    if has("--version") {
        println!("OneSync {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    let known = ["--list", "--daemon", "--quiet", "--no-window"];
    if let Some(x) = o.other.iter().find(|x| !known.contains(&x.as_str())) {
        return Err(Error::other(text!("cli.see_help", option = x.as_str())));
    }
    if has("--no-window") {
        leave_console();
    }
    let eng = Engine::open(DataDir::locate(o.data_dir.clone())?, true, Box::new(|_: Event| {}))?;
    if let Some(d) = &o.log_dir {
        eng.log.set_path(d.join("onesync.log"));
    }
    if has("--list") {
        let p = eng.profile();
        for j in &p.jobs {
            let roots: Vec<_> = j.roots.iter().map(|r| r.location.display()).collect();
            println!("{}  {}  [{}]", j.id, j.name, roots.join(" | "));
        }
        for g in &p.groups {
            println!("{}", text!("cli.group", name = g.name.as_str(), n = g.jobs.len()));
        }
        return Ok(true);
    }

    let sync = o.jobs_to_synchronize(&eng)?;
    let analyze = o.jobs_to_analyze(&eng)?;
    let daemon = has("--daemon");
    if sync.is_empty() && analyze.is_empty() && !daemon {
        usage();
        return Ok(o.synchronize.is_some() || o.analyze.is_some());
    }
    let mut printer = Printer { eng: eng.clone(), last: 0, quiet: has("--quiet") || has("--no-window") };
    let mut runs = Vec::new();
    for (jobs, goal) in [(&analyze, Goal::Analyze), (&sync, Goal::Synchronize)] {
        for j in jobs {
            // Nobody is there to decide, so the settings for automatic mode apply.
            runs.push((j, goal, eng.start(&j.id, goal, true)?));
        }
        while runs.iter().any(|(_, _, r)| !r.is_finished()) {
            printer.print();
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let mut ok = true;
    for (job, goal, run) in runs {
        let success = run.join().unwrap_or(false);
        printer.print();
        ok &= success;
        if goal == Goal::Analyze && !printer.quiet {
            let c = eng.overview(&job.id).counts;
            let n = |k: &str| c.get(k).copied().unwrap_or(0);
            let counts = text!(
                "cli.counts",
                new = n("new"),
                changed = n("changed"),
                deleted = n("deleted"),
                unchanged = n("unchanged"),
                excluded = n("excluded"),
                questionable = n("questionable"),
            );
            println!("{}", text!("log.job", job = job.name.as_str(), text = counts));
        }
    }
    if daemon {
        let _scheduler = Scheduler::start(eng.clone(), o.light);
        loop {
            printer.print();
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    Ok(ok)
}

/// Does nothing in a console that belongs to somebody else, such as a command prompt.
fn leave_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
        let mut processes = [0u32; 2];
        // SAFETY: the buffer has room for the number of entries given.
        unsafe {
            if GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) == 1 {
                FreeConsole();
            }
        }
    }
}

struct Printer {
    eng: Arc<Engine>,
    last: u64,
    quiet: bool,
}

impl Printer {
    fn print(&mut self) {
        for Line { id, time, level, text } in self.eng.log.since(self.last) {
            self.last = id;
            let t = chrono::DateTime::from_timestamp_millis(time).unwrap_or_default().with_timezone(&chrono::Local);
            let line = format!("{}{text}", stamp(t));
            if level >= onesync_core::model::LogLevel::Error {
                eprintln!("{line}");
            } else if !self.quiet {
                println!("{line}");
            }
        }
    }
}
