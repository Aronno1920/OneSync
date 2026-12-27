//! Integration with the operating system. Everything here runs only on request of the user.

use onesync_core::model::Job;
use onesync_core::text;
use std::path::{Path, PathBuf};
use tauri::WebviewWindow;

type Reply<T> = Result<T, String>;

fn program() -> Reply<PathBuf> {
    std::env::current_exe().map_err(|e| e.to_string())
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowPlacement, GetWindowRect, MessageBoxW, SetWindowPlacement, MB_ICONERROR, SW_HIDE,
        WINDOWPLACEMENT,
    };

    /// Tell the user why the program cannot start.
    pub fn fatal(message: &str) {
        let (m, t) = (wide(message), wide("OneSync"));
        // SAFETY: strings are null-terminated; no owner window.
        unsafe { MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_ICONERROR) };
    }

    fn placement(w: &WebviewWindow) -> Option<(HWND, WINDOWPLACEMENT)> {
        let window = w.hwnd().ok()?.0 as HWND;
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: the window belongs to this program, and `p` states its own size.
        (unsafe { GetWindowPlacement(window, &mut p) } != 0).then_some((window, p))
    }

    /// Left, top, right and bottom of the window when it is not maximized, whatever it is now.
    pub fn window_place(w: &WebviewWindow) -> Option<[i32; 4]> {
        let r = placement(w)?.1.rcNormalPosition;
        Some([r.left, r.top, r.right, r.bottom])
    }

    /// Set this place for a window that is still hidden. If it is on a screen that is no longer
    /// there, Windows moves it to one that is.
    pub fn set_window_place(w: &WebviewWindow, [left, top, right, bottom]: [i32; 4]) {
        let Some((window, mut p)) = placement(w) else { return };
        p.rcNormalPosition = RECT { left, top, right, bottom };
        p.showCmd = SW_HIDE as u32;
        // SAFETY: as above.
        unsafe { SetWindowPlacement(window, &p) };
    }

    /// Width and height that the content will have once the window is maximized.
    pub fn maximized_size(w: &WebviewWindow) -> Option<(i32, i32)> {
        let window = w.hwnd().ok()?.0 as HWND;
        let (mut all, mut inside) = (RECT::default(), RECT::default());
        let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: as above; `screen` states its own size.
        let known = unsafe {
            GetWindowRect(window, &mut all) != 0
                && GetClientRect(window, &mut inside) != 0
                && GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut screen) != 0
        };
        let free = screen.rcWork;
        // The borders are outside the screen then. Only the title bar takes some of the space.
        let title = (all.bottom - all.top - inside.bottom) - (all.right - all.left - inside.right);
        known.then_some((free.right - free.left, free.bottom - free.top - title))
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
        let exe = program()?.with_file_name("onesync-cli.exe");
        if !exe.exists() {
            return Err(text!("error.program_missing", path = exe.display().to_string()).to_string());
        }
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
    pub fn window_place(_w: &WebviewWindow) -> Option<[i32; 4]> {
        None
    }
    pub fn set_window_place(_w: &WebviewWindow, _place: [i32; 4]) {}
    pub fn maximized_size(_w: &WebviewWindow) -> Option<(i32, i32)> {
        None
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
}

pub use imp::*;
