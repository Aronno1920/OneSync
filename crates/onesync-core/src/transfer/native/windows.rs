//! What Windows offers for moving files. Everything unsafe about transfers is in this file.

use super::{Seen, Whole};
use crate::error::{Error, Result};
use crate::storage::Control;
use crate::transfer::facts::{Medium, Place, Share};
use crate::transfer::parts::Buffer;
use blake3::{Hash, Hasher};
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Wdk::Storage::FileSystem::{FileAllInformation, NtFlushBuffersFileEx, NtQueryInformationFile, FILE_ALL_INFORMATION};
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::SystemServices::FILE_SUPPORTS_BLOCK_REFCOUNTING;
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// 1970-01-01 in units of 100 ns since 1601-01-01.
const EPOCH: i64 = 116_444_736_000_000_000;
/// The capability of an SMB server to use several connections (MS-SMB2, 2.2.4).
const SMB2_GLOBAL_CAP_MULTI_CHANNEL: u32 = 0x8;
const WNNC_NET_SMB: u32 = 0x0002_0000;
/// Files whose contents are stored in a special way, which only the system copies correctly.
const SPECIAL: u32 = FILE_ATTRIBUTE_REPARSE_POINT
    | FILE_ATTRIBUTE_ENCRYPTED
    | FILE_ATTRIBUTE_COMPRESSED
    | FILE_ATTRIBUTE_SPARSE_FILE
    | FILE_ATTRIBUTE_INTEGRITY_STREAM
    | FILE_ATTRIBUTE_OFFLINE
    | FILE_ATTRIBUTE_RECALL_ON_OPEN
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
/// Attributes that a copy takes over from its original.
const COPIED: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

fn wide(p: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    p.as_ref().encode_wide().chain([0]).collect()
}

fn from_wide(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())])
}

