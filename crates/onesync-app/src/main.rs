//! OneSync desktop program: window, notification area icon and command line.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod platform;
mod splash;

use onesync_core::cli::{self, Options};
use onesync_core::config::DataDir;
use onesync_core::engine::{Engine, Event};
use onesync_core::i18n;
use onesync_core::model::LogLevel;
use onesync_core::schedule::{run_exit_jobs, Scheduler};
use onesync_core::session::Goal;
use onesync_core::text;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalSize, RunEvent, Webview, WebviewWindow, WindowEvent};
use tauri_plugin_notification::NotificationExt;

/// The developer, who is named in `Cargo.toml`.
pub const COMPANY: &str = env!("CARGO_PKG_AUTHORS");

struct Running {
    scheduler: Mutex<Option<Scheduler>>,
    light: bool,
    closing: AtomicBool,
    /// 0 success, 1 a job had problems, 2 wrong command line. For scripts that use `-e`.
    exit_code: AtomicI32,
}

/// Whether the window can be shown already, and whether somebody wants to see it.
static READY: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicBool = AtomicBool::new(false);

/// Bring the window to the front. While OneSync is still starting, this happens once it is ready.
fn show(app: &AppHandle) {
    WANTED.store(true, Ordering::SeqCst);
    if !READY.load(Ordering::SeqCst) {
        return;
    }
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    splash::close();
}

/// The window is ready as soon as its page is, or after ten seconds, so that a problem with the
/// page is not hidden. The splash screen stays until then, and long enough to be seen.
fn wait_for_page(app: &AppHandle, page: Receiver<()>) {
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = page.recv_timeout(Duration::from_secs(10));
        if let Some(opened) = splash::opened() {
            std::thread::sleep(splash::SHOWN_FOR.saturating_sub(opened.elapsed()));
        }
        READY.store(true, Ordering::SeqCst);
        if WANTED.load(Ordering::SeqCst) {
            show(&app);
        }
    });
}

/// The main window, if it starts maximized. The copy for automated tests does not.
fn maximized_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.config().app.windows.first().filter(|w| w.maximized)?;
    app.get_webview_window("main")
}

/// Keeps the size and position that the window has when it is not maximized.
fn place_file(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join(".window-state.json"))
}

fn last_place(app: &AppHandle) -> Option<[i32; 4]> {
    serde_json::from_slice(&std::fs::read(place_file(app)?).ok()?).ok()
}

/// Before the window is shown: maximize it, whatever it was like at the last exit. This happens
/// once. If the user restores the window, it stays that way, also after it has been hidden.
fn maximize_at_start(app: &AppHandle) {
    let Some(w) = maximized_window(app) else { return };
    if let Some(p) = last_place(app) {
        platform::set_window_place(&w, p);
    }
    let _ = w.maximize();
    // The page gets the new size only when the window is shown, and would then jump.
    if let Some((width, height)) = platform::maximized_size(&w) {
        let page: &Webview = w.as_ref();
        let _ = page.set_size(PhysicalSize::new(width, height));
    }
}

fn remember_place(app: &AppHandle) {
    let place = maximized_window(app).and_then(|w| platform::window_place(&w));
    if let (Some(p), Some(file)) = (place, place_file(app)) {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, serde_json::json!(p).to_string());
    }
}

/// End the program in the background: jobs set to run at exit come first.
pub fn shut_down(app: &AppHandle) {
    let run = app.state::<Running>();
    if run.closing.swap(true, Ordering::SeqCst) {
        return;
    }
    let light = run.light;
    let app = app.clone();
    std::thread::spawn(move || {
        let eng = app.state::<Arc<Engine>>().inner().clone();
        let scheduler = app.state::<Running>().scheduler.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(scheduler);
        eng.stop_all();
        while eng.any_active() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !light {
            run_exit_jobs(&eng);
        }
        app.exit(app.state::<Running>().exit_code.load(Ordering::SeqCst));
    });
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        let _ = platform::register_notifications(&app.config().identifier);
    });
    let _ = app.notification().builder().title(title).body(body).show();
}

fn on_event(app: &AppHandle, e: Event) {
    let _ = app.emit("engine", &e);
    let Some(eng) = app.try_state::<Arc<Engine>>() else { return };
    let note = |title: &str, body: &str| notify(app, title, body);
    match e {
        Event::Profile => follow_language(app, &eng),
        Event::Finished { name, automatic: true, success, summary, .. } => {
            let s = eng.profile().settings;
            if success && s.notify_success {
                note(&name, &text!("run.success").to_string());
            } else if !success && s.notify_failure {
                note(&name, &summary.to_string());
            }
        }
        Event::Attention { name, .. } if eng.profile().settings.notify_failure => {
            // The window itself shows the question.
            let watching = app.get_webview_window("main").is_some_and(|w| w.is_focused().unwrap_or(false));
            if !watching {
                note(&name, &text!("notification.decision").to_string());
            }
        }
        _ => {}
    }
}

