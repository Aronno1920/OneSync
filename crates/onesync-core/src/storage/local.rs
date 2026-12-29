//! Folders reachable through the operating system: local, removable and network drives.

use super::*;
use crate::transfer::{self, native::make_writable};
use std::fs::{self, File};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct LocalStorage {
    /// As the user knows it.
    plain: PathBuf,
    /// Extended-length form on Windows, so long paths and odd names work.
    base: PathBuf,
}

impl LocalStorage {
    pub fn new(path: &str) -> Result<Self> {
        let p = Path::new(path.trim());
        if !p.is_absolute() {
            return Err(Error::other(text!("error.full_path", path = path)));
        }
        let plain = std::path::absolute(p).map_err(|e| Error::io(e, path))?;
        Ok(Self { base: extended(&plain), plain })
    }

    fn full(&self, rel: &str) -> Result<PathBuf> {
        check_rel(rel)?;
        Ok(join_native(&self.base, rel))
    }

    /// Path in ordinary notation, for the shell and for display.
    pub fn plain_path(&self, rel: &str) -> PathBuf {
        join_native(&self.plain, rel)
    }
}

fn join_native(base: &Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    // Component by component: extended-length paths do not translate `/`.
    rel.split('/').filter(|c| !c.is_empty()).for_each(|c| p.push(c));
    p
}

#[cfg(windows)]
fn extended(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        p.to_path_buf()
    } else if let Some(unc) = s.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{unc}"))
    } else {
        PathBuf::from(format!(r"\\?\{s}"))
    }
}

#[cfg(not(windows))]
fn extended(p: &Path) -> PathBuf {
    p.to_path_buf()
}

fn to_entry(name: String, md: &fs::Metadata) -> Entry {
    let kind = if md.file_type().is_symlink() {
        Kind::Special
    } else if md.is_dir() {
        Kind::Folder
    } else if md.is_file() {
        Kind::File
    } else {
        Kind::Special
    };
    Entry {
        name,
        kind,
        size: if kind == Kind::File { md.len() } else { 0 },
        mtime: md.modified().map(to_ns).unwrap_or(0),
        attrs: attributes(md),
        tag: None,
    }
}

fn to_ns(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i64,
        Err(e) => -(e.duration().as_nanos() as i64),
    }
}

fn from_ns(ns: i64) -> SystemTime {
    let d = std::time::Duration::from_nanos(ns.unsigned_abs());
    if ns >= 0 {
        UNIX_EPOCH + d
    } else {
        UNIX_EPOCH - d
    }
}

#[cfg(windows)]
fn attributes(md: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes()
}

#[cfg(unix)]
fn attributes(md: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    attr::of_mode(md.permissions().mode())
}

impl Storage for LocalStorage {
    fn caps(&self) -> Caps {
        Caps {
            keeps_mtime: true,
            case_insensitive: cfg!(any(windows, target_os = "macos")),
            atomic_write: false,
            checks_writes: false,
            checks_reads: false,
        }
    }

    fn display(&self) -> String {
        self.plain.display().to_string()
    }

    fn root_exists(&self) -> Result<bool> {
        match fs::metadata(&self.base) {
            Ok(md) if md.is_dir() => Ok(true),
            Ok(_) => Err(Error::other(text!("error.no_folder", path = self.display()))),
            Err(e) => match Error::io(e, self.display()) {
                Error::NotFound(_) => {
                    // Tell a missing folder from a missing drive or share.
                    let top = self.plain.ancestors().last().unwrap_or(&self.plain);
                    match fs::metadata(top) {
                        Ok(_) => Ok(false),
                        Err(_) if top.to_string_lossy().starts_with(r"\\") => {
                            Err(Error::Network(text!("error.share_unavailable", path = self.display())))
                        }
                        Err(_) => Err(Error::DeviceNotFound(text!("error.drive_unavailable", path = self.display()))),
                    }
                }
                other => Err(other),
            },
        }
    }

