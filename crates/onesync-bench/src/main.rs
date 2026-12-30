//! Measures how fast files get from one place to another.
//!
//! - Every measurement is a process of its own, so that time, processor and memory are measured
//!   in the same way for OneSync and for the programs it is compared with.
//! - OneSync does what it does for its users: a whole job with analysis, records and all
//!   precautions.
//! - The ways take turns, so that a disturbance does not always hit the same one, and the
//!   original is read from the disk each time, not from the cache.

mod data;
mod line;
mod process;
mod site;
mod stats;

use onesync_core::config::DataDir;
use onesync_core::engine::Engine;
use onesync_core::model::{Cache, Job, Location, LogLevel, OnWarning, PerMode, Rules, Transfers, Way};
use onesync_core::session::Goal;
use process::{Running, Usage};
use serde::{Deserialize, Serialize};
use site::{Area, Site};
use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "\
Measures how fast files get from one place to another, and which way is the fastest.

  onesync-bench <from> <to> [options]

A place is a folder, or a .json file with the location of a server as it stands in an exported
job (one of the two has to be a folder). Test files are made in a folder of their own inside each
of them, and deleted at the end.

  --only large,small,recovery   What to measure. These three if not given. There is also
                                jobs-large and jobs-small: two jobs that are started together,
                                each with a large file or many small ones. And check-large and
                                check-small: how long it takes to check the copies afterwards.
  --rounds N                    How often to measure every way. 5 if not given.
  --large MB                    Size of the large file. 2048 if not given.
  --small N                     Number of small files. 10000 if not given.
  --ways A,B,C                  Only these ways:
                                auto       as OneSync decides
                                system     copy function of the operating system
                                stream     from beginning to end
                                4x8        4 parts of 8 MB at the same time
                                f16        16 files at the same time
                                robocopy, robocopy16   for comparison (Windows)
                                queue      two jobs take turns if they share a disk
                                together   two jobs run at the same time, as OneSync does
                                A trailing + reads every copy back and compares it.
                                A trailing ! goes around the file cache.
  --json FILE                   Also write all measurements to a file.

  onesync-bench line <address:port> <address:port> [--delay MS] [--mbit N]

Passes everything on from the first address to the second, TCP and UDP, as if there were a line
with this delay in each direction and this bandwidth in between.
";

struct Options {
    from: Site,
    to: Site,
    only: Vec<String>,
    rounds: usize,
    large: u64,
    small: usize,
    ways: Option<Vec<String>>,
    json: Option<PathBuf>,
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Option<Options>> {
    let list = |s: String| s.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>();
    let mut o = Options {
        from: Site::folder(Path::new("")),
        to: Site::folder(Path::new("")),
        only: list("large,small,recovery".into()),
        rounds: 5,
        large: 2048,
        small: 10_000,
        ways: None,
        json: None,
    };
    let mut places = Vec::new();
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--only" => o.only = list(value()?),
            "--rounds" => o.rounds = value()?.parse()?,
            "--large" => o.large = value()?.parse()?,
            "--small" => o.small = value()?.parse()?,
            "--ways" => o.ways = Some(list(value()?)),
            "--json" => o.json = Some(value()?.into()),
            _ if a.starts_with('-') => return Ok(None),
            _ => places.push(Site::parse(&a)?),
        }
    }
    let Ok([from, to]) = <[Site; 2]>::try_from(places) else { return Ok(None) };
    (o.from, o.to) = (from, to);
    let one_folder = o.from.path.is_some() || o.to.path.is_some();
    Ok((one_folder && o.rounds > 0).then_some(o))
}

// ---------------------------------------------------------------- ways

#[derive(Clone)]
struct Contender {
    name: String,
    how: How,
}

#[derive(Clone)]
enum How {
    OneSync { transfers: Transfers, verify: bool },
    Robocopy { args: Vec<String> },
}

