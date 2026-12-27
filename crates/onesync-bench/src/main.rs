//! Measures how fast files get from one place to another.
//!
//! - Every measurement is a process of its own, so that time, processor and memory are measured
//!   in the same way for OneSync and for the programs it is compared with.
//! - OneSync does what it does for its users: a whole job with analysis, records and all
//!   precautions.
//! - The ways take turns, so that a disturbance does not always hit the same one, and the
//!   original is read from the disk each time, not from the cache.

mod data;
mod process;
mod stats;

use data::Area;
use onesync_core::config::DataDir;
use onesync_core::engine::Engine;
use onesync_core::model::{Job, Location, OnWarning, PerMode, Rules, Transfers, Way};
use onesync_core::session::Goal;
use onesync_core::storage;
use process::{Running, Usage};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "\
Measures how fast files get from one folder to another, and which way is the fastest.

  onesync-bench <from> <to> [options]

Both folders may be on any disk or server. Test files are made in a folder of their own inside
each of them, and deleted at the end.

  --only large,small,recovery   What to measure. Everything if not given.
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
                                A trailing + reads every copy back and compares it.
                                A trailing ! goes around the file cache.
  --json FILE                   Also write all measurements to a file.
";

struct Options {
    from: PathBuf,
    to: PathBuf,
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
        from: PathBuf::new(),
        to: PathBuf::new(),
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
            _ => places.push(std::path::absolute(a)?),
        }
    }
    let [from, to] = places.try_into().unwrap_or_default();
    (o.from, o.to) = (from, to);
    Ok((!o.from.as_os_str().is_empty() && o.rounds > 0).then_some(o))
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
    transfers.unbuffered = unbuffered;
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
            "auto" => {}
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
    from: PathBuf,
    to: PathBuf,
    transfers: Transfers,
    verify: bool,
    /// Say now and then how far it is.
    chatty: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Report {
    analysis: f64,
    transfer: f64,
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

fn folder(path: &Path) -> Location {
    Location::Folder { path: path.to_string_lossy().into(), login: String::new(), password: String::new() }
}

/// A whole job, as users run it.
fn work(task: Task) -> Result<()> {
    let eng = Engine::open(DataDir::locate(Some(task.data))?, true, Box::new(|_| {}))?;
    // After an interruption, the second run finds the job as it was.
    if eng.profile().jobs.is_empty() {
        let mut job = Job { name: "Benchmark".into(), source: Some(0), ..Default::default() };
        // The number of files at the same time comes from the general settings.
        job.rules = Rules { files: 0, verify: task.verify, ..Default::default() };
        let go_on = PerMode::new(OnWarning::Ignore, OnWarning::Ignore);
        job.handling.substantial_difference = go_on;
        job.handling.other_warning = go_on;
        (job.roots[0].location, job.roots[1].location) = (folder(&task.from), folder(&task.to));
        eng.update(|p| {
            p.settings.transfers = task.transfers;
            p.settings.log_to_file = false;
            p.jobs.push(job);
            Ok(())
        })?;
    }
    let job = eng.profile().jobs[0].id.clone();
    let mut report = Report::default();
    for goal in [Goal::Analyze, Goal::Synchronize] {
        let since = Instant::now();
        let run = eng.start(&job, goal, false)?;
        while task.chatty && !run.is_finished() {
            let s = eng.status(&job);
            println!("{}", s.bytes_done);
            std::io::stdout().flush()?;
            std::thread::sleep(Duration::from_millis(50));
        }
        let success = run.join().unwrap_or(false);
        *(if goal == Goal::Analyze { &mut report.analysis } else { &mut report.transfer }) = since.elapsed().as_secs_f64();
        if !success {
            for m in eng.overview(&job).messages {
                eprintln!("{}", m.text);
            }
            return Err("The job failed.".into());
        }
    }
    let s = eng.session(&job);
    let c = s.counters.read();
    (report.copied, report.failed) = (c.files_copied.load(Relaxed), c.failed.load(Relaxed));
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

fn start(task: &Task) -> Result<Running> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("--work").arg(serde_json::to_string(task)?);
    Ok(Running::start(&mut command)?)
}

/// Copy everything in `from` to `to`, which does not exist yet.
fn measure(c: &Contender, from: &Path, to: &Path, data: &Path) -> Result<Sample> {
    match &c.how {
        How::OneSync { transfers, verify } => {
            data::remove(data)?;
            let task = Task {
                data: data.into(),
                from: from.into(),
                to: to.into(),
                transfers: transfers.clone(),
                verify: *verify,
                chatty: false,
            };
            let mut p = start(&task)?;
            let output = std::io::read_to_string(p.output())?;
            let (usage, code) = p.wait()?;
            if code != 0 {
                return Err(format!("{} ended with code {code}", c.name).into());
            }
            // OneSync has waited for the disk already.
            Ok(Sample { stored: usage.seconds, report: Some(serde_json::from_str(output.trim())?), usage })
        }
        How::Robocopy { args } => {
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

fn compare(what: &str, names: &[String], o: &Options, areas: &(Area, Area), bytes: u64) -> Result<Vec<Series>> {
    let from = areas.0 .0.join(what);
    let to = areas.1 .0.join("copy");
    let data = areas.0 .0.join("state");
    let files = data::files(&from)?;
    let ways: Vec<Contender> = names.iter().map(|n| contender(n)).collect::<Result<_>>()?;
    let mut all: Vec<Series> = ways
        .iter()
        .map(|w| Series { what: what.into(), way: w.name.clone(), files: files.len(), bytes, samples: vec![] })
        .collect();
    for round in 0..o.rounds {
        for i in 0..ways.len() {
            // Nobody always comes after the same one.
            let i = if round % 2 == 0 { (i + round) % ways.len() } else { (ways.len() * 2 - 1 - i + round) % ways.len() };
            data::remove(&to)?;
            data::forget(&files)?;
            std::thread::sleep(Duration::from_millis(500));
            let s = measure(&ways[i], &from, &to, &data)?;
            if data::files(&to)?.len() != files.len() {
                return Err(format!("{} has not copied everything", ways[i].name).into());
            }
            eprintln!("  round {}, {:<12} {:>7.2} s", round + 1, ways[i].name, s.stored);
            all[i].samples.push(s);
        }
    }
    data::remove(&to)?;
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
}

/// End a transfer halfway like a power failure would, and see what the next run has to do.
fn recovery(o: &Options, areas: &(Area, Area), bytes: u64) -> Result<()> {
    let from = areas.0 .0.join("large");
    let (to, data) = (areas.1 .0.join("copy"), areas.0 .0.join("state"));
    let files = data::files(&from)?;
    println!("\nrecovery: {} MB, interrupted halfway, {} rounds\n", bytes >> 20, o.rounds);
    println!("| Round | Interrupted at | Finished after | Written again | The whole file takes |");
    println!("|---|---|---|---|---|");
    for round in 1..=o.rounds {
        let mut task =
            Task { data: data.clone(), from: from.clone(), to: to.clone(), transfers: Transfers::default(), verify: false, chatty: true };
        for d in [&to, &data] {
            data::remove(d)?;
        }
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
        if files_named(&to, "large.bin")? {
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
        let same = |a: &Path, b: &Path| -> Result<bool> { Ok(hash(a)? == hash(b)?) };
        if !same(&from.join("large.bin"), &to.join("large.bin"))? {
            return Err("The copy differs from the original.".into());
        }
        data::remove(&to)?;
        data::forget(&files)?;
        let whole = measure(&contender("auto")?, &from, &to, &data)?;
        println!(
            "| {round} | {} MB | {:.2} s | {} MB | {:.2} s |",
            at >> 20,
            rest.seconds,
            rest.written >> 20,
            whole.stored
        );
    }
    data::remove(&to)?;
    data::remove(&data)?;
    Ok(())
}

fn files_named(dir: &Path, name: &str) -> Result<bool> {
    Ok(dir.exists() && data::files(dir)?.iter().any(|f| f.file_name().is_some_and(|n| n == name)))
}

fn hash(file: &Path) -> Result<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    std::io::copy(&mut std::fs::File::open(file)?, &mut h)?;
    Ok(h.finalize())
}

// ---------------------------------------------------------------- everything

fn describe(what: &str, path: &Path) -> Result<()> {
    let (st, _) = storage::open(&folder(path), chrono::Local::now())?;
    let p = st.place();
    let share = p.share.map_or(String::new(), |s| {
        let (a, b, c) = s.dialect;
        format!(", SMB {a}.{b}.{c}{}", if s.multichannel { " with multichannel" } else { "" })
    });
    println!("- {what} {}: {:?}, {}{share}", path.display(), p.medium, if p.file_system.is_empty() { "?" } else { &p.file_system });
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
        let fits = |n: &&str| cfg!(windows) || !n.starts_with("robocopy");
        o.ways.clone().unwrap_or_else(|| usual.iter().filter(|n| fits(n)).map(|n| n.to_string()).collect())
    };
    let mut all = Vec::new();
    for what in &o.only {
        eprintln!("Preparing: {what}");
        match what.as_str() {
            "large" => {
                let bytes = data::large(&areas.0 .0.join("large"), o.large)?;
                let ways = ["auto", "system", "system!", "stream", "1x4", "2x4", "4x4", "8x4", "4x16", "robocopy", "robocopy!"];
                let series = compare("large", &names(&ways), o, &areas, bytes)?;
                table(&series);
                all.extend(series);
            }
            "small" => {
                let bytes = data::small(&areas.0 .0.join("small"), o.small)?;
                let ways = ["auto", "f1", "f2", "f4", "f8", "f16", "f32", "robocopy", "robocopy8", "robocopy32"];
                let series = compare("small", &names(&ways), o, &areas, bytes)?;
                table(&series);
                all.extend(series);
            }
            "recovery" => {
                let bytes = data::large(&areas.0 .0.join("large"), o.large)?;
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
