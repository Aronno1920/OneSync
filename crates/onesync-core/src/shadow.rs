//! Files that another program has locked, read from a shadow copy.
//!
//! A shadow copy shows a whole volume as it was at one moment, while everybody goes on working
//! with it. Windows makes it within seconds, but only for administrators. OneSync asks for one
//! when the first locked file turns up, at most one per volume and run, and gives it back at the
//! end. If the program is killed, Windows keeps it until the computer starts again. Therefore a
//! file that is locked by this program names it, and the next start removes those whose program
//! is gone.
//!
//! The file in it looks as it would after a power failure at that moment. Programs that lock
//! their files are prepared for that.

use crate::background::Borrowed;
use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::locks::ProcessLock;
use crate::storage::local::LocalStorage;
use crate::storage::Control;
use crate::text;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A locked file that is younger is probably being written for the first time, for example by
/// a program that copies it there. Half of it is of no use to anybody.
const YOUNG: Duration = Duration::from_secs(60 * 60);

/// Beginning of the names of the files that name shadow copies.
const MARK: &str = "shadow-";

/// The shadow copies of a run, by volume. `None` where Windows did not make one.
pub struct Shadows {
    /// Where they are written down.
    locks: PathBuf,
    made: Mutex<Vec<(String, Option<Source>)>>,
}

/// Whoever has made it.
enum Source {
    Own(Shadow),
    Borrowed(Borrowed),
}

/// Why there is no shadow copy.
pub struct Refused {
    pub why: Text,
    /// Another program may have more rights.
    pub rights: bool,
}

/// Asks a program that may have more rights for a shadow copy of a volume. `None` if there is no
/// such program.
pub type Lender<'a> = &'a dyn Fn(&str) -> Result<Option<std::result::Result<Borrowed, Text>>>;

/// What came of looking for a folder in a shadow copy.
pub enum Found {
    Here(LocalStorage),
    /// There is none, and this is why. Said once per volume.
    Refused(Text),
    /// There is none, as is known already or goes without saying.
    Nowhere,
}

impl Shadows {
    pub fn new(locks: PathBuf) -> Self {
        Self { locks, made: Mutex::default() }
    }

    /// The folder as it is in the shadow copy of its volume, which is made if necessary.
    pub fn find(&self, folder: &Path, ctl: &Control, lender: Lender) -> Result<Found> {
        let Some((volume, rest)) = sys::locate(folder) else { return Ok(Found::Nowhere) };
        // Whoever needs the same one waits here until it is ready.
        let mut made = self.made.lock();
        ctl.check()?;
        let at = match made.iter().position(|(v, _)| *v == volume) {
            Some(at) => at,
            None => {
                let (shadow, refused) = match Shadow::make(&volume, &self.locks, ctl)? {
                    Ok(s) => (Some(Source::Own(s)), None),
                    Err(r) => match if r.rights { lender(&volume)? } else { None } {
                        Some(Ok(b)) => (Some(Source::Borrowed(b)), None),
                        Some(Err(why)) => (None, Some(why)),
                        None => (None, Some(r.why)),
                    },
                };
                made.push((volume, shadow));
                if let Some(why) = refused {
                    return Ok(Found::Refused(why));
                }
                made.len() - 1
            }
        };
        match &made[at].1 {
            Some(s) => {
                let device = match s {
                    Source::Own(s) => s.device(),
                    Source::Borrowed(b) => b.device(),
                };
                Ok(Found::Here(LocalStorage::new(&format!(r"{device}\{rest}"))?))
            }
            None => Ok(Found::Nowhere),
        }
    }
}

/// Whether this is the name of a volume as Windows uses it, and nothing else.
pub fn is_volume(name: &str) -> bool {
    name.strip_prefix(r"\\?\Volume{").and_then(|n| n.strip_suffix('}')).is_some_and(|n| n.len() == 36 && uuid::Uuid::parse_str(n).is_ok())
}

