//! OneSync as a Windows service, which works without anyone being logged on.
//!
//! There is one per computer. It runs `onesync-cli --service run` with the account of the user and
//! the folder of the settings that it was set up for, so it has the same rights, passwords and
//! jobs as the window. What it does there is in `background`.
//!
//! Windows needs the password of the account for that. It is passed on to Windows and is neither
//! stored nor written anywhere by OneSync.

use crate::config::DataDir;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// The copy for automated tests has a service of its own.
pub const NAME: &str = if option_env!("ONESYNC_TEST_COPY").is_some() { "OneSyncTest" } else { "OneSync" };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Stopped,
    Starting,
    Running,
    Stopping,
}

/// The service as Windows knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installed {
    pub state: State,
    pub account: String,
    /// What it starts, and the folder of the settings.
    pub program: PathBuf,
    pub folder: PathBuf,
}

impl Installed {
    /// Whether it belongs to another copy of OneSync than `program`, or to other settings. If its
    /// program is gone, for example because a new version was installed in another folder, it
    /// belongs to nobody any more.
    pub fn is_other(&self, program: &Path, dir: Option<&DataDir>) -> bool {
        let unknown = self.program.as_os_str().is_empty();
        let ours = same(&self.program, program) && dir.is_none_or(|d| same(&self.folder, &d.0));
        unknown || !ours && self.program.is_file()
    }
}

fn same(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| p.display().to_string().trim_end_matches('\\').to_lowercase();
    plain(a) == plain(b)
}

/// The command line of the service.
fn command(program: &Path, dir: &DataDir) -> String {
    let folder = dir.0.display().to_string();
    // A backslash in front of the quotation mark would belong to that.
    let end = if folder.ends_with('\\') { "\\" } else { "" };
    format!("\"{}\" --service run --data-dir \"{folder}{end}\"", program.display())
}

/// Program and folder of such a command line.
fn parts(command: &str) -> Option<(PathBuf, PathBuf)> {
    let (program, rest) = command.strip_prefix('"')?.split_once('"')?;
    let folder = rest.split_once("--data-dir \"")?.1.strip_suffix('"')?;
    let folder = if folder.ends_with(r"\\") { &folder[..folder.len() - 1] } else { folder };
    Some((program.into(), folder.into()))
}

#[cfg(windows)]
pub use sys::*;

#[cfg(windows)]
mod sys {
    use super::*;
    use crate::error::{Error, Result};
    use crate::text;
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::Authentication::Identity::*;
    use windows_sys::Win32::Security::{
        IsWellKnownSid, LogonUserW, LookupAccountNameW, WinLocalServiceSid, WinLocalSystemSid, WinNetworkServiceSid, LOGON32_LOGON_NETWORK,
        LOGON32_PROVIDER_DEFAULT,
    };
    use windows_sys::Win32::Storage::FileSystem::{DELETE, SYNCHRONIZE};
    use windows_sys::Win32::System::Services::*;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

    /// How long Windows gets to start or stop it. Stopping ends the jobs that are running.
    const PATIENCE: Duration = Duration::from_secs(120);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn problem(code: u32) -> Error {
        match code {
            ERROR_ACCESS_DENIED => Error::other(text!("error.service_rights")),
            ERROR_SERVICE_DOES_NOT_EXIST => Error::other(text!("service.state.missing")),
            _ => Error::other(std::io::Error::from_raw_os_error(code as i32).to_string()),
        }
    }

    fn last() -> u32 {
        // SAFETY: no arguments.
        unsafe { GetLastError() }
    }

    fn check(ok: i32) -> Result<()> {
        if ok != 0 { Ok(()) } else { Err(problem(last())) }
    }

    /// Connection to the service manager or to a service.
    struct Handle(SC_HANDLE);

    impl Handle {
        fn new(h: SC_HANDLE) -> std::result::Result<Self, u32> {
            if h.is_null() { Err(last()) } else { Ok(Self(h)) }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: nobody else has it.
            unsafe { CloseServiceHandle(self.0) };
        }
    }

    // SAFETY, for all functions below: strings are null-terminated and live as long as the calls,
    // handles are open, and structures have the sizes that Windows expects.

    fn manager(access: u32) -> std::result::Result<Handle, u32> {
        Handle::new(unsafe { OpenSCManagerW(null(), null(), access) })
    }

    fn open(access: u32) -> std::result::Result<Handle, u32> {
        let m = manager(SC_MANAGER_CONNECT)?;
        Handle::new(unsafe { OpenServiceW(m.0, wide(NAME).as_ptr(), access) })
    }