fn contender(name: &str) -> Result<Contender> {
    let mut transfers = Transfers::default();
    let plain = name.trim_end_matches(['+', '!']);
    let (verify, unbuffered) = (name[plain.len()..].contains('+'), name[plain.len()..].contains('!'));
    transfers.cache = match unbuffered {
        true => Cache::Around,
        false if ["auto", "queue", "together"].contains(&plain) => Cache::Automatic,
        false => Cache::Use,
    };
    let how = if let Some(n) = plain.strip_prefix("robocopy") {
        let mut args: Vec<String> = Vec::new();
        if !n.is_empty() {
            args.push(format!("/MT:{n}"));
        }
        if unbuffered {
            args.push("/J".into());
        }
        How::Robocopy { args }
    } else {
        match plain {
            "auto" | "together" => {}
            "queue" => transfers.take_turns = true,
            "system" => transfers.way = Way::System,
            "stream" => transfers.way = Way::Stream,
            p if p.starts_with('f') => transfers.files = p[1..].parse()?,
            p => {
                let (parts, size) = p.split_once('x').ok_or(format!("Unknown way: {name}"))?;
                transfers.way = Way::Parts;
                (transfers.parts, transfers.part_mb) = (parts.parse()?, size.parse()?);
            }
        }
        How::OneSync { transfers, verify }
    };
    Ok(Contender { name: name.into(), how })
}

// ---------------------------------------------------------------- one measurement

