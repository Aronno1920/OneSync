//! Functions the user interface can call.

use crate::platform;
use onesync_core::activation;
use onesync_core::background;
use onesync_core::config::Export;
use onesync_core::db::{RunRecord, Totals};
use onesync_core::edition::{Edition, DAYS};
use onesync_core::filter::{self, Trial};
use onesync_core::i18n::{self, Text};
use onesync_core::engine::{Engine, NeverSync, Overview, Page, ViewKey};
use onesync_core::log::Line;
use onesync_core::model::{new_id, AppSettings, Filter, Group, Job, Location, LogLevel, Profile};
use onesync_core::plan::Action;
use onesync_core::service;
use onesync_core::session::{Choice, Goal};
use onesync_core::storage::{self, local::Drive, Kind};
use onesync_core::{text, Error};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, State};

type Eng<'a> = State<'a, Arc<Engine>>;
type Reply<T> = Result<T, String>;

/// Stands for a stored password that the interface never gets to see.
const KEEP: &str = "\u{1}unchanged";

/// Errors reach the interface in the current language.
fn told(e: Error) -> String {
    e.to_string()
}

fn job_gone() -> String {
    text!("error.job_gone").to_string()
}

fn mask(job: &mut Job) {
    for s in job.roots.iter_mut().flat_map(|r| r.location.secrets_mut()) {
        if !s.is_empty() {
            *s = KEEP.into();
        }
    }
}

/// Put stored passwords back where the interface returned the placeholder.
fn unmask(eng: &Engine, id: &str, location: &mut Location, job: &str) {
    let stored = eng.job(job).and_then(|j| j.roots.into_iter().find(|r| r.id == id));
    let mut old = stored.map(|r| r.location);
    let old: Vec<String> = old.iter_mut().flat_map(|l| l.secrets_mut()).map(|s| s.clone()).collect();
    for (i, s) in location.secrets_mut().into_iter().enumerate() {
        if s == KEEP {
            *s = old.get(i).cloned().unwrap_or_default();
        }
    }
}

fn edition(eng: &Engine) -> (bool, u32) {
    match eng.edition() {
        Edition::Pro => (true, 0),
        Edition::Free { days_left } => (false, days_left),
    }
}

#[derive(Serialize)]
pub struct Info {
    version: &'static str,
    company: &'static str,
    data_dir: String,
    log_file: String,
    paused: bool,
    windows: bool,
    pro: bool,
    /// Of the free edition. 0 when its time is over.
    days_left: u32,
}

#[tauri::command]
pub fn info(eng: Eng) -> Info {
    let (pro, days_left) = edition(&eng);
    Info {
        version: env!("CARGO_PKG_VERSION"),
        company: crate::COMPANY,
        data_dir: eng.dir.0.display().to_string(),
        log_file: eng.log.path().display().to_string(),
        paused: eng.is_paused(),
        windows: cfg!(windows),
        pro,
        days_left,
    }
}

#[derive(Serialize)]
pub struct Activation {
    hardware_id: &'static str,
    active: bool,
    days_left: u32,
    /// How many there are altogether.
    days: u32,
}

#[tauri::command(async)]
pub fn activation(eng: Eng) -> Activation {
    let (active, days_left) = edition(&eng);
    Activation { hardware_id: activation::hardware_id(), active, days_left, days: DAYS }
}

#[tauri::command(async)]
pub fn activate(eng: Eng, key: String) -> Reply<()> {
    activation::activate(&eng.dir, &key).map_err(told)?;
    eng.log.add(LogLevel::Brief, text!("activation.active"));
    Ok(())
}