    fn status(h: &Handle) -> std::result::Result<SERVICE_STATUS_PROCESS, u32> {
        let (mut s, mut needed) = (SERVICE_STATUS_PROCESS::default(), 0);
        let size = size_of::<SERVICE_STATUS_PROCESS>() as u32;
        match unsafe { QueryServiceStatusEx(h.0, SC_STATUS_PROCESS_INFO, &raw mut s as _, size, &mut needed) } {
            0 => Err(last()),
            _ => Ok(s),
        }
    }

    unsafe fn text_at(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        unsafe {
            let len = (0..).take_while(|n| *p.add(*n) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        }
    }

    /// `None` if there is no service with this name. Needs no administrator rights.
    pub fn installed() -> Result<Option<Installed>> {
        let h = match open(SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS) {
            Ok(h) => h,
            Err(ERROR_SERVICE_DOES_NOT_EXIST) => return Ok(None),
            Err(e) => return Err(problem(e)),
        };
        // Windows never needs more than 8 KB for it. As numbers of 64 bits because of the pointers in it.
        let (mut buf, mut needed) = (vec![0u64; 1024], 0);
        let config = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        check(unsafe { QueryServiceConfigW(h.0, config, 8192, &mut needed) })?;
        let (command, account) = unsafe { (text_at((*config).lpBinaryPathName), text_at((*config).lpServiceStartName)) };
        let state = match status(&h).map_err(problem)?.dwCurrentState {
            SERVICE_RUNNING => State::Running,
            SERVICE_START_PENDING => State::Starting,
            SERVICE_STOP_PENDING => State::Stopping,
            _ => State::Stopped,
        };
        // If the command line is not one of ours, the service belongs to nobody that is known here.
        let (program, folder) = parts(&command).unwrap_or_default();
        Ok(Some(Installed { state, account, program, folder }))
    }

    /// The account of this program, such as `COMPUTER\name`.
    pub fn current_account() -> Result<String> {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        match unsafe { GetUserNameExW(NameSamCompatible, buf.as_mut_ptr(), &mut len) } {
            0 => Err(problem(last())),
            _ => Ok(String::from_utf16_lossy(&buf[..len as usize])),
        }
    }

    /// Number (SID) of an account and the domain or computer that it belongs to.
    fn look_up(account: &str) -> Result<(Vec<u8>, String)> {
        let (mut sid, mut domain) = (vec![0u8; 256], [0u16; 256]);
        let (mut sid_len, mut domain_len, mut kind) = (sid.len() as u32, domain.len() as u32, 0);
        let name = wide(account);
        check(unsafe { LookupAccountNameW(null(), name.as_ptr(), sid.as_mut_ptr() as _, &mut sid_len, domain.as_mut_ptr(), &mut domain_len, &mut kind) })
            .map_err(|e| Error::other(text!("log.item", path = account, text = e.to_string())))?;
        Ok((sid, String::from_utf16_lossy(&domain[..domain_len as usize])))
    }

    /// The name of an account as a service needs it. Fails if there is no such account.
    pub fn full_name(account: &str) -> Result<String> {
        if account.eq_ignore_ascii_case("LocalSystem") || account.to_lowercase().starts_with(r"nt service\") {
            return Ok(account.into());
        }
        // Windows does not know this short form everywhere.
        let account = account.strip_prefix(r".\").unwrap_or(account);
        let (sid, domain) = look_up(account)?;
        // The accounts of Windows itself have names in the language of Windows, but fixed numbers.
        let of_windows = |kind| unsafe { IsWellKnownSid(sid.as_ptr() as _, kind) } != 0;
        Ok(if of_windows(WinLocalSystemSid) {
            "LocalSystem".into()
        } else if of_windows(WinLocalServiceSid) {
            r"NT AUTHORITY\LocalService".into()
        } else if of_windows(WinNetworkServiceSid) {
            r"NT AUTHORITY\NetworkService".into()
        } else if account.contains(['\\', '@']) {
            account.into()
        } else {
            format!(r"{domain}\{account}")
        })
    }

    /// Fails if this program may not set up services.
    pub fn check_rights() -> Result<()> {
        manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE).map(|_| ()).map_err(problem)
    }

    /// Accounts that belong to Windows or whose password Windows itself manages.
    pub fn needs_password(account: &str) -> bool {
        let a = account.to_lowercase();
        !(a == "localsystem" || a.starts_with(r"nt authority\") || a.starts_with(r"nt service\") || a.ends_with('$'))
    }

    /// A password on its way to Windows. Not even the memory keeps it.
    pub struct Password(pub Vec<u16>);

    impl Password {
        pub fn new(text: &str) -> Self {
            Self(wide(text))
        }
    }

    impl Drop for Password {
        fn drop(&mut self) {
            for c in &mut self.0 {
                // SAFETY: a valid place. The compiler must not leave this out.
                unsafe { std::ptr::write_volatile(c, 0) };
            }
        }
    }

    /// The error is the number that Windows has for the reason, such as a wrong password.
    pub fn check_password(account: &str, password: &Password) -> std::result::Result<(), u32> {
        let (domain, user) = account.split_once('\\').unwrap_or((".", account));
        let (domain, user, mut token) = (wide(domain), wide(user), null_mut());
        let ok = unsafe {
            LogonUserW(user.as_ptr(), domain.as_ptr(), password.0.as_ptr(), LOGON32_LOGON_NETWORK, LOGON32_PROVIDER_DEFAULT, &mut token)
        };
        if ok != 0 {
            unsafe { CloseHandle(token) };
            return Ok(());
        }
        match last() {
            // The password is right, only this way of logging on is not allowed.
            ERROR_LOGON_TYPE_NOT_GRANTED => Ok(()),
            e => Err(e),
        }
    }

    /// Allow an account to run services.
    fn allow(account: &str) -> Result<()> {
        let mut sid = look_up(account)?.0;
        unsafe {
            let done = |status: NTSTATUS| match LsaNtStatusToWinError(status) {
                0 => Ok(()),
                code => Err(problem(code)),
            };
            let (about, mut policy) = (LSA_OBJECT_ATTRIBUTES::default(), LSA_HANDLE::default());
            done(LsaOpenPolicy(null(), &about, (POLICY_LOOKUP_NAMES | POLICY_CREATE_ACCOUNT) as u32, &mut policy))?;
            let mut right = wide("SeServiceLogonRight");
            let bytes = (right.len() as u16 - 1) * 2;
            let right = LSA_UNICODE_STRING { Length: bytes, MaximumLength: bytes + 2, Buffer: right.as_mut_ptr() };
            let result = done(LsaAddAccountRights(policy, sid.as_mut_ptr() as _, &right, 1));
            LsaClose(policy);
            result
        }
    }

    /// Set up the service, or change account, password and program of the one that is there.
    pub fn install(program: &Path, dir: &DataDir, account: &str, password: Option<&Password>) -> Result<()> {
        let m = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE).map_err(problem)?;
        if password.is_some() {
            allow(account)?;
        }
        let (name, title, command, account) = (wide(NAME), wide(TITLE), wide(&command(program, dir)), wide(account));
        let password = password.map_or(null(), |p| p.0.as_ptr());
        let (kind, start, on_error) = (SERVICE_WIN32_OWN_PROCESS, SERVICE_AUTO_START, SERVICE_ERROR_NORMAL);
        let h = match open(SERVICE_ALL_ACCESS) {
            Ok(h) => {
                check(unsafe {
                    ChangeServiceConfigW(h.0, kind, start, on_error, command.as_ptr(), null(), null_mut(), null(), account.as_ptr(), password, title.as_ptr())
                })?;
                h
            }
            Err(ERROR_SERVICE_DOES_NOT_EXIST) => Handle::new(unsafe {
                let (all, none) = (SERVICE_ALL_ACCESS, null());
                CreateServiceW(m.0, name.as_ptr(), title.as_ptr(), all, kind, start, on_error, command.as_ptr(), none, null_mut(), none, account.as_ptr(), password)
            })
            .map_err(problem)?,
            Err(e) => return Err(problem(e)),
        };
        let mut about = wide(&text!("service.about").to_string());
        let about = SERVICE_DESCRIPTIONW { lpDescription: about.as_mut_ptr() };
        // Not among the first, so that logging on does not take longer.
        let later = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: 1 };
        let again = |minutes: u32| SC_ACTION { Type: SC_ACTION_RESTART, Delay: minutes * 60_000 };
        let mut again = [again(1), again(5), again(30)];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            cActions: again.len() as u32,
            lpsaActions: again.as_mut_ptr(),
            ..Default::default()
        };
        // Also if it could not begin, for example because a drive was not there yet.
        let always = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        let details: [(SERVICE_CONFIG, *const c_void); 4] = [
            (SERVICE_CONFIG_DESCRIPTION, &raw const about as _),
            (SERVICE_CONFIG_DELAYED_AUTO_START_INFO, &raw const later as _),
            (SERVICE_CONFIG_FAILURE_ACTIONS, &raw const failure as _),
            (SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, &raw const always as _),
        ];
        details.iter().try_for_each(|(what, how)| check(unsafe { ChangeServiceConfig2W(h.0, *what, *how) }))
    }