/// What the measured process is told to do.
#[derive(Serialize, Deserialize)]
struct Task {
    data: PathBuf,
    /// Where every job copies from and to.
    jobs: Vec<(Location, Location)>,
    transfers: Transfers,
    verify: bool,
    /// Afterwards, compare the contents of all files.
    check: bool,
    /// Say now and then how far it is.
    chatty: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Report {
    analysis: f64,
    transfer: f64,
    /// Seconds until the first of several jobs was finished.
    #[serde(default)]
    first: f64,
    /// Seconds for checking the files.
    #[serde(default)]
    check: f64,
    copied: u64,
    failed: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
struct Sample {
    #[serde(flatten)]
    usage: Usage,
    /// Seconds until the copies are really on the disk.
    stored: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<Report>,
}

/// Whole jobs, as users run them.
fn work(task: Task) -> Result<()> {
    let eng = Engine::open(DataDir::locate(Some(task.data))?, true, Box::new(|_| {}))?;
    // After an interruption, the second run finds the job as it was.
    if eng.profile().jobs.is_empty() {
        let make = |(n, (from, to)): (usize, (Location, Location))| {
            let mut job = Job { name: format!("Benchmark {n}"), source: Some(0), ..Default::default() };
            // The number of files at the same time comes from the general settings.
            job.rules = Rules { files: 0, verify: task.verify, ..Default::default() };
            let go_on = PerMode::new(OnWarning::Ignore, OnWarning::Ignore);
            job.handling.substantial_difference = go_on;
            job.handling.other_warning = go_on;
            (job.roots[0].location, job.roots[1].location) = (from, to);
            job
        };
        let jobs: Vec<Job> = task.jobs.into_iter().enumerate().map(make).collect();
        eng.update(|p| {
            p.settings.transfers = task.transfers;
            p.settings.log_level = LogLevel::Error;
            p.jobs = jobs;
            Ok(())
        })?;
    }
    let jobs: Vec<String> = eng.profile().jobs.into_iter().map(|j| j.id).collect();
    let mut report = Report::default();
    if jobs.len() > 1 {
        let since = Instant::now();
        let mut runs = jobs.iter().map(|j| eng.start(j, Goal::Synchronize, false)).collect::<onesync_core::Result<Vec<_>>>()?;
        while !runs.is_empty() {
            if let Some(n) = runs.iter().position(|r| r.is_finished()) {
                if !runs.remove(n).join().unwrap_or(false) {
                    return Err("A job failed.".into());
                }
                if report.first == 0.0 {
                    report.first = since.elapsed().as_secs_f64();
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        report.transfer = since.elapsed().as_secs_f64();
        for j in &jobs {
            report.copied += eng.session(j).counters.read().files_copied.load(Relaxed);
        }
        println!("{}", serde_json::to_string(&report)?);
        return Ok(());
    }
    let job = jobs[0].clone();
    for goal in [Goal::Analyze, Goal::Synchronize, Goal::Check].into_iter().take(if task.check { 3 } else { 2 }) {
        let since = Instant::now();
        let run = eng.start(&job, goal, false)?;
        while task.chatty && !run.is_finished() {
            let s = eng.status(&job);
            println!("{}", s.bytes_done);
            std::io::stdout().flush()?;
            std::thread::sleep(Duration::from_millis(50));
        }
        let success = run.join().unwrap_or(false);
        let took = since.elapsed().as_secs_f64();
        match goal {
            Goal::Analyze => report.analysis = took,
            Goal::Synchronize => {
                report.transfer = took;
                report.copied = eng.session(&job).counters.read().files_copied.load(Relaxed);
            }
            Goal::Check => report.check = took,
        }
        if !success {
            for m in eng.overview(&job).messages {
                eprintln!("{}", m.text);
            }
            return Err("The job failed.".into());
        }
    }
    let s = eng.session(&job);
    let c = s.counters.read();
    report.failed = c.failed.load(Relaxed);
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

fn start(task: &Task) -> Result<Running> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("--work").arg(serde_json::to_string(task)?);
    Ok(Running::start(&mut command)?)
}

/// Copy everything in `from` to `to`, which does not exist yet. With several jobs, each has a
/// folder of its own in both, named after its number. `check` measures checking the copies instead.
fn measure(c: &Contender, from: &Site, to: &Site, data: &Path, jobs: usize, check: bool) -> Result<Sample> {
    match &c.how {
        How::OneSync { transfers, verify } => {
            data::remove(data)?;
            let job = |n: usize| (from.inside(&n.to_string()).location, to.inside(&n.to_string()).location);
            let task = Task {
                data: data.into(),
                jobs: if jobs > 1 { (1..=jobs).map(job).collect() } else { vec![(from.location.clone(), to.location.clone())] },
                transfers: transfers.clone(),
                verify: *verify,
                check,
                chatty: false,
            };
            let mut p = start(&task)?;
            let output = std::io::read_to_string(p.output())?;
            let (usage, code) = p.wait()?;
            if code != 0 {
                return Err(format!("{} ended with code {code}", c.name).into());
            }
            let report: Report = serde_json::from_str(output.trim())?;
            // OneSync has waited for the disk already.
            Ok(Sample { stored: if check { report.check } else { usage.seconds }, report: Some(report), usage })
        }
        How::Robocopy { args } => {
            let (Some(from), Some(to)) = (&from.path, &to.path) else { return Err("robocopy knows only folders".into()) };
            let since = Instant::now();
            let mut p = Running::start(
                Command::new("robocopy").arg(from).arg(to).args(["/E", "/R:0", "/NFL", "/NDL", "/NJH", "/NJS", "/NP"]).args(args),
            )?;
            std::io::read_to_string(p.output())?;
            let (usage, code) = p.wait()?;
            // Everything below 8 is some kind of success.
            if !(0..8).contains(&code) {
                return Err(format!("robocopy ended with code {code}").into());
            }
            data::store(&data::files(to)?)?;
            Ok(Sample { usage, stored: since.elapsed().as_secs_f64(), report: None })
        }
    }
}

// ---------------------------------------------------------------- comparison

#[derive(Serialize)]
struct Series {
    what: String,
    way: String,
    files: usize,
    bytes: u64,
    samples: Vec<Sample>,
}

/// Where the state of the program and the originals of the test files can be: in the one place
/// that is certainly a folder here.
fn here(areas: &(Area, Area)) -> &Path {
    areas.0 .0.path.as_deref().or(areas.1 .0.path.as_deref()).expect("one of them is a folder")
}

/// Bring test files to the place that they are to be copied from.
fn offer(what: &str, areas: &(Area, Area)) -> Result<Site> {
    let from = areas.0 .0.inside(what);
    if from.path.is_none() {
        eprintln!("Sending the test files to the server");
        measure(&contender("auto")?, &Site::folder(&here(areas).join(what)), &from, &here(areas).join("state"), 1, false)?;
    }
    Ok(from)
}

fn compare(what: &str, names: &[String], o: &Options, areas: &(Area, Area), bytes: u64) -> Result<Vec<Series>> {
    let from = offer(what, areas)?;
    let data = here(areas).join("state");
    let files = data::files(&here(areas).join(what))?;
    let ways: Vec<Contender> = names.iter().map(|n| contender(n)).collect::<Result<_>>()?;
    let mut all: Vec<Series> = ways
        .iter()
        .map(|w| Series { what: what.into(), way: w.name.clone(), files: files.len(), bytes, samples: vec![] })
        .collect();
    for round in 0..o.rounds {
        for i in 0..ways.len() {
            // Nobody always comes after the same one.
            let i = if round % 2 == 0 { (i + round) % ways.len() } else { (ways.len() * 2 - 1 - i + round) % ways.len() };
            // A new name each time, because some servers delete things later than they say.
            let to = areas.1 .0.inside(&format!("copy{round}-{i}"));
            data::forget(&files)?;
            std::thread::sleep(Duration::from_millis(500));
            let s = measure(&ways[i], &from, &to, &data, if what.starts_with("jobs-") { 2 } else { 1 }, what.starts_with("check-"))?;
            if to.count()? != files.len() {
                return Err(format!("{} has not copied everything", ways[i].name).into());
            }
            to.remove()?;
            eprintln!("  round {}, {:<12} {:>7.2} s", round + 1, ways[i].name, s.stored);
            all[i].samples.push(s);
        }
    }
    data::remove(&data)?;
    Ok(all)
}

fn table(all: &[Series]) {
    let stored = |s: &Series| s.samples.iter().map(|x| x.stored).collect::<Vec<f64>>();
    let mid = |s: &Series, f: fn(&Sample) -> f64| stats::median(&s.samples.iter().map(f).collect::<Vec<_>>());
    let mut order: Vec<&Series> = all.iter().collect();
    order.sort_by(|a, b| stats::median(&stored(a)).total_cmp(&stats::median(&stored(b))));
    let Some(best) = order.first() else { return };
    let megabytes = best.bytes as f64 / (1u64 << 20) as f64;
    println!("\n{}: {} files, {megabytes:.0} MB, {} rounds\n", best.what, best.files, best.samples.len());
    println!("| Way | Stored after (median) | Range | MB/s | Files/s | Program ended | Processor | Memory | Compared with the first |");
    println!("|---|---|---|---|---|---|---|---|---|");
    for s in &order {
        let times = stored(s);
        let (m, (low, high)) = (stats::median(&times), stats::range(&times));
        let verdict = if std::ptr::eq(*s, *best) {
            "–".to_string()
        } else if stats::chance(&stored(best), &times) < stats::CLEAR {
            format!("{:.0} % more time", (m / stats::median(&stored(best)) - 1.0) * 100.0)
        } else {
            "no clear difference".to_string()
        };
        println!(
            "| {} | {m:.2} s | {low:.2} to {high:.2} s | {:.0} | {:.0} | {:.2} s | {:.2} s | {:.0} MB | {verdict} |",
            s.way,
            megabytes / m,
            s.files as f64 / m,
            mid(s, |x| x.usage.seconds),
            mid(s, |x| x.usage.cpu),
            mid(s, |x| x.usage.memory as f64) / (1u64 << 20) as f64,
        );
    }
    for s in &order {
        let first = mid(s, |x| x.report.as_ref().map_or(0.0, |r| r.first));
        if first > 0.0 {
            println!("\n{}: first job finished after {first:.2} s", s.way);
        }
    }
}

/// End a transfer halfway like a power failure would, and see what the next run has to do.
fn recovery(o: &Options, areas: &(Area, Area), bytes: u64) -> Result<()> {
    let from = offer("large", areas)?;
    let (to, data) = (areas.1 .0.inside("copy"), here(areas).join("state"));
    let files = data::files(&here(areas).join("large"))?;
    println!("\nrecovery: {} MB, interrupted halfway, {} rounds\n", bytes >> 20, o.rounds);
    println!("| Round | Interrupted at | Finished after | Written again | The whole file takes |");
    println!("|---|---|---|---|---|");
    for round in 1..=o.rounds {
        let mut task =
            Task { data: data.clone(), jobs: vec![(from.location.clone(), to.location.clone())], transfers: Transfers::default(), verify: false, check: false, chatty: true };
        to.remove()?;
        data::remove(&data)?;
        data::forget(&files)?;
        let mut p = start(&task)?;
        let mut at = 0;
        for line in BufReader::new(p.output()).lines() {
            at = line?.parse().unwrap_or(at);
            if at >= bytes / 2 {
                p.kill();
                break;
            }
        }
        p.wait()?;
        if to.has("large.bin")? {
            return Err("The transfer was finished before it could be interrupted. Choose a larger file.".into());
        }
        data::forget(&files)?;
        task.chatty = false;
        let mut p = start(&task)?;
        std::io::read_to_string(p.output())?;
        let (rest, code) = p.wait()?;
        if code != 0 {
            return Err("The second run failed.".into());
        }
        if from.hash("large.bin")? != to.hash("large.bin")? {
            return Err("The copy differs from the original.".into());
        }
        to.remove()?;
        data::forget(&files)?;
        let whole = measure(&contender("auto")?, &from, &to, &data, 1, false)?;
        println!(
            "| {round} | {} MB | {:.2} s | {} MB | {:.2} s |",
            at >> 20,
            rest.seconds,
            rest.written >> 20,
            whole.stored
        );
    }
    to.remove()?;
    data::remove(&data)?;
    Ok(())
}

// ---------------------------------------------------------------- everything

fn describe(what: &str, site: &Site) -> Result<()> {
    let p = site.open()?.place();
    let share = p.share.map_or(String::new(), |s| {
        let (a, b, c) = s.dialect;
        format!(", SMB {a}.{b}.{c}{}", if s.multichannel { " with multichannel" } else { "" })
    });
    println!("- {what} {}: {:?}, {}{share}", site.location.display(), p.medium, if p.file_system.is_empty() { "?" } else { &p.file_system });
    Ok(())
}

fn run(o: &Options) -> Result<()> {
    let areas = (Area::new(&o.from, "from")?, Area::new(&o.to, "to")?);
    println!("- OneSync {} on {}", env!("CARGO_PKG_VERSION"), chrono::Local::now().format("%Y-%m-%d %H:%M"));
    let m = onesync_core::transfer::facts::Machine::now();
    println!("- {} {}, {} processors, {} GB of memory free", std::env::consts::OS, std::env::consts::ARCH, m.processors, m.free_memory >> 30);
    describe("From", &o.from)?;
    describe("To", &o.to)?;
    let names = |usual: &[&str]| {
        let folders = o.from.path.is_some() && o.to.path.is_some();
        let fits = |n: &&str| (cfg!(windows) && folders) || !(n.starts_with("robocopy") || n.starts_with("system"));
        o.ways.clone().unwrap_or_else(|| usual.iter().filter(|n| fits(n)).map(|n| n.to_string()).collect())
    };
    let mut all = Vec::new();
    for what in &o.only {
        eprintln!("Preparing: {what}");
        match what.as_str() {
            "large" => {
                let bytes = data::large(&here(&areas).join("large"), o.large)?;
                let ways = ["auto", "system", "system!", "stream", "1x4", "2x4", "4x4", "8x4", "4x16", "robocopy", "robocopy!"];
                let series = compare("large", &names(&ways), o, &areas, bytes)?;
                table(&series);
                all.extend(series);
            }
            "small" => {
                let bytes = data::small(&here(&areas).join("small"), o.small)?;
                let ways = ["auto", "f1", "f2", "f4", "f8", "f16", "f32", "robocopy", "robocopy8", "robocopy32"];
                let series = compare("small", &names(&ways), o, &areas, bytes)?;
                table(&series);
                all.extend(series);
            }
            "jobs-large" | "jobs-small" => {
                let mut bytes = 0;
                for n in ["1", "2"] {
                    let dir = here(&areas).join(what).join(n);
                    bytes += if what == "jobs-large" { data::large(&dir, o.large)? } else { data::small(&dir, o.small)? };
                }
                let series = compare(what, &names(&["queue", "together"]), o, &areas, bytes)?;
                table(&series);
                all.extend(series);
            }
            "check-large" | "check-small" => {
                let dir = here(&areas).join(what);
                let bytes = if what == "check-large" { data::large(&dir, o.large)? } else { data::small(&dir, o.small)? };
                let series = compare(what, &names(&["auto"]), o, &areas, bytes)?;
                table(&series);
                all.extend(series);
            }
            "recovery" => {
                let bytes = data::large(&here(&areas).join("large"), o.large)?;
                recovery(o, &areas, bytes)?;
            }
            other => return Err(format!("Unknown measurement: {other}").into()),
        }
    }
    if let Some(f) = &o.json {
        std::fs::write(f, serde_json::to_string_pretty(&all)?)?;
    }
    Ok(())
}

fn line(mut args: impl Iterator<Item = String>) -> Result<()> {
    let (mut places, mut delay, mut megabits) = (Vec::new(), 0.0, None);
    while let Some(a) = args.next() {
        let mut number = || -> Result<f64> { Ok(args.next().ok_or(format!("{a} needs a value"))?.parse()?) };
        match a.as_str() {
            "--delay" => delay = number()?,
            "--mbit" => megabits = Some(number()?),
            _ => places.push(a),
        }
    }
    let [listen, target] = &places[..] else { return Err("Two addresses are needed".into()) };
    Ok(line::run(listen, target, Duration::from_secs_f64(delay / 1000.0), megabits)?)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|a| a == "--work").is_some() {
        let done = serde_json::from_str(&args.next().unwrap_or_default()).map_err(Into::into).and_then(work);
        return match done {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.next_if(|a| a == "line").is_some() {
        return match line(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("onesync-bench: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let done = match options(args) {
        Ok(Some(o)) => run(&o),
        Ok(None) => {
            print!("{HELP}");
            Ok(())
        }
        Err(e) => Err(e),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("onesync-bench: {e}");
            ExitCode::FAILURE
        }
    }
}
