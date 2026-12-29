//! `--service`: set up the Windows service, control it, and be it.
//!
//! The window calls this program with administrator rights and `--ask` for the same. Nobody sees
//! the console then, so it uses windows instead.

use onesync_core::background::{self, Worker};
use onesync_core::config::DataDir;
use onesync_core::engine::Engine;
use onesync_core::log::Logger;
use onesync_core::model::{AppSettings, LogLevel};
use onesync_core::service::{self, Installed, Password};
use onesync_core::{text, Error, Result};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_LOGON_FAILURE};
use windows_sys::Win32::Security::Credentials::*;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE};
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SETFOREGROUND};

const ACTIONS: &str = "install, remove, start, stop, status";

/// Exit code if the user has changed their mind.
const CANCELLED: i32 = 1;

/// `options` are those that the program does not know in general.
pub fn command(options: &[String], data_dir: Option<PathBuf>) -> i32 {
    let ask = options.iter().any(|o| o == "--ask");
    match carry_out(options, data_dir, ask) {
        Ok(true) => 0,
        Ok(false) => CANCELLED,
        Err(e) if ask => {
            let (text, title) = (wide(&e.to_string()), wide("OneSync"));
            // SAFETY: the strings are null-terminated.
            unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_ICONERROR | MB_SETFOREGROUND) };
            2
        }
        Err(e) => {
            eprintln!("onesync-cli: {e}");
            2
        }
    }
}

fn carry_out(options: &[String], data_dir: Option<PathBuf>, ask: bool) -> Result<bool> {
    let (mut action, mut account) = (None, None);
    let mut rest = options.iter();
    while let Some(o) = rest.next() {
        match o.as_str() {
            "--service" => action = rest.next().map(String::as_str),
            "--account" => match rest.next().filter(|a| !a.starts_with('-')) {
                Some(a) => account = Some(a.clone()),
                None => return Err(Error::other(text!("log.item", path = "--account", text = text!("cli.option.account")))),
            },
            "--ask" => {}
            x => return Err(Error::other(text!("cli.see_help", option = x))),
        }
    }
    match action {
        Some("run") => return service::run(move |stopped, ready| work(data_dir, stopped, ready)).map(|()| true),
        Some("install") => {
            let dir = DataDir::locate(data_dir)?;
            // A service begins in a folder of Windows.
            let dir = DataDir(std::path::absolute(&dir.0).unwrap_or(dir.0));
            if !install(&dir, account, ask)? {
                return Ok(false);
            }
        }
        Some("remove") => {
            ours()?;
            service::remove()?;
        }
        Some("start") => {
            ours()?;
            service::start()?;
        }
        Some("stop") => {
            ours()?;
            service::stop()?;
        }
        Some("status") => {}
        _ => return Err(Error::other(text!("cli.needs_action", option = "--service", actions = ACTIONS))),
    }
    let now = service::installed()?;
    println!("{}", describe(now.as_ref()));
    Ok(now.is_some() || action == Some("remove"))
}

fn describe(s: Option<&Installed>) -> String {
    let Some(s) = s else { return text!("service.state.missing").to_string() };
    let state = match s.state {
        service::State::Stopped => text!("service.state.stopped"),
        service::State::Starting => text!("service.state.starting"),
        service::State::Running => text!("service.state.running", account = s.account.as_str()),
        service::State::Stopping => text!("service.state.stopping"),
    };
    format!("{state}\n{}", s.folder.display())
}

fn program() -> Result<PathBuf> {
    std::env::current_exe().map_err(|e| Error::io(e, "onesync-cli"))
}

/// The service, if it is there and belongs to this copy of OneSync.
fn ours() -> Result<Installed> {
    let s = service::installed()?.ok_or_else(|| Error::other(text!("service.state.missing")))?;
    if s.is_other(&program()?, None) { Err(other(&s)) } else { Ok(s) }
}

fn other(s: &Installed) -> Error {
    Error::other(text!("service.state.other", folder = s.folder.display().to_string()))
}

fn install(dir: &DataDir, account: Option<String>, ask: bool) -> Result<bool> {
    // Before anybody enters a password for nothing.
    service::check_rights()?;
    let program = program()?;
    if let Some(s) = service::installed()?.filter(|s| s.is_other(&program, Some(dir))) {
        return Err(other(&s));
    }
    let account = service::full_name(&account.map_or_else(service::current_account, Ok)?)?;
    let mut password = None;
    let mut mistake = 0;
    while password.is_none() && service::needs_password(&account) {
        let given = if ask { ask_in_window(&account, mistake)? } else { ask_in_console(&account)? };
        let Some(given) = given else { return Ok(false) };
        match service::check_password(&account, &given) {
            Ok(()) => password = Some(given),
            Err(ERROR_LOGON_FAILURE) if ask => mistake = ERROR_LOGON_FAILURE,
            Err(ERROR_LOGON_FAILURE) => return Err(Error::other(text!("error.service_password", account = account.as_str()))),
            Err(e) => return Err(Error::io(std::io::Error::from_raw_os_error(e as i32), &account)),
        }
    }
    let was_there = service::installed()?.is_some();
    if was_there {
        // So that it uses what is set now.
        service::stop()?;
    }
    service::install(&program, dir, &account, password.as_ref())?;
    service::start().inspect_err(|_| {
        if !was_there {
            // One that does not work would only be in the way.
            let _ = service::remove();
        }
    })?;
    Ok(true)
}