    /// Wait as long as it is in this state.
    fn wait(h: &Handle, pending: SERVICE_STATUS_CURRENT_STATE) -> Result<SERVICE_STATUS_PROCESS> {
        let end = Instant::now() + PATIENCE;
        loop {
            let s = status(h).map_err(problem)?;
            if s.dwCurrentState != pending || Instant::now() > end {
                return Ok(s);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn start() -> Result<()> {
        let h = open(SERVICE_START | SERVICE_QUERY_STATUS).map_err(problem)?;
        if unsafe { StartServiceW(h.0, 0, null()) } == 0 {
            match last() {
                ERROR_SERVICE_ALREADY_RUNNING => {}
                e => return Err(problem(e)),
            }
        }
        let s = wait(&h, SERVICE_START_PENDING)?;
        match (s.dwCurrentState, s.dwWin32ExitCode) {
            (SERVICE_RUNNING, _) => Ok(()),
            // It says why in the event log of OneSync.
            (_, 0 | ERROR_SERVICE_SPECIFIC_ERROR) => Err(Error::other(text!("error.service_failed"))),
            (_, code) => Err(problem(code)),
        }
    }

    /// Returns when the program has ended, so that its file can be replaced.
    pub fn stop() -> Result<()> {
        let h = open(SERVICE_STOP | SERVICE_QUERY_STATUS).map_err(problem)?;
        // Before that, it does not listen.
        let running = wait(&h, SERVICE_START_PENDING)?.dwProcessId;
        let process = unsafe { OpenProcess(SYNCHRONIZE, 0, running) };
        let mut s = SERVICE_STATUS::default();
        let ended = if unsafe { ControlService(h.0, SERVICE_CONTROL_STOP, &mut s) } != 0 {
            Ok(())
        } else {
            match last() {
                // It is not running, or on the way already.
                ERROR_SERVICE_NOT_ACTIVE | ERROR_SERVICE_CANNOT_ACCEPT_CTRL => Ok(()),
                e => Err(problem(e)),
            }
        };
        let ended = ended.and_then(|()| match wait(&h, SERVICE_STOP_PENDING)?.dwCurrentState {
            SERVICE_STOPPED => Ok(()),
            _ => Err(problem(ERROR_SERVICE_REQUEST_TIMEOUT)),
        });
        if !process.is_null() {
            unsafe {
                if ended.is_ok() {
                    WaitForSingleObject(process, 10_000);
                }
                CloseHandle(process);
            }
        }
        ended
    }

    pub fn remove() -> Result<()> {
        stop()?;
        let h = open(DELETE).map_err(problem)?;
        check(unsafe { DeleteService(h.0) })
    }

    // ------------------------------------------------------------ inside the service

    type Work = Box<dyn FnOnce(&Receiver<()>, fn()) -> Result<()> + Send>;

    static WORK: Mutex<Option<Work>> = Mutex::new(None);
    static STOP: OnceLock<Mutex<Sender<()>>> = OnceLock::new();
    /// Where Windows wants to be told about the state. A number, because pointers stay in one thread.
    static HANDLE: OnceLock<usize> = OnceLock::new();

    /// Be the service until Windows wants it to end, which `work` learns from the receiver. It calls
    /// the function when it has begun. Only Windows can call the program for this.
    pub fn run(work: impl FnOnce(&Receiver<()>, fn()) -> Result<()> + Send + 'static) -> Result<()> {
        *WORK.lock() = Some(Box::new(work));
        let mut name = wide(NAME);
        let table = [
            SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(main) },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
            0 if last() == ERROR_FAILED_SERVICE_CONTROLLER_CONNECT => Err(Error::other(text!("error.service_by_windows"))),
            0 => Err(problem(last())),
            _ => Ok(()),
        }
    }

    fn tell(state: SERVICE_STATUS_CURRENT_STATE, failed: bool) {
        let Some(h) = HANDLE.get() else { return };
        let s = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            // At a shutdown, this leaves more time for ending than the ordinary way.
            dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN } else { 0 },
            dwWin32ExitCode: if failed { ERROR_SERVICE_SPECIFIC_ERROR } else { 0 },
            dwServiceSpecificExitCode: failed as u32,
            dwCheckPoint: 0,
            dwWaitHint: if matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING) { PATIENCE.as_millis() as u32 } else { 0 },
        };
        unsafe { SetServiceStatus(*h as SERVICE_STATUS_HANDLE, &s) };
    }

    unsafe extern "system" fn main(_count: u32, _arguments: *mut PWSTR) {
        let (stop, stopped) = channel();
        let _ = STOP.set(Mutex::new(stop));
        let h = unsafe { RegisterServiceCtrlHandlerExW(wide(NAME).as_ptr(), Some(control), null()) };
        if h.is_null() {
            return;
        }
        let _ = HANDLE.set(h as usize);
        tell(SERVICE_START_PENDING, false);
        let work = WORK.lock().take();
        // A panic must not reach Windows. It counts as a failure, after which it starts again.
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.map(|w| w(&stopped, || tell(SERVICE_RUNNING, false)))));
        tell(SERVICE_STOPPED, !matches!(ended, Ok(Some(Ok(())))));
    }

    unsafe extern "system" fn control(what: u32, _kind: u32, _data: *mut c_void, _context: *mut c_void) -> u32 {
        match what {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN => {
                tell(SERVICE_STOP_PENDING, false);
                if let Some(s) = STOP.get() {
                    let _ = s.lock().send(());
                }
                0
            }
            SERVICE_CONTROL_INTERROGATE => 0,
            _ => ERROR_CALL_NOT_IMPLEMENTED,
        }
    }

    /// What the list of services in Windows shows.
    const TITLE: &str = if option_env!("ONESYNC_TEST_COPY").is_some() { "OneSync automated test" } else { "OneSync" };

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn accounts_of_windows_have_no_password() {
            let me = current_account().unwrap();
            assert!(me.contains('\\'), "{me}");
            for a in [&me, r"PC\someone", "someone@example.com"] {
                // The computer itself can be the account that runs the tests.
                assert_eq!(needs_password(a), !a.ends_with('$'), "{a}");
            }
            for a in ["LocalSystem", r"NT AUTHORITY\LocalService", r"NT SERVICE\OneSync", r"DOMAIN\service$"] {
                assert!(!needs_password(a), "{a}");
            }
        }

        #[test]
        fn short_names_of_accounts_are_completed() {
            let me = current_account().unwrap();
            let (computer, name) = me.split_once('\\').unwrap();
            if !name.ends_with('$') {
                assert_eq!(full_name(name).unwrap().to_lowercase(), me.to_lowercase());
                assert_eq!(full_name(&me).unwrap(), me);
                assert!(full_name(&format!(r".\{name}")).unwrap().contains('\\'), "{computer}");
            }
            for a in ["SYSTEM", "localsystem", r"NT AUTHORITY\SYSTEM"] {
                assert!(full_name(a).unwrap().eq_ignore_ascii_case("LocalSystem"), "{a}");
            }
            assert_eq!(full_name("LOCAL SERVICE").unwrap(), r"NT AUTHORITY\LocalService");
            assert!(full_name("nobody-with-this-name").unwrap_err().to_string().contains("nobody-with-this-name"));
        }

        /// Changes nothing, whether there is a service or not.
        #[test]
        fn anybody_may_ask_for_the_state() {
            installed().unwrap();
        }

        #[test]
        fn only_windows_can_be_served() {
            let e = run(|_, _| Ok(())).unwrap_err();
            assert_eq!(e.to_string(), text!("error.service_by_windows").to_string());
        }
    }
}

