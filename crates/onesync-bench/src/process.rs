//! Runs a program and finds out what it used. The same for OneSync and for others.

use serde::Serialize;
use std::process::{Child, Command, Stdio};
use std::time::Instant;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Usage {
    pub seconds: f64,
    /// Processor time of all threads. What the operating system does on its own account, such
    /// as writing its cache to the disk, is not in it.
    pub cpu: f64,
    /// Most memory in use at any time, in bytes.
    pub memory: u64,
    /// Bytes read and written by the program. 0 where the system does not say.
    pub read: u64,
    pub written: u64,
}

pub struct Running {
    child: Child,
    since: Instant,
}

impl Running {
    /// Starts a program whose output can be read.
    pub fn start(command: &mut Command) -> std::io::Result<Self> {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        let since = Instant::now();
        Ok(Self { child: command.spawn()?, since })
    }
    pub fn output(&mut self) -> impl std::io::Read + Send + 'static {
        self.child.stdout.take().expect("asked for only once")
    }
    /// Ends the program without any warning, like a power failure would.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }
    /// Waits for the end. Also returns the exit code.
    pub fn wait(mut self) -> std::io::Result<(Usage, i32)> {
        #[cfg(windows)]
        {
            let status = self.child.wait()?;
            let seconds = self.since.elapsed().as_secs_f64();
            Ok((Usage { seconds, ..usage(&self.child) }, status.code().unwrap_or(-1)))
        }
        #[cfg(unix)]
        {
            let (usage, code) = wait(&mut self.child)?;
            Ok((Usage { seconds: self.since.elapsed().as_secs_f64(), ..usage }, code))
        }
    }
}

#[cfg(windows)]
fn usage(child: &Child) -> Usage {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetProcessIoCounters, GetProcessTimes, IO_COUNTERS};
    let process = child.as_raw_handle();
    // SAFETY: the handle belongs to `child`, which lives longer than this call, also when the
    // process has ended. All structures consist of numbers only, for which zero is valid, and
    // the size that is passed is that of the structure.
    unsafe {
        let mut t: [FILETIME; 4] = std::mem::zeroed();
        let [made, ended, kernel, user] = &mut t;
        GetProcessTimes(process, made, ended, kernel, user);
        let seconds = |f: &FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
        let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        K32GetProcessMemoryInfo(process, &mut m, size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
        let mut io: IO_COUNTERS = std::mem::zeroed();
        GetProcessIoCounters(process, &mut io);
        Usage {
            seconds: 0.0,
            cpu: seconds(kernel) + seconds(user),
            memory: m.PeakWorkingSetSize as u64,
            read: io.ReadTransferCount,
            written: io.WriteTransferCount,
        }
    }
}

#[cfg(unix)]
fn wait(child: &mut Child) -> std::io::Result<(Usage, i32)> {
    let mut status = 0;
    // SAFETY: the process is a child of this one that nobody else waits for, and both
    // variables live longer than the call.
    let used = unsafe {
        let mut used: libc::rusage = std::mem::zeroed();
        if libc::wait4(child.id() as i32, &mut status, 0, &mut used) < 0 {
            return Err(std::io::Error::last_os_error());
        }
        used
    };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let usage = Usage {
        cpu: seconds(used.ru_utime) + seconds(used.ru_stime),
        memory: used.ru_maxrss as u64 * unit,
        ..Default::default()
    };
    Ok((usage, if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { -1 }))
}