/// The service itself, called by Windows. `ready` says that it has begun.
fn work(data_dir: Option<PathBuf>, stopped: &Receiver<()>, ready: fn()) -> Result<()> {
    let dir = DataDir::locate(data_dir)?;
    let eng = Engine::open(dir.clone(), true, Box::new(|_| {})).inspect_err(|e| {
        // Nobody sees it in any other way.
        Logger::new(dir.log(), &AppSettings::default()).add(LogLevel::Error, e);
    })?;
    eng.respect_edition();
    let mut worker = Worker::start(eng.clone(), false).inspect_err(|e| {
        eng.log.add(LogLevel::Error, e);
        eng.log.flush();
    })?;
    ready();
    eng.log.add(LogLevel::Brief, text!("log.service_started"));
    while stopped.recv_timeout(background::TICK) == Err(RecvTimeoutError::Timeout) {
        worker.tick();
    }
    eng.log.add(LogLevel::Brief, text!("log.service_stopped"));
    Ok(())
}

// ---------------------------------------------------------------- the password

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Read it from the console without showing it. Nothing means that the user has changed their mind.
fn ask_in_console(account: &str) -> Result<Option<Password>> {
    use std::io::Write;
    print!("{}\n{}: ", text!("service.password", account = account), text!("folder.secret"));
    let _ = std::io::stdout().flush();
    let (mut line, mut mode) = (String::new(), 0);
    // SAFETY: the handle belongs to this program, and `mode` can be changed.
    let read = unsafe {
        let console = GetStdHandle(STD_INPUT_HANDLE);
        let visible = GetConsoleMode(console, &mut mode) != 0;
        if visible {
            SetConsoleMode(console, mode & !ENABLE_ECHO_INPUT);
        }
        let read = std::io::stdin().read_line(&mut line);
        if visible {
            SetConsoleMode(console, mode);
        }
        read
    };
    println!();
    read.map_err(|e| Error::io(e, "onesync-cli"))?;
    let password = Password::new(line.trim_end_matches(['\r', '\n']));
    // SAFETY: zeros are valid text.
    unsafe { line.as_bytes_mut() }.fill(0);
    std::hint::black_box(&line);
    Ok((password.0.len() > 1).then_some(password))
}

/// The dialog that Windows has for that. `mistake` is why the last answer was not right.
fn ask_in_window(account: &str, mistake: u32) -> Result<Option<Password>> {
    let (title, about, user) = (wide("OneSync"), wide(&text!("service.password", account = account).to_string()), wide(account));
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: std::ptr::null_mut(),
        pszMessageText: about.as_ptr(),
        pszCaptionText: title.as_ptr(),
        hbmBanner: std::ptr::null_mut(),
    };
    let mut filled = [0u8; 2048];
    let mut filled_len = filled.len() as u32;
    let (mut package, mut answer, mut answer_len) = (0, std::ptr::null_mut(), 0);
    let mut password = Password(vec![0; 512]);
    // SAFETY: strings are null-terminated, all lengths are those of the buffers, and what Windows
    // has allocated is erased and released.
    unsafe {
        if CredPackAuthenticationBufferW(0, user.as_ptr(), wide("").as_ptr(), filled.as_mut_ptr(), &mut filled_len) == 0 {
            filled_len = 0;
        }
        let code = CredUIPromptForWindowsCredentialsW(
            &info,
            mistake,
            &mut package,
            filled.as_ptr() as _,
            filled_len,
            &mut answer,
            &mut answer_len,
            std::ptr::null_mut(),
            CREDUIWIN_GENERIC,
        );
        match code {
            0 => {}
            ERROR_CANCELLED => return Ok(None),
            e => return Err(Error::io(std::io::Error::from_raw_os_error(e as i32), account)),
        }
        // The name does not matter. The service gets the account that it is for.
        let (mut name, mut domain) = ([0u16; 514], [0u16; 514]);
        let (mut name_len, mut domain_len, mut len) = (name.len() as u32, domain.len() as u32, password.0.len() as u32);
        let ok = CredUnPackAuthenticationBufferW(
            0,
            answer,
            answer_len,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            password.0.as_mut_ptr(),
            &mut len,
        );
        let error = std::io::Error::last_os_error();
        std::ptr::write_bytes(answer as *mut u8, 0, answer_len as usize);
        CoTaskMemFree(answer);
        if ok == 0 {
            return Err(Error::io(error, account));
        }
    }
    Ok(Some(password))
}