/// Carry out command line options, at launch or passed on by a second instance.
fn apply(app: &AppHandle, eng: &Arc<Engine>, o: &Options) -> onesync_core::Result<()> {
    for x in &o.other {
        eng.log.add(LogLevel::Warning, text!("cli.unknown_option", option = x.as_str()));
    }
    if o.pause {
        eng.pause_all(true);
    }
    if o.resume {
        eng.pause_all(false);
    }
    if let Some(d) = &o.log_dir {
        eng.log.set_path(d.join("onesync.log"));
    }
    if let Some(c) = &o.current {
        if let Some(j) = eng.find_jobs(std::slice::from_ref(c))?.first() {
            ask_page(app, |r| r.job = Some(j.id.clone()));
        }
    }
    let exit = o.exit || o.exit_on_success;
    // Without a visible window there is nobody to ask.
    let automatic = exit || o.minimized;
    let mut runs = Vec::new();
    for j in o.jobs_to_analyze(eng)? {
        runs.push(eng.start(&j.id, Goal::Analyze, automatic)?);
    }
    for j in o.jobs_to_synchronize(eng)? {
        runs.push(eng.start(&j.id, Goal::Synchronize, automatic)?);
    }
    if exit {
        let (app, always) = (app.clone(), o.exit);
        std::thread::spawn(move || {
            // Counting waits for every job, also after one has failed.
            let failed = runs.into_iter().map(|r| r.join().unwrap_or(false)).filter(|ok| !ok).count();
            if failed == 0 || always {
                app.state::<Running>().exit_code.store((failed > 0) as i32, Ordering::SeqCst);
                shut_down(&app);
            } else {
                show(&app);
            }
        });
    }
    Ok(())
}

/// Separate `--folder <path>`, which the Explorer context menu passes, from other options.
fn split_folder(mut args: Vec<String>) -> (Option<String>, Vec<String>) {
    match args.iter().position(|a| a == "--folder") {
        Some(i) if i + 1 < args.len() => {
            let folder = args.remove(i + 1);
            args.remove(i);
            (Some(folder), args)
        }
        _ => (None, args),
    }
}

/// What the command line or the Explorer menu wants the page to open.
#[derive(Default, serde::Serialize)]
struct Request {
    job: Option<String>,
    /// For a new job.
    folder: Option<String>,
}

struct Page {
    request: Mutex<Request>,
    ready: Sender<()>,
}

/// Works at any time: if the page is still loading, it takes the request once it is ready.
fn ask_page(app: &AppHandle, change: impl FnOnce(&mut Request)) {
    change(&mut app.state::<Page>().request.lock().unwrap_or_else(|e| e.into_inner()));
    let _ = app.emit("request", ());
}

/// Called by the page when it is ready, and after every "request".
#[tauri::command]
fn take_request(page: tauri::State<Page>) -> Request {
    let _ = page.ready.send(());
    std::mem::take(&mut page.request.lock().unwrap_or_else(|e| e.into_inner()))
}

fn second_instance(app: &AppHandle, args: Vec<String>) {
    let eng = app.state::<Arc<Engine>>().inner().clone();
    let (folder, args) = split_folder(args);
    if let Some(f) = folder {
        show(app);
        ask_page(app, |r| r.folder = Some(f));
        return;
    }
    let result = cli::parse(args).and_then(|o| {
        if !o.minimized && !o.exit && !o.exit_on_success {
            show(app);
        }
        // `-e` from another process must not end this one.
        apply(app, &eng, &Options { exit: false, exit_on_success: false, ..o })
    });
    if let Err(e) = result {
        eng.log.add(LogLevel::Error, text!("cli.mistake", error = e));
    }
}