/// The file has existed for a while, so what is in it should be worth having.
pub fn is_settled(file: &Path) -> bool {
    let created = std::fs::metadata(file).and_then(|m| m.created());
    // A time in the future says nothing about the age.
    created.is_ok_and(|t| SystemTime::now().duration_since(t).map_or(true, |age| age >= YOUNG))
}

/// Remove the shadow copies of programs that did not come to their end. Takes no time if there are
/// none, and does not wait for Windows otherwise.
pub fn clean_up(locks: PathBuf) -> Option<std::thread::JoinHandle<()>> {
    let all = std::fs::read_dir(&locks).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok());
    let marked = |name: String| name.strip_suffix(".lock").filter(|n| n.starts_with(MARK)).map(String::from);
    let names: Vec<String> = all.filter_map(marked).collect();
    (!names.is_empty()).then(|| {
        std::thread::spawn(move || {
            for name in names {
                // Whoever still needs it has locked the file.
                let Ok(lock) = ProcessLock::acquire(&locks, &name) else { continue };
                let gone = sys::remove(&name[MARK.len()..]);
                drop(lock);
                if gone {
                    let _ = std::fs::remove_file(locks.join(format!("{name}.lock")));
                }
            }
        })
    })
}

#[cfg(test)]
pub(crate) use sys::locate;
pub use sys::Shadow;

#[cfg(windows)]
mod sys {
    use super::*;
    use std::ffi::c_void;
    use std::fs::File;
    use std::mem::{transmute, zeroed};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::thread::JoinHandle;
    use windows_sys::core::{GUID, HRESULT};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    const E_ACCESSDENIED: HRESULT = 0x8007_0005_u32 as i32;
    const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
    const NOT_FOUND: HRESULT = 0x8004_2308_u32 as i32;
    /// Another program is just making one.
    const IN_PROGRESS: HRESULT = 0x8004_2316_u32 as i32;
    /// The volume had too much to do at that moment.
    const FLUSH_TIMEOUT: HRESULT = 0x8004_2313_u32 as i32;
    const HOLD_TIMEOUT: HRESULT = 0x8004_2314_u32 as i32;
    const FINISHED: HRESULT = 0x0004_230A;
    /// For reading files, without asking other programs to prepare for it. It exists as long
    /// as somebody holds on to it.
    const FILE_SHARE_BACKUP: i32 = 0x10;
    const EVERY_KIND: i32 = -1;
    const PATIENCE: u32 = 20;