#[derive(Serialize)]
pub struct Language {
    /// The language in use, whatever the setting is called.
    code: String,
    /// Texts, or plural forms, by key.
    entries: HashMap<String, serde_json::Value>,
    /// Its texts are written from right to left.
    right_to_left: bool,
    /// Code, own name and English name of every language in the program.
    available: Vec<(&'static str, &'static str, &'static str)>,
}

#[tauri::command]
pub fn language() -> Language {
    let c = i18n::current();
    Language {
        code: c.code.clone(),
        entries: c.entries().into_iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        right_to_left: c.right_to_left,
        available: i18n::languages(),
    }
}

#[derive(Serialize)]
pub struct FilterInfo {
    effect: Text,
    problem: Option<Text>,
}

/// What filters do, in words, and what is wrong with them.
#[tauri::command]
pub fn describe_filters(filters: Vec<Filter>, including: bool) -> Vec<FilterInfo> {
    filters
        .iter()
        .map(|f| FilterInfo { effect: filter::describe(f, including), problem: filter::problem(f) })
        .collect()
}

/// What happens to a path with these filters, which need not be saved yet.
#[tauri::command]
pub fn try_filters(
    include: Vec<Filter>,
    exclude: Vec<Filter>,
    folders: Vec<String>,
    path: String,
    folder: bool,
) -> Reply<Trial> {
    let kind = if folder { Kind::Folder } else { Kind::File };
    filter::try_path(&include, &exclude, &folders, &path, kind).map_err(told)
}

#[tauri::command]
pub fn get_profile(eng: Eng) -> Profile {
    let mut p = eng.profile();
    p.jobs.iter_mut().for_each(mask);
    p
}

#[tauri::command(async)]
pub fn save_settings(eng: Eng, settings: AppSettings) -> Reply<()> {
    let old = eng.profile().settings;
    if settings.start_at_logon != old.start_at_logon {
        platform::set_autostart(settings.start_at_logon)?;
    }
    if settings.explorer_menu != old.explorer_menu {
        platform::set_explorer_menu(settings.explorer_menu)?;
    }
    eng.update(|p| {
        p.settings = settings;
        Ok(())
    })
    .map_err(told)
}

/// A job with default settings that has not been saved yet.
#[tauri::command]
pub fn new_job(eng: Eng, folder: Option<String>) -> Job {
    let mut j = Job { name: eng.free_name(&text!("job.new_name").to_string()), ..Default::default() };
    if let Some(path) = folder {
        j.roots[0].location = Location::Folder { path, login: String::new(), password: String::new() };
    }
    j
}

#[tauri::command(async)]
pub fn save_job(eng: Eng, mut job: Job) -> Reply<()> {
    let id = job.id.clone();
    for r in &mut job.roots {
        if r.id.is_empty() {
            r.id = new_id();
        }
        unmask(&eng, &r.id, &mut r.location, &id);
    }
    eng.save_job(job).map_err(told)
}

#[tauri::command(async)]
pub fn remove_job(eng: Eng, job: String) -> Reply<()> {
    eng.remove_job(&job).map_err(told)
}

#[tauri::command(async)]
pub fn duplicate_job(eng: Eng, job: String) -> Reply<String> {
    let mut copy = eng.job(&job).ok_or_else(job_gone)?.duplicate();
    copy.name = eng.free_name(&copy.name);
    // Two jobs starting at the same moment on the same folders would only disturb each other.
    copy.automation = Default::default();
    let id = copy.id.clone();
    eng.save_job(copy).map_err(told)?;
    Ok(id)
}

#[tauri::command(async)]
pub fn reorder_jobs(eng: Eng, ids: Vec<String>) -> Reply<()> {
    eng.update(|p| {
        p.jobs.sort_by_key(|j| ids.iter().position(|i| *i == j.id).unwrap_or(usize::MAX));
        Ok(())
    })
    .map_err(told)
}

#[tauri::command(async)]
pub fn save_groups(eng: Eng, mut groups: Vec<Group>) -> Reply<()> {
    for g in &mut groups {
        if g.id.is_empty() {
            g.id = new_id();
        }
    }
    eng.update(|p| {
        p.groups = groups;
        Ok(())
    })
    .map_err(told)
}

// ---------------------------------------------------------------- running

fn goal(sync: bool) -> Goal {
    if sync {
        Goal::Synchronize
    } else {
        Goal::Analyze
    }
}

#[tauri::command(async)]
pub fn start(eng: Eng, job: String, sync: bool) -> Reply<()> {
    eng.start(&job, goal(sync), false).map(|_| ()).map_err(told)
}

/// Read the files of a job and compare their contents.
#[tauri::command(async)]
pub fn check(eng: Eng, job: String) -> Reply<()> {
    eng.start(&job, Goal::Check, false).map(|_| ()).map_err(told)
}

/// Start several jobs. Returns what kept some of them from starting.
#[tauri::command(async)]
pub fn start_many(eng: Eng, jobs: Vec<String>, sync: bool) -> Vec<String> {
    jobs.iter()
        .filter_map(|id| {
            let name = eng.job(id).map(|j| j.name).unwrap_or_default();
            eng.start(id, goal(sync), false).err().map(|e| text!("log.job", job = name, text = e).to_string())
        })
        .collect()
}

#[tauri::command(async)]
pub fn stop(eng: Eng, job: String) -> Reply<()> {
    background::stop(&eng, &job).map_err(told)
}

#[tauri::command(async)]
pub fn stop_all(eng: Eng) -> Reply<()> {
    background::stop_all(&eng).map_err(told)
}

#[tauri::command(async)]
pub fn pause(eng: Eng, job: String, on: bool) -> Reply<()> {
    background::pause(&eng, &job, on).map_err(told)
}

#[tauri::command(async)]
pub fn pause_all(eng: Eng, on: bool) {
    eng.pause_all(on)
}

#[tauri::command(async)]
pub fn answer(eng: Eng, job: String, message: u64, choice: Choice, for_all: bool) -> Reply<()> {
    eng.answer(&job, message, choice, for_all).map_err(told)
}

// ---------------------------------------------------------------- views

#[tauri::command(async)]
pub fn status_all(eng: Eng) -> Vec<serde_json::Value> {
    background::status_all(&eng)
}

#[tauri::command(async)]
pub fn overview(eng: Eng, job: String) -> Overview {
    eng.overview(&job)
}

#[tauri::command(async)]
pub fn page(eng: Eng, job: String, view: ViewKey, offset: usize, limit: usize) -> Page {
    eng.page(&job, &view, offset, limit)
}

/// Item indices of a whole view, for selecting everything or a range.
#[tauri::command(async)]
pub fn view_items(eng: Eng, job: String, view: ViewKey) -> Vec<u32> {
    eng.view(&job, &view).1.to_vec()
}

#[tauri::command(async)]
pub fn choose(eng: Eng, job: String, items: Vec<usize>, action: Action) -> Reply<usize> {
    eng.choose(&job, &items, action).map_err(told)
}

#[tauri::command(async)]
pub fn never_sync(eng: Eng, job: String, item: usize, what: NeverSync) -> Reply<String> {
    eng.never_sync(&job, item, what).map(|f| f.pattern).map_err(told)
}

/// New lines for the window, not more than it shows.
#[tauri::command]
pub fn log_since(eng: Eng, after: u64) -> Vec<Line> {
    let mut lines = eng.log.since(after);
    let too_many = lines.len().saturating_sub(eng.profile().settings.log_items);
    lines.split_off(too_many)
}

#[tauri::command]
pub fn clear_log(eng: Eng) {
    eng.log.clear();
}

#[tauri::command(async)]
pub fn statistics(eng: Eng) -> Reply<Vec<(Text, Totals)>> {
    eng.statistics().map_err(told)
}

#[tauri::command(async)]
pub fn history(eng: Eng, job: Option<String>) -> Reply<Vec<RunRecord>> {
    eng.history(job.as_deref()).map_err(told)
}

// ---------------------------------------------------------------- places

#[tauri::command(async)]
pub fn drives() -> Vec<Drive> {
    storage::local::drives()
}

/// Connect to a folder that is being configured.
#[tauri::command(async)]
pub fn test_location(eng: Eng, job: String, root: String, mut location: Location) -> Reply<String> {
    unmask(&eng, &root, &mut location, &job);
    let (st, _) = storage::open(&location, chrono::Local::now()).map_err(told)?;
    if st.root_exists().map_err(told)? {
        let n = st.list("").map_err(told)?.len();
        Ok(text!("folder.test.found", n = n).to_string())
    } else {
        Ok(text!("folder.test.new").to_string())
    }
}

/// Fingerprint that a server with SSH shows, for people to compare.
#[tauri::command(async)]
pub fn host_key(host: String, port: u16) -> Reply<String> {
    storage::sftp::host_key(&host, port).map_err(told)
}

/// Show a root folder, or one item in it, in the file manager.
#[tauri::command(async)]
pub fn reveal(eng: Eng, job: String, root: usize, item: Option<usize>) -> Reply<()> {
    let location = eng
        .job(&job)
        .and_then(|j| j.roots.get(root).map(|r| r.location.clone()))
        .ok_or_else(job_gone)?;
    if !matches!(location, Location::Folder { .. } | Location::Removable { .. }) {
        return Err(text!("error.cannot_open_place").to_string());
    }
    let (st, _) = storage::open(&location, chrono::Local::now()).map_err(told)?;
    let rel = item.and_then(|n| {
        let s = eng.session(&job);
        let guard = s.prepared.read();
        guard.as_ref()?.plan.items.get(n)?.sides.get(root)?.rel.clone()
    });
    let mut path = PathBuf::from(st.display());
    let select = rel.is_some();
    if let Some(rel) = rel {
        path.extend(rel.split('/'));
    }
    if !path.exists() {
        return Err(text!("error.not_found", what = path.display().to_string()).to_string());
    }
    platform::reveal(&path, select)
}

/// All stored messages, as a text of their own.
#[tauri::command(async)]
pub fn open_log(eng: Eng) -> Reply<()> {
    let text = std::env::temp_dir().join("OneSync event log.txt");
    if !eng.log.export(&text).map_err(told)? {
        return Err(text!("error.no_log").to_string());
    }
    platform::edit_text(&text)
}

#[tauri::command(async)]
pub fn open_help(app: AppHandle) -> Reply<()> {
    use tauri::Manager;
    let places = [
        app.path().resource_dir().ok().map(|d| d.join("user-guide.html")),
        // Running from the source folder.
        #[cfg(debug_assertions)]
        Some(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/user-guide.html"))),
    ];
    let p = places.into_iter().flatten().find(|p| p.exists()).ok_or_else(|| text!("error.no_guide").to_string())?;
    platform::open_document(&p)
}

// ---------------------------------------------------------------- files

#[tauri::command(async)]
pub fn export(eng: Eng, what: String, job: Option<String>, path: String) -> Reply<()> {
    let p = eng.profile();
    let export = match what.as_str() {
        "application" => Export::Application { settings: p.settings },
        "profile" => Export::Profile { profile: p },
        _ => {
            let j = job.and_then(|id| eng.job(&id)).ok_or_else(job_gone)?;
            Export::Job { job: Box::new(j) }
        }
    };
    export.write(Path::new(&path)).map_err(told)
}

#[tauri::command(async)]
pub fn import(eng: Eng, path: String, replace_job: Option<String>) -> Reply<()> {
    eng.import(Path::new(&path), replace_job.as_deref()).map_err(told)
}

// ---------------------------------------------------------------- Windows Task Scheduler

#[tauri::command(async)]
pub fn task_exists(job: String) -> bool {
    platform::task_exists(&job)
}

#[tauri::command(async)]
pub fn set_task(eng: Eng, job: String, on: bool) -> Reply<()> {
    if on {
        let j = eng.job(&job).ok_or_else(|| text!("error.save_first").to_string())?;
        platform::create_task(&j, &eng.dir.0)
    } else {
        platform::delete_task(&job)
    }
}

#[tauri::command(async)]
pub fn open_task_scheduler() -> Reply<()> {
    platform::open_task_scheduler()
}

// ---------------------------------------------------------------- Windows service

#[derive(Serialize)]
pub struct Service {
    /// `missing`, a state of the service, or `other` if it is not for this program and folder.
    state: serde_json::Value,
    account: String,
    folder: String,
}

/// `None` if this system has no such services.
#[tauri::command(async)]
pub fn service_state(eng: Eng) -> Reply<Option<Service>> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let Some(s) = service::installed().map_err(told)? else {
        return Ok(Some(Service { state: "missing".into(), account: String::new(), folder: String::new() }));
    };
    let other = s.is_other(&platform::console_program()?, Some(&eng.dir));
    let state = if other { "other".into() } else { serde_json::to_value(s.state).unwrap_or_default() };
    Ok(Some(Service { state, account: s.account, folder: s.folder.display().to_string() }))
}

/// `install`, `remove`, `start` or `stop`. Windows asks for administrator rights. The program that
/// gets them tells the user itself what went wrong.
#[tauri::command(async)]
pub fn change_service(eng: Eng, action: String) -> Reply<()> {
    platform::change_service(&action, &eng.dir.0)
}

#[tauri::command]
pub fn hide_window(window: tauri::Window) {
    let _ = window.hide();
}

/// The color of the page, for the moments in which the page itself has not been drawn yet.
#[tauri::command]
pub fn color_window(window: tauri::WebviewWindow, rgb: [u8; 3]) {
    let [r, g, b] = rgb;
    let _ = window.set_background_color(Some(tauri::window::Color(r, g, b, 255)));
}

#[tauri::command]
pub fn exit_app(app: AppHandle, eng: Eng, force: bool) -> bool {
    if eng.any_active() && !force {
        return false;
    }
    crate::shut_down(&app);
    true
}
