//! Integration with the operating system. Everything here runs only on request of the user.

use crate::window::Area;
use onesync_core::model::Job;
use onesync_core::text;
use std::path::{Path, PathBuf};
use tauri::WebviewWindow;

type Reply<T> = Result<T, String>;

fn program() -> Reply<PathBuf> {
    std::env::current_exe().map_err(|e| e.to_string())
}

/// The one for tasks and for the service.
#[cfg(windows)]
pub fn console_program() -> Reply<PathBuf> {
    let exe = program()?.with_file_name("onesync-cli.exe");
    if exe.exists() { Ok(exe) } else { Err(text!("error.program_missing", path = exe.display().to_string()).to_string()) }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    };
    use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, GetWindowRect, IsIconic, IsZoomed, MessageBoxW, SetWindowPos, ShowWindow, MB_ICONERROR,
        SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, WINDOWPLACEMENT, WS_OVERLAPPEDWINDOW,
    };

    /// Tell the user why the program cannot start.
    pub fn fatal(message: &str) {
        let (m, t) = (wide(message), wide("OneSync"));
        // SAFETY: strings are null-terminated; no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_ICONERROR) };
    }

    // SAFETY, for all functions about the window: it belongs to this program, and structures state
    // their size.
    fn handle(w: &WebviewWindow) -> Option<HWND> {
        Some(w.hwnd().ok()?.0 as HWND)
    }

    /// The screen that a window is on, or the nearest one.
    fn screen_of(window: HWND) -> MONITORINFO {
        let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: as above.
        unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut screen) };
        screen
    }

    /// The place of the window when it is neither maximized nor minimized, whatever it is now.
    pub fn window_place(w: &WebviewWindow) -> Option<Area> {
        let window = handle(w)?;
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: as above.
        if unsafe { GetWindowPlacement(window, &mut p) } == 0 {
            return None;
        }
        // Windows counts it from the free part of the screen, everything else from the screen.
        let (r, screen) = (p.rcNormalPosition, screen_of(window));
        let (x, y) = (screen.rcWork.left - screen.rcMonitor.left, screen.rcWork.top - screen.rcMonitor.top);
        Some([r.left + x, r.top + y, r.right + x, r.bottom + y])
    }

    /// For a window that is neither maximized nor minimized.
    pub fn set_window_place(w: &WebviewWindow, [left, top, right, bottom]: Area) {
        let Some(window) = handle(w) else { return };
        // Twice, because a window that comes to a screen with another scaling changes its size.
        for _ in 0..2 {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: as above.
            unsafe { SetWindowPos(window, std::ptr::null_mut(), left, top, right - left, bottom - top, flags) };
        }
    }

    /// What title bar and borders add to the width and height of the content at a certain scaling.
    pub fn frame(scale: f64) -> [i32; 2] {
        let mut all = RECT::default();
        // SAFETY: `all` is a rectangle that can be changed.
        unsafe { AdjustWindowRectExForDpi(&mut all, WS_OVERLAPPEDWINDOW, 0, 0, (scale * 96.0).round() as u32) };
        [all.right - all.left, all.bottom - all.top]
    }

    /// Whether it is really maximized, with the size that its screen has now. Also for a window that
    /// is still hidden.
    pub fn fills_screen(w: &WebviewWindow) -> bool {
        let Some(window) = handle(w) else { return false };
        let mut all = RECT::default();
        // SAFETY: as above.
        let (maximized, dpi) = unsafe {
            GetWindowRect(window, &mut all);
            (IsZoomed(window) != 0 && IsIconic(window) == 0, GetDpiForWindow(window))
        };
        // The borders are outside the screen then.
        let (free, border) = (screen_of(window).rcWork, frame(f64::from(dpi) / 96.0)[0] / 2);
        let is = [all.left + border, all.top + border, all.right - border, all.bottom - border];
        let wanted = [free.left, free.top, free.right, free.bottom];
        // Borders are rounded at some scalings.
        maximized && is.iter().zip(wanted).all(|(a, b)| (a - b).abs() <= 2)
    }

    /// Shows the window maximized. With a `place`, it comes to the screen of that before, and gets
    /// it when the user restores it. The way there leads over the normal state.
    pub fn maximize(w: &WebviewWindow, place: Option<Area>) {
        let Some(window) = handle(w) else { return };
        // SAFETY: as above.
        unsafe {
            if let Some(p) = place {
                if IsZoomed(window) != 0 || IsIconic(window) != 0 {
                    ShowWindow(window, SW_SHOWNORMAL);
                }
                set_window_place(w, p);
            }
            ShowWindow(window, SW_SHOWMAXIMIZED);
        }
    }

    /// As long as it exists, the window cannot be seen, whatever happens to it. For Windows, it is
    /// visible all the same, so the user gets to see only the result.
    pub struct Curtain(Option<isize>);

    impl Curtain {
        pub fn new(w: &WebviewWindow) -> Self {
            let curtain = Self(handle(w).map(|h| h as isize));
            curtain.draw(1);
            curtain
        }

        fn draw(&self, closed: i32) {
            if let Some(window) = self.0 {
                // SAFETY: as above, and the value has the size that is given.
                unsafe { DwmSetWindowAttribute(window as HWND, DWMWA_CLOAK as u32, &raw const closed as _, 4) };
            }
        }
    }

    impl Drop for Curtain {
        fn drop(&mut self) {
            self.draw(0);
        }
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const MENU: &str = r"Software\Classes\Directory\shell\OneSync";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn check(rc: u32) -> Reply<()> {
        match rc {
            0 | ERROR_FILE_NOT_FOUND => Ok(()),
            _ => Err(std::io::Error::from_raw_os_error(rc as i32).to_string()),
        }
    }

    fn set_value(key: &str, name: &str, value: &str) -> Reply<()> {
        let (k, n, v) = (wide(key), wide(name), wide(value));
        // SAFETY: all strings are null-terminated and the size matches `v` in bytes.
        check(unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr(), REG_SZ, v.as_ptr() as _, (v.len() * 2) as u32)
        })
    }

    pub fn set_autostart(on: bool) -> Reply<()> {
        if on {
            return set_value(RUN, "OneSync", &format!("\"{}\" -m", program()?.display()));
        }
        let (k, n) = (wide(RUN), wide("OneSync"));
        // SAFETY: strings are null-terminated.
        check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr()) })
    }

    pub fn set_explorer_menu(on: bool) -> Reply<()> {
        if on {
            let exe = program()?;
            set_value(MENU, "", &text!("explorer.menu").to_string())?;
            set_value(MENU, "Icon", &format!("\"{}\"", exe.display()))?;
            return set_value(&format!(r"{MENU}\command"), "", &format!("\"{}\" --folder \"%1\"", exe.display()));
        }
        let k = wide(MENU);
        // SAFETY: the string is null-terminated and names a key only this program creates.
        check(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr()) })
    }

    /// Windows accepts messages from any program, but shows them only if it knows the
    /// program by name. An installer would arrange that; the portable program has none.
    pub fn register_notifications(app_id: &str) -> Reply<()> {
        set_value(&format!(r"Software\Classes\AppUserModelId\{app_id}"), "DisplayName", "OneSync")
    }

    pub fn reveal(path: &Path, select: bool) -> Reply<()> {
        let mut c = Command::new("explorer.exe");
        if select {
            // File names cannot contain quotes on Windows.
            c.raw_arg(format!("/select,\"{}\"", path.display()));
        } else {
            c.arg(path);
        }
        c.spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn edit_text(path: &Path) -> Reply<()> {
        Command::new("notepad.exe").arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn open_document(path: &Path) -> Reply<()> {
        Command::new("explorer.exe").arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    fn task_name(job: &str) -> String {
        format!("OneSync_{job}")
    }

    fn schtasks(args: &[&str]) -> Reply<()> {
        let out = Command::new("schtasks.exe")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn task_exists(job: &str) -> bool {
        schtasks(&["/Query", "/TN", &task_name(job)]).is_ok()
    }

    pub fn delete_task(job: &str) -> Reply<()> {
        if task_exists(job) {
            schtasks(&["/Delete", "/F", "/TN", &task_name(job)])
        } else {
            Ok(())
        }
    }

    /// Create a task without a trigger; the user sets the times in Task Scheduler. The job is
    /// named by its ID, so renaming it does not break the task.
    pub fn create_task(job: &Job, data_dir: &Path) -> Reply<()> {
        let exe = console_program()?;
        let esc = |s: &str| {
            s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
        };
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>{}</Description></RegistrationInfo>
  <Triggers />
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions><Exec><Command>{}</Command><Arguments>{}</Arguments></Exec></Actions>
</Task>"#,
            esc(&text!("task.description", name = job.name.as_str(), id = job.id.as_str()).to_string()),
            esc(&exe.display().to_string()),
            esc(&format!("-s {} --no-window --data-dir \"{}\"", job.id, data_dir.display())),
        );
        let file = std::env::temp_dir().join(format!("onesync-task-{}.xml", job.id));
        let bytes: Vec<u8> =
            std::iter::once(0xFEFF).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
        let result =
            schtasks(&["/Create", "/F", "/TN", &task_name(&job.id), "/XML", &file.display().to_string()]);
        let _ = std::fs::remove_file(&file);
        result
    }

    pub fn open_task_scheduler() -> Reply<()> {
        Command::new("mmc.exe").arg("taskschd.msc").spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    /// Let the console program do it with administrator rights, and wait for that. It shows
    /// problems itself. Nothing happens if the user refuses.
    pub fn change_service(action: &str, data_dir: &Path) -> Reply<()> {
        let program = console_program()?;
        let folder = data_dir.display().to_string();
        // A backslash in front of the quotation mark would belong to that.
        let end = if folder.ends_with('\\') { "\\" } else { "" };
        let mut arguments = format!("--service {action} --ask --data-dir \"{folder}{end}\"");
        if action == "install" {
            // Whoever enters an administrator password may be somebody else.
            let account = onesync_core::service::current_account().map_err(|e| e.to_string())?;
            arguments += &format!(" --account \"{account}\"");
        }
        // Windows may load anything into the thread that asks for it, so it gets one of its own.
        std::thread::spawn(move || run_as_administrator(&program, &arguments)).join().unwrap_or(Ok(()))
    }

    fn run_as_administrator(program: &Path, arguments: &str) -> Reply<()> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED};
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let (verb, file, arguments) = (wide("runas"), wide(&program.display().to_string()), wide(arguments));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: arguments.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        // SAFETY: strings are null-terminated and outlive the call, the structure states its size,
        // and the handle of the process belongs to this function.
        unsafe {
            let com = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0;
            let started = ShellExecuteExW(&mut info) != 0;
            let error = GetLastError();
            if started && !info.hProcess.is_null() {
                WaitForSingleObject(info.hProcess, INFINITE);
                CloseHandle(info.hProcess);
            }
            if com {
                CoUninitialize();
            }
            match started || error == ERROR_CANCELLED {
                true => Ok(()),
                false => Err(std::io::Error::from_raw_os_error(error as i32).to_string()),
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    fn unavailable<T>() -> Reply<T> {
        Err(text!("error.windows_only").to_string())
    }

    fn open(path: &Path) -> Reply<()> {
        let tool = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        std::process::Command::new(tool).arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
    }
    pub fn fatal(message: &str) {
        eprintln!("OneSync: {message}");
    }
    pub fn window_place(_w: &WebviewWindow) -> Option<Area> {
        None
    }
    pub fn set_window_place(w: &WebviewWindow, [left, top, right, bottom]: Area) {
        let _ = w.set_position(tauri::PhysicalPosition::new(left, top));
        let _ = w.set_size(tauri::PhysicalSize::new(right - left, bottom - top));
    }
    pub fn frame(_scale: f64) -> [i32; 2] {
        [0; 2]
    }
    pub fn fills_screen(w: &WebviewWindow) -> bool {
        w.is_maximized().unwrap_or(false) && !w.is_minimized().unwrap_or(false)
    }
    pub fn maximize(w: &WebviewWindow, place: Option<Area>) {
        let _ = w.show();
        let _ = w.unminimize();
        if let Some(p) = place {
            set_window_place(w, p);
        }
        let _ = w.maximize();
    }
    pub struct Curtain;
    impl Curtain {
        pub fn new(_w: &WebviewWindow) -> Self {
            Self
        }
    }
    pub fn set_autostart(_on: bool) -> Reply<()> {
        let _ = program()?;
        unavailable()
    }
    pub fn set_explorer_menu(_on: bool) -> Reply<()> {
        unavailable()
    }
    pub fn register_notifications(_app_id: &str) -> Reply<()> {
        Ok(())
    }
    pub fn reveal(path: &Path, select: bool) -> Reply<()> {
        open(if select { path.parent().unwrap_or(path) } else { path })
    }
    pub fn edit_text(path: &Path) -> Reply<()> {
        open(path)
    }
    pub fn open_document(path: &Path) -> Reply<()> {
        open(path)
    }
    pub fn task_exists(_job: &str) -> bool {
        false
    }
    pub fn delete_task(_job: &str) -> Reply<()> {
        Ok(())
    }
    pub fn create_task(_job: &Job, _data: &Path) -> Reply<()> {
        unavailable()
    }
    pub fn open_task_scheduler() -> Reply<()> {
        unavailable()
    }
    pub fn console_program() -> Reply<PathBuf> {
        unavailable()
    }
    pub fn change_service(_action: &str, _data: &Path) -> Reply<()> {
        unavailable()
    }
}

pub use imp::*;
