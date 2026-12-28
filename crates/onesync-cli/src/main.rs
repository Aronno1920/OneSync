//! OneSync without a window: for scripts, Windows Task Scheduler and unattended servers.
//!
//! Exit codes: 0 success, 1 at least one job had problems, 2 wrong usage or settings.

use onesync_core::cli;
use onesync_core::config::DataDir;
use onesync_core::direct::{self, server};
use onesync_core::edition::Edition;
use onesync_core::engine::{Engine, Event};
use onesync_core::i18n;
use onesync_core::log::{self, stamp, Line};
use onesync_core::model::LogLevel;
use onesync_core::schedule::Scheduler;
use onesync_core::session::Goal;
use onesync_core::{text, Error, Result};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// Options that only this program has.
const OWN: [(&str, &str); 9] = [
    ("--list", "cli.option.list"),
    ("--daemon", "cli.option.daemon"),
    ("--quiet", "cli.option.quiet"),
    ("--no-window", "cli.option.no_window"),
    ("--serve", "cli.option.serve"),
    ("--port", "cli.option.port"),
    ("--read-only", "cli.option.read_only"),
    ("--new-code", "cli.option.new_code"),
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
    if has("--serve") {
        if has("--no-window") {
            leave_console();
        }
        return serve(&o);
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
        eng.log.set_path(d.join(log::FILE));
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
    eng.respect_edition();
    // In the log as well, because nobody sees what a scheduled task prints.
    eng.edition().check().inspect_err(|e| eng.log.add(LogLevel::Error, e))?;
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

/// Offer a folder to other computers until somebody ends the program.
fn serve(o: &cli::Options) -> Result<bool> {
    let (mut folder, mut port, mut read_only, mut new_code, mut quiet) = (None, direct::PORT, false, false, false);
    let mut options = o.other.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--serve" => folder = options.next().filter(|f| !f.starts_with("--")).cloned(),
            "--port" => {
                let number = options.next().and_then(|n| n.parse().ok());
                port = number.ok_or_else(|| Error::other(text!("cli.needs_port")))?;
            }
            "--read-only" => read_only = true,
            "--new-code" => new_code = true,
            "--quiet" | "--no-window" => quiet = true,
            x => return Err(Error::other(text!("cli.see_help", option = x))),
        }
    }
    let folder = folder.ok_or_else(|| Error::other(text!("cli.needs_folder", option = "--serve")))?;
    let folder = std::path::absolute(&folder).map_or(folder, |f| f.display().to_string());
    let offer = server::Offer { folder: folder.clone(), address: server::everywhere(port), read_only, new_code };
    let say = move |t| {
        if !quiet {
            println!("{}  {t}", stamp(chrono::Local::now()));
        }
    };
    let data = DataDir::locate(o.data_dir.clone())?;
    Edition::now(&data).check()?;
    let server = server::Server::start(&data, offer, Arc::new(say))?;
    let about = if read_only { text!("serve.read_only", folder = folder) } else { text!("serve.offered", folder = folder) };
    println!("{about}\n");
    println!("{}", text!("serve.computer", name = onesync_core::vars::computer_name()));
    println!("{}", text!("serve.port", port = server.port().to_string()));
    println!("{}\n", text!("serve.code", code = server.code()));
    println!("{}\n", text!("serve.end"));
    loop {
        std::thread::sleep(Duration::from_secs(60));
        Edition::now(&data).check()?;
    }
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
            if level >= LogLevel::Error {
                eprintln!("{line}");
            } else if !self.quiet {
                println!("{line}");
            }
        }
    }
}