/// Other systems have services of another kind, which can run `onesync-cli --daemon`.
#[cfg(not(windows))]
pub fn installed() -> crate::Result<Option<Installed>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_says_whose_service_it_is() {
        // A program that exists.
        let program = std::env::current_exe().unwrap();
        let installed = |(program, folder)| Installed { state: State::Running, account: String::new(), program, folder };
        for folder in [r"C:\Users\Jörg\AppData\Roaming\OneSync", r"D:\", r"\\server\share\x"] {
            let dir = DataDir(folder.into());
            let there = installed(parts(&command(&program, &dir)).unwrap());
            assert!(!there.is_other(&program, Some(&dir)) && !there.is_other(&program, None), "{there:?}");
            assert!(!there.is_other(&program, Some(&DataDir(folder.to_uppercase().into()))));
            assert!(there.is_other(&program, Some(&DataDir(r"C:\other".into()))));
            assert!(there.is_other(Path::new(r"C:\other.exe"), None));
            let gone = installed(parts(&command(Path::new(r"C:\gone\onesync-cli.exe"), &dir)).unwrap());
            assert!(!gone.is_other(&program, Some(&dir)));
        }
        assert!(installed(Default::default()).is_other(&program, None), "a service of somebody else");
        assert_eq!(command(Path::new("x"), &DataDir(r"D:\".into())), r#""x" --service run --data-dir "D:\\""#);
        assert!(parts(r"C:\other\program.exe").is_none());
    }
}