    fn create_root(&self) -> Result<()> {
        fs::create_dir_all(&self.base).map_err(|e| Error::io(e, self.display()))
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let full = self.full(dir)?;
        let shown = || self.plain_path(dir).display().to_string();
        let mut out = Vec::new();
        for item in fs::read_dir(&full).map_err(|e| Error::io(e, shown()))? {
            let item = item.map_err(|e| Error::io(e, shown()))?;
            let Ok(name) = item.file_name().into_string() else {
                let name = format!("{:?}", item.file_name());
                return Err(Error::other(text!("error.no_unicode", path = shown(), name = name)));
            };
            match item.metadata() {
                Ok(md) => out.push(to_entry(name, &md)),
                // Deleted while listing.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io(e, item.path().display())),
            }
        }
        Ok(out)
    }

    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        match fs::symlink_metadata(self.full(rel)?) {
            Ok(md) => Ok(Some(to_entry(file_name(rel).to_string(), &md))),
            Err(e) => match Error::io(e, self.plain_path(rel).display()) {
                Error::NotFound(_) => Ok(None),
                other => Err(other),
            },
        }
    }

    fn read(&self, rel: &str, _version: Option<&Entry>, _ctl: &Control) -> Result<Opened> {
        let f = File::open(self.full(rel)?).map_err(|e| Error::io(e, self.plain_path(rel).display()))?;
        Ok(Opened::new(f))
    }

    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>> {
        let path = self.full(rel)?;
        let shown = self.plain_path(rel).display().to_string();
        let mut f = File::create(&path).map_err(|e| Error::io(e, &shown))?;
        pump(data, &mut f, ctl, &shown)?;
        f.set_modified(from_ns(meta.mtime)).map_err(|e| Error::io(e, &shown))?;
        f.sync_all().map_err(|e| Error::io(e, &shown))?;
        Ok(None)
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (a, b) = (self.full(from)?, self.full(to)?);
        make_writable(&b);
        fs::rename(&a, &b).map_err(|e| Error::io(e, self.plain_path(to).display()))
    }

    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        transfer::native::rename_new(&self.full(from)?, &self.full(to)?).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => Error::Stale(to.to_string()),
            _ => Error::io(e, self.plain_path(to).display()),
        })
    }

    fn delete_file(&self, rel: &str) -> Result<()> {
        let p = self.full(rel)?;
        make_writable(&p);
        fs::remove_file(&p).map_err(|e| Error::io(e, self.plain_path(rel).display()))
    }

    fn delete_dir(&self, rel: &str) -> Result<()> {
        if rel.is_empty() {
            return Err(Error::other(text!("error.delete_root")));
        }
        let p = self.full(rel)?;
        make_writable(&p);
        fs::remove_dir(&p).map_err(|e| Error::io(e, self.plain_path(rel).display()))
    }

    fn create_dir(&self, rel: &str) -> Result<()> {
        fs::create_dir(self.full(rel)?).map_err(|e| Error::io(e, self.plain_path(rel).display()))
    }

    fn place(&self) -> Place {
        Place { reads_parts: true, writes_parts: true, ..transfer::native::place(&self.base) }
    }

    fn part_reader(&self, rel: &str, _version: &Entry, unbuffered: bool) -> Result<Option<Box<dyn PartReader>>> {
        transfer::local::reader(&self.full(rel)?, unbuffered).map(Some)
    }

    fn unfinished(
        &self,
        rel: &str,
        meta: &Entry,
        _layout: Layout,
        unbuffered: bool,
        token: Option<&str>,
    ) -> Result<Option<Box<dyn Unfinished>>> {
        transfer::local::unfinished(&self.full(rel)?, meta, unbuffered, token.is_some()).map(Some)
    }

    fn local_path(&self, rel: &str) -> Option<PathBuf> {
        self.full(rel).ok()
    }

    fn free_space(&self) -> Option<u64> {
        sys::free_space(&self.base)
    }

    fn hide(&self, rel: &str) {
        if let Ok(p) = self.full(rel) {
            sys::hide(&p);
        }
    }
}

pub use sys::{behind_letter, connect_share, copy_security, drives, supports_recycle_bin, Drive};

