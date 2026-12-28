//! What only the operating system knows about a folder or a file.

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// A program that keeps a file open but has not written to it for this time is not in the
/// middle of writing it. Editors and databases keep their files open all day.
const PATIENCE: Duration = Duration::from_secs(60);

/// Tells a folder from another one that has taken its place under the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderId(u64, u64);

/// `None` if there is no folder.
pub fn folder_id(path: &Path) -> Option<FolderId> {
    match sys::id(path) {
        Some(id) => Some(id),
        // Some file systems cannot tell. Then its existence has to do.
        None => fs::metadata(path).is_ok_and(|m| m.is_dir()).then_some(FolderId(0, 0)),
    }
}

/// Whether a program is still writing to this file, or keeps everybody else out of it.
///
/// Size and time do not show that: Windows gives a file its final size before the contents
/// arrive, and a slow program may pause for longer than anybody would wait.
pub fn is_being_written(path: &Path) -> bool {
    sys::is_being_written(path)
}

fn written_within(f: &File, time: Duration) -> bool {
    let Ok(written) = f.metadata().and_then(|m| m.modified()) else { return false };
    // The clock of a server may be ahead.
    SystemTime::now().duration_since(written).unwrap_or_else(|e| e.duration()) < time
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    const EVERYTHING: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

    pub fn id(path: &Path) -> Option<FolderId> {
        let mut o = OpenOptions::new();
        // Without any access to the contents this gets in nobody's way.
        let f = o.access_mode(0).share_mode(EVERYTHING).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
        // SAFETY: all of its fields are plain numbers.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is open and `info` is a valid out pointer.
        let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } != 0;
        let number = (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64;
        (ok && info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0)
            .then_some(FolderId(info.dwVolumeSerialNumber as u64, number))
    }

    pub fn is_being_written(path: &Path) -> bool {
        let open = |share| OpenOptions::new().read(true).share_mode(share).open(path);
        let in_use = |e: &io::Error| {
            matches!(e.raw_os_error().map(|c| c as u32), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION))
        };
        // Asking that nobody else may write fails as long as somebody can.
        match open(FILE_SHARE_READ | FILE_SHARE_DELETE) {
            Err(e) if in_use(&e) => match open(EVERYTHING) {
                Ok(f) => written_within(&f, PATIENCE),
                Err(e) => in_use(&e),
            },
            _ => false,
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    pub fn id(path: &Path) -> Option<FolderId> {
        let m = fs::metadata(path).ok().filter(|m| m.is_dir())?;
        Some(FolderId(m.dev(), m.ino()))
    }

    /// Nothing tells whether a file is open. One that was written this very moment may be.
    pub fn is_being_written(path: &Path) -> bool {
        const MOMENT: Duration = Duration::from_secs(3);
        File::open(path).is_ok_and(|f| written_within(&f, MOMENT.min(PATIENCE)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_took_the_place_of_another_is_noticed() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        assert_eq!(folder_id(&a), None);
        fs::create_dir(&a).unwrap();
        let first = folder_id(&a).unwrap();
        fs::write(a.join("file"), "x").unwrap();
        assert_eq!(folder_id(&a), Some(first), "what is inside does not matter");
        fs::rename(&a, &b).unwrap();
        fs::create_dir(&a).unwrap();
        assert_ne!(folder_id(&a), Some(first));
        assert_eq!(folder_id(&b), Some(first));
        assert_eq!(folder_id(&a.join("file")), None);
        fs::write(a.join("file"), "x").unwrap();
        assert_eq!(folder_id(&a.join("file")), None, "a file is not a folder");
    }

    #[cfg(windows)]
    #[test]
    fn files_in_the_making_are_recognized() {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("f");
        assert!(!is_being_written(&p), "there is none");
        for share in [0, 1, 7] {
            let mut f = OpenOptions::new().write(true).create(true).truncate(true).share_mode(share).open(&p).unwrap();
            f.set_len(1 << 20).unwrap();
            f.write_all(b"beginning").unwrap();
            assert!(is_being_written(&p), "share mode {share}");
            drop(f);
            assert!(!is_being_written(&p), "closed, share mode {share}");
        }
        // Reading is no problem.
        let reader = File::open(&p).unwrap();
        assert!(!is_being_written(&p));
        drop(reader);
        // Open since long ago, but nobody writes.
        let idle = OpenOptions::new().write(true).open(&p).unwrap();
        idle.set_modified(SystemTime::now() - PATIENCE * 2).unwrap();
        assert!(!is_being_written(&p));
    }
}