/// Names the file without the `\\?\` that nobody typed.
fn failed(e: io::Error, path: &Path) -> Error {
    Error::io(e, path.display().to_string().trim_start_matches(r"\\?\"))
}

fn handle(f: &File) -> HANDLE {
    f.as_raw_handle() as HANDLE
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- handles

fn basic(f: &File) -> io::Result<FILE_BASIC_INFO> {
    let mut b = FILE_BASIC_INFO::default();
    // SAFETY: the buffer has the type and size that belong to this class.
    check(unsafe {
        GetFileInformationByHandleEx(handle(f), FileBasicInfo, &mut b as *mut _ as *mut c_void, size_of::<FILE_BASIC_INFO>() as u32)
    })?;
    Ok(b)
}

fn seen(size: u64, b: &FILE_BASIC_INFO) -> Seen {
    Seen { size, mtime: (b.LastWriteTime - EPOCH) * 100, attrs: b.FileAttributes }
}

/// Size, time and attributes through an open handle.
pub fn look(f: &File) -> io::Result<Seen> {
    let mut size = 0i64;
    // SAFETY: valid handle and out pointer.
    check(unsafe { GetFileSizeEx(handle(f), &mut size) })?;
    Ok(seen(size as u64, &basic(f)?))
}

/// Everything about a file in one question, and whether it has parts that only the copy
/// function of the system would take along.
fn look_closely(f: &File) -> io::Result<(Seen, bool)> {
    #[repr(C)]
    struct Buffer {
        info: FILE_ALL_INFORMATION,
        rest_of_name: [u16; 512],
    }
    // SAFETY: all-zero is valid for these plain structures. The system writes at most the given
    // length; a name that does not fit is cut off, which it reports as a warning.
    let (status, all) = unsafe {
        let mut b: Buffer = zeroed();
        let mut io: IO_STATUS_BLOCK = zeroed();
        let status = NtQueryInformationFile(handle(f), &mut io, &mut b as *mut _ as *mut c_void, size_of::<Buffer>() as u32, FileAllInformation);
        (status, b.info)
    };
    const NAME_CUT_OFF: i32 = 0x8000_0005u32 as i32;
    if status < 0 && status != NAME_CUT_OFF {
        return Ok((look(f)?, true));
    }
    let b = &all.BasicInformation;
    let seen = Seen {
        size: all.StandardInformation.EndOfFile as u64,
        mtime: (b.LastWriteTime - EPOCH) * 100,
        attrs: b.FileAttributes,
    };
    let special = b.FileAttributes & SPECIAL != 0 || all.EaInformation.EaSize != 0 || has_streams(f);
    Ok((seen, special))
}

/// Whether the file has alternate data streams.
fn has_streams(f: &File) -> bool {
    let mut buf = [0u64; 64];
    // SAFETY: the buffer is aligned for `FILE_STREAM_INFO` and has the stated size.
    let ok = unsafe {
        GetFileInformationByHandleEx(handle(f), FileStreamInfo, buf.as_mut_ptr() as *mut c_void, size_of_val(&buf) as u32)
    };
    if ok != 0 {
        // SAFETY: the system has filled in at least one entry.
        return unsafe { (*(buf.as_ptr() as *const FILE_STREAM_INFO)).NextEntryOffset != 0 };
    }
    // End of file: no stream at all. Invalid parameter or function: FAT and similar.
    !matches!(io::Error::last_os_error().raw_os_error(), Some(38 | 87 | 1 | 50))
}

/// Apply the time and attributes of the original to a finished copy.
pub fn dress(f: &File, like: &Seen) -> io::Result<()> {
    let b = FILE_BASIC_INFO {
        LastWriteTime: like.mtime / 100 + EPOCH,
        FileAttributes: (like.attrs & COPIED) | FILE_ATTRIBUTE_ARCHIVE,
        // Zero leaves the other times as they are.
        ..Default::default()
    };
    // SAFETY: the buffer has the type and size that belong to this class.
    check(unsafe {
        SetFileInformationByHandle(handle(f), FileBasicInfo, &b as *const _ as *const c_void, size_of::<FILE_BASIC_INFO>() as u32)
    })
}

/// The same for a copy that is not open, and give it the right size.
pub fn dress_path(path: &Path, like: &Seen) -> io::Result<()> {
    let f = File::options().access_mode(GENERIC_READ | GENERIC_WRITE).share_mode(SHARE_ALL).open(path)?;
    if f.metadata()?.len() != like.size {
        f.set_len(like.size)?;
    }
    dress(&f, like)
}

/// Open a finished copy again, to hand it to the disk and to give it its final name.
pub fn open_copy(path: &Path) -> io::Result<Whole> {
    let open = || File::options().access_mode(GENERIC_READ | GENERIC_WRITE | DELETE).share_mode(SHARE_ALL).open(path);
    let file = match open() {
        // Read-only, like its original.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let look_only = File::options().access_mode(FILE_READ_ATTRIBUTES).share_mode(SHARE_ALL).open(path)?;
            let before = look(&look_only)?;
            make_writable(path);
            let f = open()?;
            dress(&f, &before)?;
            f
        }
        other => other?,
    };
    let seen = look(&file)?;
    Ok(Whole { file, seen })
}

/// Clear the read-only flag, which would otherwise block replacing or deleting.
#[allow(clippy::permissions_set_readonly_false)]
pub fn make_writable(path: &Path) {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        let mut p = md.permissions();
        if p.readonly() {
            p.set_readonly(false);
            let _ = std::fs::set_permissions(path, p);
        }
    }
}

/// Wait until the contents of all these files, which are on one volume, are really stored.
pub fn flush_all(files: &[&File]) -> io::Result<()> {
    const FLUSH_FLAGS_NO_SYNC: u32 = 2;
    let Some((last, others)) = files.split_last() else { return Ok(()) };
    for f in others {
        // Hands everything to the disk, but does not wait until it has emptied its own cache.
        // The last file does that for all of them.
        // SAFETY: valid handle and out pointer; this function takes no parameters.
        let status = unsafe {
            let mut io: IO_STATUS_BLOCK = zeroed();
            NtFlushBuffersFileEx(handle(f), FLUSH_FLAGS_NO_SYNC, null(), 0, &mut io)
        };
        if status < 0 {
            f.sync_all()?;
        }
    }
    last.sync_all()
}

/// Checksum of what the disk returns, not of what the operating system remembers.
pub fn hash_stored(path: &Path, buf: &mut Buffer, ctl: &Control) -> Result<Hash> {
    let file = PartFile::open_source(path, true).map_err(|e| failed(e, path))?;
    let mut hash = Hasher::new();
    let mut at = 0;
    loop {
        ctl.check()?;
        let piece = buf.all();
        let n = file.read_at(at, piece).map_err(|e| failed(e, path))?;
        hash.update(&piece[..n]);
        at += n as u64;
        if n < piece.len() {
            return Ok(hash.finalize());
        }
    }
}

/// Give a finished copy its final name. Without `replace` this fails if the name is taken, so
/// nothing can be overwritten that appeared in the last moment.
pub fn publish(file: &File, from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    if replace {
        make_writable(to);
        // Also replaces files that others have open, if they allow that.
        std::fs::rename(from, to)
    } else {
        rename_open(file, to)
    }
}

/// Rename without ever replacing a file that is there already.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (a, b) = (wide(from), wide(to));
    // SAFETY: both paths are null-terminated.
    check(unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) })
}