    /// The volume that a folder is on, `\\?\Volume{…}`, and the way to the folder from there.
    /// Links are followed, because in a shadow copy they would lead out of it again. `None` for
    /// everything that is not on a disk of this computer.
    pub fn locate(folder: &Path) -> Option<(String, String)> {
        let dir = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .ok()?;
        let mut buf = vec![0u16; 32768];
        // SAFETY: an open handle, and a buffer of the stated length.
        let len = unsafe { GetFinalPathNameByHandleW(dir.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_GUID) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let path = String::from_utf16(&buf[..len]).ok()?;
        let end = path.starts_with(r"\\?\Volume{").then(|| path.find(r"}\"))??;
        Some((path[..=end].to_string(), path[end + 2..].to_string()))
    }

    /// Exists as long as this does.
    pub struct Shadow {
        device: String,
        end: Option<Sender<()>>,
        keeper: Option<JoinHandle<()>>,
    }

    impl Shadow {
        /// The inner error says why Windows does not make one.
        pub fn make(volume: &str, locks: &Path, ctl: &Control) -> Result<std::result::Result<Self, Refused>> {
            let (tell, told) = channel();
            let (end, ended) = channel();
            let (volume, locks) = (format!(r"{volume}\"), locks.to_path_buf());
            // It belongs to one thread from beginning to end, whatever the threads that ask for
            // it do about COM.
            let keeper = std::thread::Builder::new().name("shadow copy".into()).spawn(move || keep(&volume, &locks, &tell, &ended));
            let keeper = keeper.map_err(|e| Error::io(e, "shadow copy"))?;
            loop {
                match told.recv_timeout(Duration::from_millis(100)) {
                    Ok(Ok(device)) => return Ok(Ok(Self { device, end: Some(end), keeper: Some(keeper) })),
                    Ok(Err(code)) => return Ok(Err(reason(code))),
                    Err(RecvTimeoutError::Disconnected) => return Err(Error::other(text!("error.internal"))),
                    // If somebody gives up, the thread finds nobody to tell and removes it.
                    Err(RecvTimeoutError::Timeout) => ctl.check()?,
                }
            }
        }

        pub fn device(&self) -> &str {
            &self.device
        }
    }

    impl Drop for Shadow {
        fn drop(&mut self) {
            drop(self.end.take());
            if let Some(k) = self.keeper.take() {
                let _ = k.join();
            }
        }
    }

    fn reason(code: HRESULT) -> Refused {
        match code {
            E_ACCESSDENIED => Refused { why: text!("error.shadow_rights"), rights: true },
            _ => Refused { why: text!("error.shadow_refused", code = format!("0x{code:08X}")), rights: false },
        }
    }

    /// COM on this thread, as long as this exists.
    struct Com(bool);
    impl Com {
        fn new() -> Self {
            // SAFETY: matched by the call in `drop` if it has succeeded.
            Self(unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) } >= 0)
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: see above. Everything that was made in the meantime is gone.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Remembers a shadow copy as long as it exists, also if the program is killed.
    struct Note(Option<ProcessLock>, PathBuf);
    impl Note {
        fn write(locks: &Path, id: &GUID) -> std::result::Result<Self, HRESULT> {
            let name = format!("{MARK}{:032x}", number(id));
            // Nobody else knows this name, so only a full disk or missing rights prevent it.
            let lock = ProcessLock::acquire(locks, &name).map_err(|_| E_FAIL)?;
            Ok(Self(Some(lock), locks.join(format!("{name}.lock"))))
        }
    }
    impl Drop for Note {
        fn drop(&mut self) {
            self.0 = None;
            let _ = std::fs::remove_file(&self.1);
        }
    }

    fn number(id: &GUID) -> u128 {
        (id.data1 as u128) << 96 | (id.data2 as u128) << 80 | (id.data3 as u128) << 64 | u64::from_be_bytes(id.data4) as u128
    }

    /// Remove a shadow copy that this program has made earlier. Returns whether it is gone.
    pub fn remove(id: &str) -> bool {
        let Ok(id) = u128::from_str_radix(id, 16) else { return false };
        let _com = Com::new();
        let result = Service::connect().and_then(|s| s.delete(GUID::from_u128(id)));
        matches!(result, Ok(()) | Err(NOT_FOUND))
    }

    /// Make a shadow copy, tell where it is, and hold on to it until nobody needs it any more.
    fn keep(volume: &str, locks: &Path, tell: &Sender<std::result::Result<String, HRESULT>>, ended: &Receiver<()>) {
        let _com = Com::new();
        for attempt in 1.. {
            match Service::connect().and_then(|s| s.freeze(volume, locks).map(|(device, note)| (s, device, note))) {
                Err(IN_PROGRESS | FLUSH_TIMEOUT | HOLD_TIMEOUT) if attempt < PATIENCE => {
                    std::thread::sleep(Duration::from_secs(1));
                }
                Err(code) => {
                    let _ = tell.send(Err(code));
                    break;
                }
                Ok((service, device, note)) => {
                    if tell.send(Ok(device)).is_ok() {
                        // Nobody sends anything. It ends when the other side is gone.
                        let _ = ended.recv();
                    }
                    // The shadow copy disappears with it, and after that nobody has to know it.
                    drop(service);
                    drop(note);
                    break;
                }
            }
        }
    }

    type Object = *mut *const *const c_void;

    /// A function of a COM object by its position.
    ///
    /// # Safety
    /// `F` has to be the type of the function at that position, and `object` has to exist.
    unsafe fn method<F: Copy>(object: Object, position: usize) -> F {
        const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
        // SAFETY: as the caller promises. A function pointer is as large as any other.
        unsafe { std::mem::transmute_copy::<*const c_void, F>(&*(*object).add(position)) }
    }

    /// # Safety
    /// `object` must exist and must not be used afterwards.
    unsafe fn release(object: Object) {
        // SAFETY: every COM object has this function at this position.
        unsafe { method::<unsafe extern "system" fn(Object) -> u32>(object, 2)(object) };
    }

    fn check(code: HRESULT) -> std::result::Result<(), HRESULT> {
        if code < 0 { Err(code) } else { Ok(()) }
    }

    /// `IVssBackupComponents` of the Volume Shadow Copy Service. `windows-sys` does not know it.
    /// The positions are those in `vsbackup.h`.
    struct Service {
        object: Object,
        free: unsafe extern "system" fn(*mut Properties),
    }

    /// `VSS_SNAPSHOT_PROP`
    #[repr(C)]
    struct Properties {
        snapshot: GUID,
        set: GUID,
        count: i32,
        device: *mut u16,
        names: [*mut u16; 5],
        provider: GUID,
        attributes: i32,
        created: i64,
        status: i32,
    }

    impl Service {
        fn connect() -> std::result::Result<Self, HRESULT> {
            let name: Vec<u16> = "vssapi.dll\0".encode_utf16().collect();
            // SAFETY: both functions have these types in `vsbackup.h`. The library stays loaded.
            unsafe {
                let library = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                let find = |name: &'static [u8]| match library.is_null() {
                    true => None,
                    false => GetProcAddress(library, name.as_ptr()),
                };
                let missing = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32 & 0xFFFF | 0x8007_0000;
                let create = find(b"CreateVssBackupComponentsInternal\0").ok_or(missing as i32)?;
                let free = find(b"VssFreeSnapshotPropertiesInternal\0").ok_or(missing as i32)?;
                let create: unsafe extern "system" fn(*mut Object) -> HRESULT = transmute(create);
                let mut object: Object = null_mut();
                check(create(&mut object))?;
                Ok(Self { object, free: transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(*mut Properties)>(free) })
            }
        }

        /// The kind of shadow copies that this is about. Comes first.
        fn prepare(&self, kind: i32) -> std::result::Result<(), HRESULT> {
            const INITIALIZE_FOR_BACKUP: usize = 5;
            const SET_CONTEXT: usize = 35;
            let o = self.object;
            // SAFETY: the types are those in `vsbackup.h`.
            unsafe {
                check(method::<unsafe extern "system" fn(Object, *const u16) -> HRESULT>(o, INITIALIZE_FOR_BACKUP)(o, null()))?;
                check(method::<unsafe extern "system" fn(Object, i32) -> HRESULT>(o, SET_CONTEXT)(o, kind))
            }
        }

        fn delete(&self, id: GUID) -> std::result::Result<(), HRESULT> {
            const DELETE_SNAPSHOTS: usize = 39;
            const ONE_SNAPSHOT: i32 = 3;
            self.prepare(EVERY_KIND)?;
            type Delete = unsafe extern "system" fn(Object, GUID, i32, i32, *mut i32, *mut GUID) -> HRESULT;
            // SAFETY: the types are those in `vsbackup.h`, and all pointers are valid during the call.
            unsafe {
                let (mut deleted, mut kept): (i32, GUID) = (0, zeroed());
                check(method::<Delete>(self.object, DELETE_SNAPSHOTS)(self.object, id, ONE_SNAPSHOT, 1, &mut deleted, &mut kept))
            }
        }

        /// Returns the name of the device that shows the volume as it is now.
        fn freeze(&self, volume: &str, locks: &Path) -> std::result::Result<(String, Note), HRESULT> {
            const START_SNAPSHOT_SET: usize = 36;
            const ADD_TO_SNAPSHOT_SET: usize = 37;
            const DO_SNAPSHOT_SET: usize = 38;
            const GET_SNAPSHOT_PROPERTIES: usize = 42;
            let volume: Vec<u16> = volume.encode_utf16().chain([0]).collect();
            let o = self.object;
            self.prepare(FILE_SHARE_BACKUP)?;
            // SAFETY: the types are those in `vsbackup.h`, all pointers are valid during the
            // calls, and the string is null-terminated.
            unsafe {
                let (mut set, mut id): (GUID, GUID) = (zeroed(), zeroed());
                check(method::<unsafe extern "system" fn(Object, *mut GUID) -> HRESULT>(o, START_SNAPSHOT_SET)(o, &mut set))?;
                type Add = unsafe extern "system" fn(Object, *const u16, GUID, *mut GUID) -> HRESULT;
                check(method::<Add>(o, ADD_TO_SNAPSHOT_SET)(o, volume.as_ptr(), zeroed(), &mut id))?;
                // Before it exists, so that it is never unknown.
                let note = Note::write(locks, &id)?;
                let mut work: Object = null_mut();
                check(method::<unsafe extern "system" fn(Object, *mut Object) -> HRESULT>(o, DO_SNAPSHOT_SET)(o, &mut work))?;
                wait_for(work)?;
                let mut p: Properties = zeroed();
                type Get = unsafe extern "system" fn(Object, GUID, *mut Properties) -> HRESULT;
                check(method::<Get>(o, GET_SNAPSHOT_PROPERTIES)(o, id, &mut p))?;
                let len = (0..).take_while(|n| *p.device.add(*n) != 0).count();
                let device = String::from_utf16_lossy(std::slice::from_raw_parts(p.device, len));
                (self.free)(&mut p);
                Ok((device, note))
            }
        }
    }

    impl Drop for Service {
        fn drop(&mut self) {
            // SAFETY: nobody else has this object. The shadow copy disappears with it.
            unsafe { release(self.object) };
        }
    }

    /// Wait for an `IVssAsync` and release it.
    ///
    /// # Safety
    /// `work` must be one, and must not be used afterwards.
    unsafe fn wait_for(work: Object) -> std::result::Result<(), HRESULT> {
        const WAIT: usize = 4;
        const QUERY_STATUS: usize = 5;
        const FOREVER: u32 = u32::MAX;
        let mut result: HRESULT = 0;
        // SAFETY: the types are those in `vss.h`.
        unsafe {
            let waited = method::<unsafe extern "system" fn(Object, u32) -> HRESULT>(work, WAIT)(work, FOREVER);
            type Query = unsafe extern "system" fn(Object, *mut HRESULT, *mut i32) -> HRESULT;
            let asked = method::<Query>(work, QUERY_STATUS)(work, &mut result, null_mut());
            release(work);
            check(waited)?;
            check(asked)?;
        }
        // Everything else means that there is no shadow copy.
        if result == FINISHED { Ok(()) } else { Err(result) }
    }
}

/// Other systems do not lock files in this way.
#[cfg(not(windows))]
mod sys {
    use super::*;

    pub enum Shadow {}

    pub fn locate(_folder: &Path) -> Option<(String, String)> {
        None
    }

    pub fn remove(_id: &str) -> bool {
        true
    }

    impl Shadow {
        pub fn make(_volume: &str, _locks: &Path, _ctl: &Control) -> Result<std::result::Result<Self, Refused>> {
            Err(Error::other(text!("error.internal")))
        }
        pub fn device(&self) -> &str {
            match *self {}
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    const NOBODY: Lender = &|_| Ok(None);

    #[test]
    fn a_folder_is_found_on_its_volume() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Ordner ß")).unwrap();
        let (volume, rest) = sys::locate(&dir.path().join("Ordner ß")).unwrap();
        assert!(volume.starts_with(r"\\?\Volume{") && volume.ends_with('}'), "{volume}");
        assert!(rest.ends_with(r"\Ordner ß") && !rest.starts_with('\\'), "{rest}");
        assert!(Path::new(&format!(r"{volume}\{rest}")).is_dir());
        assert!(sys::locate(&dir.path().join("missing")).is_none());
        assert!(is_volume(&volume));
        for bad in [r"C:\", r"\\server\share", r"\\?\Volume{}", &format!(r"{volume}\x"), &volume.replace('-', "")] {
            assert!(!is_volume(bad), "{bad}");
        }
    }

    #[test]
    fn a_new_file_is_not_settled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        File::create(&path).unwrap();
        assert!(!is_settled(&path) && !is_settled(&dir.path().join("missing")));
    }

    /// Without administrator rights, this can only test that it is refused.
    #[test]
    fn a_shadow_copy_shows_what_was_there() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.txt");
        let mut f = OpenOptions::new().create(true).truncate(true).write(true).share_mode(0).open(&path).unwrap();
        f.write_all(b"before").unwrap();
        let (shadows, ctl) = (Shadows::new(dir.path().join("locks")), Control::default());
        let there = match shadows.find(dir.path(), &ctl, NOBODY).unwrap() {
            Found::Here(s) => s,
            Found::Refused(why) => {
                assert_eq!(why.to_string(), text!("error.shadow_rights").to_string());
                assert!(matches!(shadows.find(dir.path(), &ctl, NOBODY), Ok(Found::Nowhere)), "said only once");
                return;
            }
            Found::Nowhere => panic!("a local folder"),
        };
        f.write_all(b" and after").unwrap();
        assert!(matches!(LocalStorage::new(dir.path().to_str().unwrap()).unwrap().read("locked.txt", None, &ctl), Err(Error::Locked(_))));
        let mut text = String::new();
        there.read("locked.txt", None, &ctl).unwrap().data.read_to_string(&mut text).unwrap();
        assert_eq!(text, "before");
        let Found::Here(again) = shadows.find(dir.path(), &ctl, NOBODY).unwrap() else { panic!("it is there") };
        assert_eq!(again.display(), there.display(), "one per volume");
        drop(shadows);
        assert!(there.read("locked.txt", None, &ctl).is_err(), "it is gone");
        assert_eq!(std::fs::read_dir(dir.path().join("locks")).unwrap().count(), 0);
    }

    /// The other program of the next test. It dies with a shadow copy.
    #[test]
    #[ignore = "started by the next test"]
    fn dies() {
        let Some(dir) = std::env::var_os("ONESYNC_DIES_IN").map(PathBuf::from) else { return };
        let shadows = Shadows::new(dir.join("locks"));
        let found = shadows.find(&dir, &Control::default(), NOBODY);
        if let Ok(Found::Here(there)) = &found {
            std::fs::write(dir.join("device"), there.display()).unwrap();
        }
        std::process::abort();
    }

    #[test]
    fn the_next_start_removes_what_a_dead_program_has_left() {
        let dir = tempfile::tempdir().unwrap();
        let locks = dir.path().join("locks");
        assert!(clean_up(locks.clone()).is_none(), "nothing to do");
        let mut dead = std::process::Command::new(std::env::current_exe().unwrap());
        dead.args(["--exact", "shadow::tests::dies", "--ignored"]).env("ONESYNC_DIES_IN", dir.path());
        assert!(!dead.output().unwrap().status.success());
        let Ok(device) = std::fs::read_to_string(dir.path().join("device")) else {
            // Without administrator rights, there is no shadow copy.
            assert_eq!(std::fs::read_dir(&locks).map_or(0, |d| d.count()), 0);
            return;
        };
        let left = std::fs::read_dir(&locks).unwrap().count();
        println!("left behind: {left}, still readable: {}", Path::new(&device).exists());
        assert_eq!(left, 1);
        // One that somebody still needs stays.
        let name = std::fs::read_dir(&locks).unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
        let needed = ProcessLock::acquire(&locks, name.trim_end_matches(".lock")).unwrap();
        clean_up(locks.clone()).unwrap().join().unwrap();
        assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 1);
        drop(needed);
        clean_up(locks.clone()).unwrap().join().unwrap();
        assert!(!Path::new(&device).exists() && std::fs::read_dir(&locks).unwrap().count() == 0);
    }
}