#[cfg(windows)]
mod sys {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    use windows_sys::Win32::NetworkManagement::WNet::{
        WNetAddConnection2W, NETRESOURCEW, RESOURCETYPE_DISK,
    };
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorControl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::*;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;

    fn wide(p: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        p.as_ref().encode_wide().chain([0]).collect()
    }

    fn from_wide(buf: &[u16]) -> String {
        String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())])
    }

    pub fn free_space(path: &Path) -> Option<u64> {
        // The folder itself may not exist yet.
        let existing = path.ancestors().find(|p| p.exists())?;
        let mut dir = wide(existing);
        dir.pop();
        if dir.last() != Some(&(b'\\' as u16)) {
            dir.push(b'\\' as u16);
        }
        dir.push(0);
        let mut free = 0u64;
        // SAFETY: `dir` is null-terminated; `free` is a valid out pointer.
        let ok = unsafe {
            GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }

    pub fn hide(path: &Path) {
        let p = wide(path);
        // SAFETY: `p` is null-terminated.
        unsafe {
            let attrs = GetFileAttributesW(p.as_ptr());
            if attrs != INVALID_FILE_ATTRIBUTES {
                SetFileAttributesW(p.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN);
            }
        }
    }

    /// The Recycle Bin exists only on fixed local drives. Elsewhere the shell
    /// would silently delete for good.
    pub fn supports_recycle_bin(path: &Path) -> bool {
        let mut buf = [0u16; 261];
        let p = wide(path);
        // SAFETY: `p` is null-terminated and `buf` has the stated length.
        unsafe {
            GetVolumePathNameW(p.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) != 0
                && GetDriveTypeW(buf.as_ptr()) == DRIVE_FIXED
        }
    }

    /// Copy the access control list. Inherited entries are recomputed by the system.
    pub fn copy_security(from: &Path, to: &Path) -> Result<()> {
        let (a, b) = (wide(from), wide(to));
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: paths are null-terminated, out pointers are valid, and the descriptor that
        // owns `dacl` is released only after its last use.
        unsafe {
            let rc = GetNamedSecurityInfoW(
                a.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            );
            if rc != 0 {
                return Err(Error::io(std::io::Error::from_raw_os_error(rc as i32), from.display()));
            }
            let (mut control, mut revision) = (0u16, 0u32);
            GetSecurityDescriptorControl(sd, &mut control, &mut revision);
            let inherit = if control & SE_DACL_PROTECTED != 0 {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
            let rc = SetNamedSecurityInfoW(
                b.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inherit,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            );
            LocalFree(sd);
            if rc != 0 {
                return Err(Error::io(std::io::Error::from_raw_os_error(rc as i32), to.display()));
            }
        }
        Ok(())
    }

    /// Log on to a network share with specific credentials for this session only.
    pub fn connect_share(path: &str, login: &str, password: &str) -> Result<()> {
        let mut parts = path.trim_start_matches('\\').split('\\');
        let (Some(server), Some(share)) = (parts.next(), parts.next()) else {
            return Err(Error::other(text!("error.no_share", path = path)));
        };
        let mut remote = wide(format!(r"\\{server}\{share}"));
        let (user, pass) = (wide(login), wide(password));
        // SAFETY: an all-zero NETRESOURCEW is valid; strings outlive the call.
        let rc = unsafe {
            let mut r: NETRESOURCEW = std::mem::zeroed();
            r.dwType = RESOURCETYPE_DISK;
            r.lpRemoteName = remote.as_mut_ptr();
            WNetAddConnection2W(&r, pass.as_ptr(), user.as_ptr(), 0)
        };
        match rc {
            0 => Ok(()),
            1219 => Err(Error::Network(text!("error.other_account", server = format!(r"\\{server}")))),
            _ => Err(Error::io(std::io::Error::from_raw_os_error(rc as i32), path)),
        }
    }

    /// The share behind a drive letter that does not exist for this program. The letters that a
    /// user has assigned to shares are known neither to services nor to programs that run as
    /// administrator.
    pub fn behind_letter(path: &str) -> Option<String> {
        // SAFETY: no arguments.
        share_instead(path, unsafe { GetLogicalDrives() }, |l| crate::registry::of_user(&format!(r"Network\{l}"), "RemotePath"))
    }

    /// `drives` has a bit for every letter that exists.
    pub(super) fn share_instead(path: &str, drives: u32, share: impl Fn(&str) -> Option<String>) -> Option<String> {
        let (letter, rest) = path.trim().split_once(':')?;
        let [l] = letter.as_bytes() else { return None };
        if !l.is_ascii_alphabetic() || drives & (1 << (l.to_ascii_uppercase() - b'A')) != 0 {
            return None;
        }
        Some(format!("{}{rest}", share(letter)?.trim_end_matches('\\')))
    }

    #[derive(Debug, Clone, serde::Serialize)]
    pub struct Drive {
        /// Such as `E:\`
        pub path: String,
        pub label: String,
        pub serial: String,
        pub removable: bool,
        pub network: bool,
    }

    pub fn drives() -> Vec<Drive> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .filter_map(|i| {
                let path = format!("{}:\\", (b'A' + i) as char);
                let p = wide(&path);
                // SAFETY: `p` is null-terminated.
                let kind = unsafe { GetDriveTypeW(p.as_ptr()) };
                if !matches!(kind, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_REMOTE) {
                    return None;
                }
                let mut drive = Drive {
                    path,
                    label: String::new(),
                    serial: String::new(),
                    removable: kind == DRIVE_REMOVABLE,
                    network: kind == DRIVE_REMOTE,
                };
                if kind != DRIVE_REMOTE {
                    let mut label = [0u16; 261];
                    let mut serial = 0u32;
                    // SAFETY: buffers are valid for the stated lengths.
                    let ok = unsafe {
                        GetVolumeInformationW(
                            p.as_ptr(),
                            label.as_mut_ptr(),
                            label.len() as u32,
                            &mut serial,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            0,
                        )
                    };
                    if ok == 0 {
                        // SAFETY: no arguments. An empty card reader has no volume.
                        let _ = unsafe { GetLastError() };
                        return None;
                    }
                    drive.label = from_wide(&label);
                    drive.serial = format!("{serial:08X}");
                }
                Some(drive)
            })
            .collect()
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub fn free_space(_path: &Path) -> Option<u64> {
        None
    }
    pub fn hide(_path: &Path) {}
    pub fn supports_recycle_bin(_path: &Path) -> bool {
        true
    }
    pub fn copy_security(_from: &Path, _to: &Path) -> Result<()> {
        Ok(())
    }
    pub fn behind_letter(_path: &str) -> Option<String> {
        None
    }
    pub fn connect_share(_path: &str, _login: &str, _password: &str) -> Result<()> {
        Err(Error::other(text!("error.mount_first")))
    }
    #[derive(Debug, Clone, serde::Serialize)]
    pub struct Drive {
        pub path: String,
        pub label: String,
        pub serial: String,
        pub removable: bool,
        pub network: bool,
    }
    pub fn drives() -> Vec<Drive> {
        Vec::new()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::sys::share_instead;

    #[test]
    fn letters_of_shares_are_replaced_only_if_they_are_missing() {
        let share = |l: &str| l.eq_ignore_ascii_case("z").then(|| r"\\server\share\".to_string());
        let c_and_d = 0b1100;
        assert_eq!(share_instead(r" Z:\Photos ", c_and_d, share).as_deref(), Some(r"\\server\share\Photos"));
        assert_eq!(share_instead(r"z:\", c_and_d, share).as_deref(), Some(r"\\server\share\"));
        assert_eq!(share_instead(r"Z:\Photos", c_and_d | 1 << 25, share), None, "the letter exists");
        for other in [r"C:\Photos", r"Y:\Photos", r"\\server\share\x", r"\\?\Z:\x", "1:\\x", ""] {
            assert_eq!(share_instead(other, c_and_d, share), None, "{other}");
        }
    }
}