fn main() {
    let (folder, args) = split_folder(std::env::args().skip(1).collect());
    static APP: OnceLock<AppHandle> = OnceLock::new();
    i18n::set_language(&DataDir::language(None));
    let opened = cli::parse(args).and_then(|o| {
        i18n::set_language(&DataDir::language(o.data_dir.clone()));
        let dir = DataDir::locate(o.data_dir.clone())?;
        let sink = Box::new(|e| {
            if let Some(app) = APP.get() {
                on_event(app, e);
            }
        });
        Ok((Engine::open(dir, false, sink)?, o))
    });
    let (eng, options) = match opened {
        Ok(x) => x,
        Err(e) => {
            platform::fatal(&e.to_string());
            std::process::exit(2);
        }
    };

    let mut builder = tauri::Builder::default();
    // A separate settings folder makes a separate program.
    if options.data_dir.is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
            second_instance(app, args.into_iter().skip(1).collect());
        }));
    }
    let managed = eng.clone();
    let hidden = options.minimized;
    let (ready, page) = channel();
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(managed)
        .manage(Page { request: Mutex::new(Request { folder, ..Default::default() }), ready })
        .invoke_handler(tauri::generate_handler![
            take_request,
            commands::info,
            commands::get_profile,
            commands::language,
            commands::describe_filters,
            commands::try_filters,
            commands::save_settings,
            commands::new_job,
            commands::save_job,
            commands::remove_job,
            commands::duplicate_job,
            commands::reorder_jobs,
            commands::save_groups,
            commands::start,
            commands::start_many,
            commands::stop,
            commands::stop_all,
            commands::pause,
            commands::pause_all,
            commands::answer,
            commands::status_all,
            commands::overview,
            commands::page,
            commands::view_items,
            commands::choose,
            commands::never_sync,
            commands::log_since,
            commands::clear_log,
            commands::statistics,
            commands::history,
            commands::drives,
            commands::test_location,
            commands::host_key,
            commands::reveal,
            commands::open_log,
            commands::open_help,
            commands::export,
            commands::import,
            commands::task_exists,
            commands::set_task,
            commands::open_task_scheduler,
            commands::hide_window,
            commands::color_window,
            commands::exit_app,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let _ = APP.set(handle.clone());
            eng.log.add(LogLevel::Brief, text!("log.started"));
            app.manage(Running {
                scheduler: Mutex::new(Some(Scheduler::start(eng.clone(), options.light))),
                light: options.light,
                closing: AtomicBool::new(false),
                exit_code: AtomicI32::new(0),
            });
            build_tray(&handle)?;
            maximize_at_start(&handle);
            follow_language(&handle, &eng);
            // Keep the entries valid when the program has been moved or installed again.
            let wanted = eng.profile().settings;
            if wanted.start_at_logon {
                let _ = platform::set_autostart(true);
            }
            if wanted.explorer_menu {
                let _ = platform::set_explorer_menu(true);
            }
            if !hidden {
                show(&handle);
            }
            wait_for_page(&handle, page);
            if let Err(e) = apply(&handle, &eng, &options) {
                eng.log.add(LogLevel::Error, text!("cli.mistake", error = e));
                if options.exit {
                    handle.state::<Running>().exit_code.store(2, Ordering::SeqCst);
                    shut_down(&handle);
                }
            }
            Ok(())
        })
        .on_window_event(|w, e| {
            if let WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let app = w.app_handle();
                if app.state::<Arc<Engine>>().profile().settings.close_to_tray {
                    let _ = w.hide();
                    static TOLD: AtomicBool = AtomicBool::new(false);
                    if !TOLD.swap(true, Ordering::Relaxed) {
                        notify(app, "OneSync", &text!("notification.still_running").to_string());
                    }
                } else {
                    // The interface asks for confirmation while jobs are running.
                    let _ = app.emit("exit-requested", ());
                }
            }
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| {
            platform::fatal(&text!("error.no_window", error = e.to_string()).to_string());
            std::process::exit(2);
        });
    // From here on, this is the only OneSync that is running. Without WebView2, a message follows
    // that must not be covered. The window of the copy for automated tests is there at once.
    let waits = app.config().app.windows.first().is_some_and(|w| !w.visible);
    if !hidden && waits && tauri::webview_version().is_ok() {
        splash::open(last_place(app.handle()));
    }
    app.run(|app, e| {
        if let RunEvent::Exit = e {
            remember_place(app);
        }
    });
}

/// Everything outside the window that has words, after a change of the language.
fn follow_language(app: &AppHandle, eng: &Engine) {
    static SHOWN: Mutex<String> = Mutex::new(String::new());
    let now = i18n::current().code.clone();
    let before = std::mem::replace(&mut *SHOWN.lock().unwrap_or_else(|e| e.into_inner()), now.clone());
    if before == now || before.is_empty() {
        return;
    }
    if let (Some(tray), Ok(menu)) = (app.tray_by_id("main"), tray_menu(app)) {
        let _ = tray.set_menu(Some(menu));
    }
    if eng.profile().settings.explorer_menu {
        let _ = platform::set_explorer_menu(true);
    }
}

fn tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let item = |id: &str, text: i18n::Text| MenuItem::with_id(app, id, text.to_string(), true, None::<&str>);
    Menu::with_items(
        app,
        &[
            &item("show", text!("tray.show"))?,
            &PredefinedMenuItem::separator(app)?,
            &item("sync", text!("menu.sync_all"))?,
            &item("stop", text!("menu.stop_all"))?,
            &item("pause", text!("menu.pause_all"))?,
            &item("resume", text!("menu.resume_all"))?,
            &PredefinedMenuItem::separator(app)?,
            &item("exit", text!("menu.exit"))?,
        ],
    )
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("OneSync")
        .menu(&tray_menu(app)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| {
            let eng = app.state::<Arc<Engine>>().inner().clone();
            match e.id.as_ref() {
                "show" => show(app),
                "sync" => {
                    for j in eng.profile().jobs {
                        if let Err(e) = eng.start(&j.id, Goal::Synchronize, true) {
                            eng.log.job(LogLevel::Warning, &j.name, e);
                        }
                    }
                }
                "stop" => eng.stop_all(),
                "pause" => eng.pause_all(true),
                "resume" => eng.pause_all(false),
                "exit" if eng.any_active() => {
                    show(app);
                    let _ = app.emit("exit-requested", ());
                }
                "exit" => shut_down(app),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}