fn rename_open(f: &File, to: &Path) -> io::Result<()> {
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = offset + (name.len() + 1) * 2;
    let mut buf = vec![0u64; size.div_ceil(8)];
    // SAFETY: the buffer is aligned for `FILE_RENAME_INFO`, zeroed (so nothing gets replaced),
    // and has room for the name and its terminator behind the fixed part.
    check(unsafe {
        let info = buf.as_mut_ptr() as *mut FILE_RENAME_INFO;
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), (buf.as_mut_ptr() as *mut u8).add(offset) as *mut u16, name.len());
        SetFileInformationByHandle(handle(f), FileRenameInfo, buf.as_ptr() as *const c_void, size as u32)
    })
}

// ---------------------------------------------------------------- methods

/// Read a small file and write it under a temporary name, with one handle for each. `None` if
/// the file has parts or properties that need the copy function of the system.
pub fn copy_whole(from: &Path, to: &Path, expected: &Seen, buf: &mut Vec<u8>, ctl: &Control) -> Result<Option<Whole>> {
    ctl.check()?;
    let mut src = File::options()
        .access_mode(GENERIC_READ)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(from)
        .map_err(|e| failed(e, from))?;
    let (before, special) = look_closely(&src).map_err(|e| failed(e, from))?;
    if special || !before.same_version(expected) {
        return Ok(None);
    }
    buf.clear();
    // One byte more than expected, to notice a file that is growing.
    buf.reserve_exact(before.size as usize + 1);
    Read::by_ref(&mut src).take(before.size + 1).read_to_end(buf).map_err(|e| failed(e, from))?;
    let after = look(&src).map_err(|e| failed(e, from))?;
    if buf.len() as u64 != before.size || !after.same_version(&before) {
        return Err(Error::Stale(from.display().to_string().trim_start_matches(r"\\?\").into()));
    }
    write_whole(to, buf, &before).map(Some).map_err(|e| failed(e, to))
}

/// Write a small file under a temporary name. Nothing is left of it if that fails.
pub fn write_whole(to: &Path, data: &[u8], like: &Seen) -> io::Result<Whole> {
    let mut dst = File::options()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(SHARE_ALL)
        .open(to)?;
    match dst.write_all(data).and_then(|()| dress(&dst, like)).and_then(|()| look(&dst)) {
        Ok(seen) => Ok(Whole { file: dst, seen }),
        Err(e) => {
            drop(dst);
            let _ = std::fs::remove_file(to);
            Err(e)
        }
    }
}

struct Progress<'a> {
    ctl: &'a Control,
    seen: u64,
}

unsafe extern "system" fn on_progress(
    _total: i64,
    transferred: i64,
    _stream_size: i64,
    _stream_transferred: i64,
    _stream: u32,
    _reason: u32,
    _source: HANDLE,
    _dest: HANDLE,
    data: *const c_void,
) -> COPYPROGRESSROUTINE_PROGRESS {
    // SAFETY: `data` is the `Progress` that `copy_system` keeps alive for the whole call, and
    // the system never runs the callback concurrently.
    let p = &mut *(data as *mut Progress);
    let now = transferred.max(0) as u64;
    let more = now.saturating_sub(p.seen);
    p.seen = now;
    if p.ctl.pace(more).is_err() {
        PROGRESS_CANCEL
    } else {
        PROGRESS_CONTINUE
    }
}

/// The copy function of Windows. It keeps attributes, alternate data streams and sparse
/// ranges, and lets file servers copy on their own if both files are on the same one. Counts
/// its progress and returns how much that was.
pub fn copy_system(from: &Path, to: &Path, unbuffered: bool, ctl: &Control) -> Result<u64> {
    ctl.check()?;
    let (a, b) = (wide(from), wide(to));
    let mut progress = Progress { ctl, seen: 0 };
    let flags = COPY_FILE_ALLOW_DECRYPTED_DESTINATION | if unbuffered { COPY_FILE_NO_BUFFERING } else { 0 };
    // SAFETY: both paths are null-terminated and `progress` outlives the call.
    let ok = unsafe {
        CopyFileExW(a.as_ptr(), b.as_ptr(), Some(on_progress), &mut progress as *mut Progress as *const c_void, null_mut(), flags)
    };
    if ok != 0 {
        return Ok(progress.seen);
    }
    let e = io::Error::last_os_error();
    // What was counted for this attempt was not transferred after all.
    ctl.take_back(progress.seen);
    if ctl.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Err(failed(e, from))
}

/// Let the copy share the data of its original. `None` if that is not possible, for example
/// because the file has alternate data streams.
pub fn copy_clone(from: &Path, to: &Path, expected: &Seen, ctl: &Control) -> Result<Option<Whole>> {
    ctl.check()?;
    let src = File::options()
        .access_mode(GENERIC_READ)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(from)
        .map_err(|e| failed(e, from))?;
    let (before, _) = look_closely(&src).map_err(|e| failed(e, from))?;
    // Sparse files and those with integrity streams can be cloned too, but only between files
    // that agree in this respect. Leave them to the system.
    let plain = before.attrs & SPECIAL == 0 && !has_streams(&src);
    if !plain || !before.same_version(expected) {
        return Ok(None);
    }
    let dst = File::options()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(SHARE_ALL)
        .open(to)
        .map_err(|e| failed(e, to))?;
    let cloned = clone_data(&src, &dst, before.size, ctl).and_then(|()| {
        let after = look(&src).map_err(|e| failed(e, from))?;
        if !after.same_version(&before) {
            return Err(Error::Stale(from.display().to_string().trim_start_matches(r"\\?\").into()));
        }
        dress(&dst, &before).and_then(|()| look(&dst)).map_err(|e| failed(e, to))
    });
    match cloned {
        Ok(seen) => Ok(Some(Whole { file: dst, seen })),
        Err(e) => {
            drop(dst);
            let _ = std::fs::remove_file(to);
            match e {
                Error::Cancelled | Error::Stale(_) | Error::DiskFull(_) => Err(e),
                // Any other way of copying may still work.
                _ => Ok(None),
            }
        }
    }
}

fn clone_data(src: &File, dst: &File, size: u64, ctl: &Control) -> Result<()> {
    let io = |e: io::Error| Error::io(e, "");
    let cluster = {
        let mut i = FILE_STORAGE_CLUSTER::default();
        i.read(dst).map_err(io)?;
        i.0
    };
    dst.set_len(size).map_err(io)?;
    // At most 4 GB at a time, in whole clusters.
    const STEP: u64 = 1 << 30;
    let mut at = 0u64;
    while at < size {
        ctl.check()?;
        let len = STEP.min((size - at).next_multiple_of(cluster));
        let d = DUPLICATE_EXTENTS_DATA {
            FileHandle: handle(src),
            SourceFileOffset: at as i64,
            TargetFileOffset: at as i64,
            ByteCount: len as i64,
        };
        let mut returned = 0u32;
        // SAFETY: input buffer of the right type and size, no output, synchronous handles.
        check(unsafe {
            DeviceIoControl(
                handle(dst),
                FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                &d as *const _ as *const c_void,
                size_of::<DUPLICATE_EXTENTS_DATA>() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        })
        .map_err(io)?;
        at += len;
    }
    Ok(())
}

/// Size of the units in which the volume of a file hands out space.
#[derive(Default)]
#[allow(non_camel_case_types)]
struct FILE_STORAGE_CLUSTER(u64);

impl FILE_STORAGE_CLUSTER {
    fn read(&mut self, f: &File) -> io::Result<()> {
        // ReFS reports the cluster size with the state of its checksums.
        let mut b = FSCTL_GET_INTEGRITY_INFORMATION_BUFFER::default();
        let mut returned = 0u32;
        // SAFETY: output buffer of the right type and size, synchronous handle.
        check(unsafe {
            DeviceIoControl(
                handle(f),
                FSCTL_GET_INTEGRITY_INFORMATION,
                null(),
                0,
                &mut b as *mut _ as *mut c_void,
                size_of::<FSCTL_GET_INTEGRITY_INFORMATION_BUFFER>() as u32,
                &mut returned,
                null_mut(),
            )
        })?;
        self.0 = b.ClusterSizeInBytes.max(1) as u64;
        Ok(())
    }
}

// ---------------------------------------------------------------- parts

/// Buffers and positions for unbuffered access must be multiples of this. It covers all
/// sector sizes in use.
pub const ALIGNMENT: usize = 4096;

/// A file that several threads read or write at different positions. Every thread needs its
/// own, because Windows carries out the requests of one handle one after the other.
pub struct PartFile(File);

impl PartFile {
    pub fn open_source(path: &Path, unbuffered: bool) -> io::Result<Self> {
        let flags = if unbuffered { FILE_FLAG_NO_BUFFERING } else { FILE_FLAG_SEQUENTIAL_SCAN };
        File::options().access_mode(GENERIC_READ).share_mode(SHARE_ALL).custom_flags(flags).open(path).map(Self)
    }

    /// Create the file for the parts with its full size.
    pub fn create(path: &Path, size: u64) -> io::Result<()> {
        File::options().write(true).create_new(true).share_mode(SHARE_ALL).open(path)?.set_len(size)
    }

    pub fn open_target(path: &Path, unbuffered: bool) -> io::Result<Self> {
        let flags = if unbuffered { FILE_FLAG_NO_BUFFERING } else { 0 };
        File::options().access_mode(GENERIC_READ | GENERIC_WRITE).share_mode(SHARE_ALL).custom_flags(flags).open(path).map(Self)
    }

    /// Fills the buffer unless the file ends before.
    pub fn read_at(&self, mut at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            match self.0.seek_read(&mut buf[done..], at) {
                Ok(0) => break,
                Ok(n) => {
                    done += n;
                    at += n as u64;
                    // The end of the file; unbuffered access cannot continue from here.
                    if !n.is_multiple_of(ALIGNMENT) {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }

    pub fn write_at(&self, mut at: u64, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            match self.0.seek_write(data, at) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    data = &data[n..];
                    at += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn flush(&self) -> io::Result<()> {
        self.0.sync_data()
    }
}

/// Whether copying the unnamed stream would lose something.
pub fn is_special(path: &Path) -> io::Result<bool> {
    let f = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_READ_EA)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    Ok(look_closely(&f)?.1)
}

// ---------------------------------------------------------------- facts

pub fn free_memory() -> Option<u64> {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the structure states its size.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullAvailPhys)
}

/// Find out about the volume that a path belongs to. The path itself need not exist yet.
/// Anything that cannot be determined is left at its default.
pub fn place(path: &Path) -> Place {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_REMOTE: u32 = 4;
    let mut out = Place::default();
    let Some(existing) = path.ancestors().find(|p| p.exists()) else { return out };
    let p = wide(existing);
    let mut root = [0u16; 1024];
    let mut name = [0u16; 64];
    let (mut serial, mut flags) = (0u32, 0u32);
    // SAFETY: all strings are null-terminated and all buffers have the stated lengths.
    let kind = unsafe {
        if GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0 {
            return out;
        }
        if GetVolumeInformationW(root.as_ptr(), null_mut(), 0, &mut serial, null_mut(), &mut flags, name.as_mut_ptr(), name.len() as u32) != 0 {
            out.file_system = from_wide(&name);
            out.clones = flags & FILE_SUPPORTS_BLOCK_REFCOUNTING != 0;
        }
        GetDriveTypeW(root.as_ptr())
    };
    out.volume = format!("{:08x} {}", serial, from_wide(&root).to_lowercase());
    if kind == DRIVE_REMOTE || from_wide(&root).starts_with(r"\\?\UNC\") {
        out.medium = Medium::Share;
        out.share = share(existing);
        // `\\?\UNC\server\share\`
        out.device = from_wide(&root).split('\\').nth(4).unwrap_or_default().to_lowercase();
        return out;
    }
    let disk = Disk::of(&root);
    out.device = disk.as_ref().and_then(Disk::number).map(|n| format!("disk {n}")).unwrap_or_default();
    out.medium = match disk.as_ref().and_then(Disk::seeks) {
        _ if kind == DRIVE_REMOVABLE => Medium::Removable,
        Some(true) => Medium::Spinning,
        Some(false) => Medium::Flash,
        None => Medium::Unknown,
    };
    if disk.as_ref().and_then(Disk::is_usb) == Some(true) {
        out.medium = Medium::Removable;
    }
    out
}

fn share(path: &Path) -> Option<Share> {
    let dir = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut i = FILE_REMOTE_PROTOCOL_INFO::default();
    // SAFETY: the buffer has the type and size that belong to this class.
    let ok = unsafe {
        GetFileInformationByHandleEx(handle(&dir), FileRemoteProtocolInfo, &mut i as *mut _ as *mut c_void, size_of::<FILE_REMOTE_PROTOCOL_INFO>() as u32)
    };
    if ok == 0 || i.Protocol != WNNC_NET_SMB {
        return None;
    }
    // SAFETY: for SMB, the system fills in this variant.
    let server = unsafe { i.ProtocolSpecific.Smb2.Server.Capabilities };
    Some(Share {
        dialect: (i.ProtocolMajorVersion, i.ProtocolMinorVersion, i.ProtocolRevision),
        multichannel: server & SMB2_GLOBAL_CAP_MULTI_CHANNEL != 0,
    })
}

/// A volume that is asked about the disk below it. Needs no special rights.
struct Disk(File);

impl Disk {
    fn of(root: &[u16]) -> Option<Self> {
        let mut volume = [0u16; 64];
        // SAFETY: `root` is null-terminated and ends with a backslash, as the system returned it.
        if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0 {
            return None;
        }
        // With the backslash at the end it would be the top folder instead of the volume.
        let name = from_wide(&volume);
        File::options().access_mode(0).share_mode(SHARE_ALL).open(name.trim_end_matches('\\')).ok().map(Self)
    }

    fn query<T: Copy>(&self, property: STORAGE_PROPERTY_ID) -> Option<T> {
        // SAFETY: plain structures for which all-zero is valid; the system writes no more than
        // the stated size, and a shorter answer is refused below.
        unsafe {
            let mut q: STORAGE_PROPERTY_QUERY = zeroed();
            q.PropertyId = property;
            q.QueryType = PropertyStandardQuery;
            let mut out: T = zeroed();
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                handle(&self.0),
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as *const c_void,
                size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                &mut out as *mut T as *mut c_void,
                size_of::<T>() as u32,
                &mut returned,
                null_mut(),
            );
            (ok != 0 && returned as usize >= size_of::<T>()).then_some(out)
        }
    }

    fn seeks(&self) -> Option<bool> {
        self.query::<DEVICE_SEEK_PENALTY_DESCRIPTOR>(StorageDeviceSeekPenaltyProperty).map(|d| d.IncursSeekPenalty != 0)
    }

    fn is_usb(&self) -> Option<bool> {
        const BUS_TYPE_USB: i32 = 7;
        self.query::<STORAGE_DEVICE_DESCRIPTOR>(StorageDeviceProperty).map(|d| d.BusType == BUS_TYPE_USB)
    }

    fn number(&self) -> Option<u32> {
        let mut n = STORAGE_DEVICE_NUMBER::default();
        let mut returned = 0u32;
        // SAFETY: output buffer of the right type and size, synchronous handle.
        let ok = unsafe {
            DeviceIoControl(
                handle(&self.0),
                IOCTL_STORAGE_GET_DEVICE_NUMBER,
                null(),
                0,
                &mut n as *mut _ as *mut c_void,
                size_of::<STORAGE_DEVICE_NUMBER>() as u32,
                &mut returned,
                null_mut(),
            )
        };
        (ok != 0).then_some(n.DeviceNumber)
    }
}
