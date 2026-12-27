//! An SSH server with a folder on the disk.

use super::{one_of, Arc, AtomicUsize, HashMap, Relaxed, Trouble};
use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use russh_sftp::extensions::{FSYNC, LIMITS, POSIX_RENAME, STATVFS};
use russh_sftp::protocol::{Attrs, Data, ExtendedReply, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, SftpString, Status, StatusCode, Version};
use russh_sftp::server::StatusReply;
use std::fs::{self, File as Disk};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone)]
pub struct Options {
    /// The server behaves like OpenSSH and says so.
    pub posix: bool,
    pub password: Option<&'static str>,
    pub key: Option<PublicKey>,
    /// It asks for the password instead of taking it.
    pub asks: bool,
    /// Renaming replaces whatever has the new name.
    pub replaces: bool,
    /// The part of the real OpenSSH that works with files does all of the work.
    pub program: Option<PathBuf>,
}

/// The program of OpenSSH that works with files, if this computer has it.
pub fn openssh() -> Option<PathBuf> {
    let places = [
        r"C:\Windows\System32\OpenSSH\sftp-server.exe",
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        "/usr/libexec/sftp-server",
    ];
    places.iter().map(PathBuf::from).find(|p| p.exists())
}

/// Hand everything on to another program.
fn pass_on(program: &Path, folder: &Path, channel: Channel<Msg>, received: Arc<AtomicUsize>) {
    let mut server = Command::new(program).current_dir(folder).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut to, mut from) = (server.stdin.take().unwrap(), server.stdout.take().unwrap());
    let (mut asked, mut answered) = tokio::io::split(channel.into_stream());
    let runtime = tokio::runtime::Handle::current();
    let other = runtime.clone();
    std::thread::spawn(move || {
        let _inside = other.enter();
        let mut buf = vec![0; 256 << 10];
        while let Ok(n @ 1..) = other.block_on(asked.read(&mut buf)) {
            received.fetch_add(n, Relaxed);
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        drop((to, asked));
        let _ = server.wait();
    });
    std::thread::spawn(move || {
        let _inside = runtime.enter();
        let mut buf = vec![0; 256 << 10];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            if runtime.block_on(answered.write_all(&buf[..n])).is_err() {
                break;
            }
        }
        drop(answered);
    });
}

impl Default for Options {
    fn default() -> Self {
        Self { posix: true, password: Some("se:cret"), key: None, asks: false, replaces: false, program: None }
    }
}

pub struct Sftp {
    pub port: u16,
    /// Fingerprint.
    pub key: String,
    /// `/home/me` on the server.
    pub home: PathBuf,
    /// All connections break down after so many further requests.
    pub trouble: Arc<Trouble>,
    pub logins: Arc<AtomicUsize>,
    /// Bytes that went to the program, if there is one.
    pub received: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
    _runtime: tokio::runtime::Runtime,
}

pub fn key(seed: u8) -> PrivateKey {
    PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&[seed; 32])), "test").unwrap()
}

impl Sftp {
    pub fn start(options: Options) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home").join("me");
        fs::create_dir_all(&home).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let own = key(1);
        let print = own.public_key().fingerprint(HashAlg::Sha256).to_string();
        let mut methods = MethodSet::empty();
        methods.push(MethodKind::PublicKey);
        methods.push(if options.asks { MethodKind::KeyboardInteractive } else { MethodKind::Password });
        let mut config = server::Config::default();
        config.keys = vec![own];
        let name = match &options {
            Options { program: Some(p), .. } if p.ends_with("sftp-server.exe") => "SSH-2.0-OpenSSH_for_Windows_9.5",
            Options { posix: true, replaces: false, .. } => "SSH-2.0-OpenSSH_9.9",
            _ => "SSH-2.0-Go",
        };
        config.server_id = russh::SshId::Standard(name.into());
        config.methods = methods;
        config.auth_rejection_time = Duration::from_millis(5);
        config.nodelay = true;
        let config = Arc::new(config);
        let (trouble, logins, received) = (Arc::<Trouble>::default(), Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = Client {
            top: dir.path().into(),
            options,
            trouble: trouble.clone(),
            logins: logins.clone(),
            received: received.clone(),
            channels: HashMap::new(),
        };
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (config, client) = (config.clone(), client.fresh());
                tokio::spawn(async move {
                    if let Ok(session) = server::run_stream(config, stream, client).await {
                        let _ = session.await;
                    }
                });
            }
        });
        Self { port, key: print, home, trouble, logins, received, _dir: dir, _runtime: runtime }
    }
}

struct Client {
    top: PathBuf,
    options: Options,
    trouble: Arc<Trouble>,
    logins: Arc<AtomicUsize>,
    received: Arc<AtomicUsize>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl Client {
    fn fresh(&self) -> Self {
        Self {
            top: self.top.clone(),
            options: self.options.clone(),
            trouble: self.trouble.clone(),
            logins: self.logins.clone(),
            received: self.received.clone(),
            channels: HashMap::new(),
        }
    }
}

impl server::Handler for Client {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.logins.fetch_add(1, Relaxed);
        Ok(if user == "me" && Some(password) == self.options.password { Auth::Accept } else { Auth::reject() })
    }
    async fn auth_publickey(&mut self, _: &str, key: server::VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        let wanted = self.options.key.as_ref().map(|k| k.key_data().clone());
        Ok(if wanted.as_ref() == Some(key.public_key.key_data()) { Auth::Accept } else { Auth::reject() })
    }
    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _user: &str,
        _submethods: &str,
        response: Option<server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        Ok(match response {
            None => Auth::Partial { name: "".into(), instructions: "".into(), prompts: vec![("Password: ".into(), false)].into() },
            Some(mut r) => {
                let right = r.next().as_deref() == self.options.password.map(str::as_bytes);
                if right { Auth::Accept } else { Auth::reject() }
            }
        })
    }
    async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }
    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        let channel = self.channels.remove(&id).unwrap();
        session.channel_success(id)?;
        if let Some(program) = &self.options.program {
            pass_on(program, &self.top.join("home").join("me"), channel, self.received.clone());
            return Ok(());
        }
        let handler = Folder {
            top: self.top.clone(),
            posix: self.options.posix,
            replaces: self.options.replaces,
            open: HashMap::new(),
            next: 0,
            trouble: self.trouble.clone(),
            closed: Arc::default(),
            session: session.handle(),
        };
        russh_sftp::server::run(channel.into_stream(), handler).await;
        Ok(())
    }
}

enum Open {
    File(Disk),
    Folder(Vec<File>),
}

struct Folder {
    top: PathBuf,
    posix: bool,
    replaces: bool,
    open: HashMap<Vec<u8>, Open>,
    next: u32,
    trouble: Arc<Trouble>,
    closed: Arc<AtomicBool>,
    session: server::Handle,
}

type Answer<T> = Result<T, StatusReply>;

fn failed(e: std::io::Error) -> StatusReply {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile.into(),
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied.into(),
        _ => StatusReply::new(StatusCode::Failure).with_message("Failure"),
    }
}

fn attributes(m: &fs::Metadata) -> FileAttributes {
    let time = m.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32;
    let mode = if m.is_dir() { 0o040_755 } else { 0o100_644 };
    FileAttributes { size: Some(m.len()), permissions: Some(mode), mtime: Some(time), atime: Some(time), ..FileAttributes::empty() }
}

fn done(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

impl Folder {
    fn path(&self, p: &SftpString) -> PathBuf {
        let p = p.to_str().unwrap();
        assert!(p.starts_with('/') && !p.contains("/../"), "{p}");
        self.top.join(p.trim_start_matches('/'))
    }
    fn keep(&mut self, id: u32, o: Open) -> Handle {
        self.next += 1;
        let name = format!("h{}", self.next).into_bytes();
        self.open.insert(name.clone(), o);
        Handle { id, handle: name.into() }
    }
    fn file(&mut self, h: &SftpHandle) -> Answer<&mut Disk> {
        match self.open.get_mut(h.as_bytes()) {
            Some(Open::File(f)) => Ok(f),
            _ => Err(StatusCode::Failure.into()),
        }
    }
    /// End the whole connection, if it is time for that.
    async fn stumble(&mut self) -> Answer<()> {
        if self.closed.load(Relaxed) || one_of(&self.trouble.cut) {
            self.closed.store(true, Relaxed);
            let _ = self.session.disconnect(russh::Disconnect::ByApplication, String::new(), String::new()).await;
            return Err(StatusCode::ConnectionLost.into());
        }
        Ok(())
    }
}

impl russh_sftp::server::Handler for Folder {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }
    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Answer<Version> {
        let mut v = Version::new();
        if self.posix {
            for (name, version) in [(POSIX_RENAME, "1"), (STATVFS, "2"), (FSYNC, "1"), (LIMITS, "1")] {
                v.extensions.insert(name.into(), version.into());
            }
        }
        Ok(v)
    }
    async fn open(&mut self, id: u32, name: SftpString, flags: OpenFlags, _: FileAttributes) -> Answer<Handle> {
        let path = self.path(&name);
        if path.is_dir() {
            return Err(StatusCode::Failure.into());
        }
        let has = |f| flags.contains(f);
        let mut o = Disk::options();
        o.read(true).write(has(OpenFlags::WRITE)).truncate(has(OpenFlags::TRUNCATE));
        let o = if has(OpenFlags::EXCLUDE) { o.create_new(true) } else { o.create(has(OpenFlags::CREATE)) };
        let f = o.open(path).map_err(failed)?;
        Ok(self.keep(id, Open::File(f)))
    }
    async fn close(&mut self, id: u32, h: SftpHandle) -> Answer<Status> {
        self.open.remove(h.as_bytes()).map(|_| done(id)).ok_or(StatusCode::Failure.into())
    }
    async fn read(&mut self, id: u32, h: SftpHandle, at: u64, len: u32) -> Answer<Data> {
        self.stumble().await?;
        // Servers may return less than was asked for.
        let len = if at.is_multiple_of(3) { len.min(20_000) } else { len };
        let f = self.file(&h)?;
        let mut data = Vec::new();
        f.seek(SeekFrom::Start(at)).map_err(failed)?;
        f.take(len as u64).read_to_end(&mut data).map_err(failed)?;
        if data.is_empty() { Err(StatusCode::Eof.into()) } else { Ok(Data { id, data }) }
    }
    async fn write(&mut self, id: u32, h: SftpHandle, at: u64, data: Vec<u8>) -> Answer<Status> {
        self.stumble().await?;
        let f = self.file(&h)?;
        f.seek(SeekFrom::Start(at)).and_then(|_| f.write_all(&data)).map_err(failed)?;
        Ok(done(id))
    }
    async fn lstat(&mut self, id: u32, path: SftpString) -> Answer<Attrs> {
        self.stat(id, path).await
    }
    async fn stat(&mut self, id: u32, path: SftpString) -> Answer<Attrs> {
        Ok(Attrs { id, attrs: attributes(&fs::metadata(self.path(&path)).map_err(failed)?) })
    }
    async fn fstat(&mut self, id: u32, h: SftpHandle) -> Answer<Attrs> {
        Ok(Attrs { id, attrs: attributes(&self.file(&h)?.metadata().map_err(failed)?) })
    }
    async fn fsetstat(&mut self, id: u32, h: SftpHandle, a: FileAttributes) -> Answer<Status> {
        let time = UNIX_EPOCH + Duration::from_secs(a.mtime.unwrap() as u64);
        self.file(&h)?.set_modified(time).map_err(failed)?;
        Ok(done(id))
    }
    async fn opendir(&mut self, id: u32, path: SftpString) -> Answer<Handle> {
        let mut files = vec![File::dummy("."), File::dummy("..")];
        for e in fs::read_dir(self.path(&path)).map_err(failed)? {
            let e = e.map_err(failed)?;
            files.push(File::new(e.file_name().into_string().unwrap(), attributes(&fs::metadata(e.path()).map_err(failed)?)));
        }
        Ok(self.keep(id, Open::Folder(files)))
    }
    async fn readdir(&mut self, id: u32, h: SftpHandle) -> Answer<Name> {
        match self.open.get_mut(h.as_bytes()) {
            Some(Open::Folder(files)) if files.is_empty() => Err(StatusCode::Eof.into()),
            Some(Open::Folder(files)) => Ok(Name { id, files: files.drain(..files.len().min(3)).collect() }),
            _ => Err(StatusCode::Failure.into()),
        }
    }
    async fn remove(&mut self, id: u32, path: SftpString) -> Answer<Status> {
        fs::remove_file(self.path(&path)).map(|()| done(id)).map_err(failed)
    }
    async fn mkdir(&mut self, id: u32, path: SftpString, _: FileAttributes) -> Answer<Status> {
        fs::create_dir(self.path(&path)).map(|()| done(id)).map_err(failed)
    }
    async fn rmdir(&mut self, id: u32, path: SftpString) -> Answer<Status> {
        fs::remove_dir(self.path(&path)).map(|()| done(id)).map_err(failed)
    }
    async fn realpath(&mut self, id: u32, path: SftpString) -> Answer<Name> {
        assert_eq!(path.to_str().unwrap(), ".");
        Ok(Name { id, files: vec![File::dummy("/home/me")] })
    }
    async fn rename(&mut self, id: u32, a: SftpString, b: SftpString) -> Answer<Status> {
        let (a, b): (PathBuf, PathBuf) = (self.path(&a), self.path(&b));
        if Path::exists(&b) && !self.replaces {
            return Err(StatusCode::Failure.into());
        }
        fs::rename(a, b).map(|()| done(id)).map_err(failed)
    }
    async fn extended(&mut self, id: u32, request: String, data: Vec<u8>) -> Answer<Packet> {
        assert!(self.posix, "nobody may ask for {request} here");
        // Strings with their length in front.
        let mut rest = &data[..];
        let mut next = || {
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            let s = rest[4..4 + len].to_vec();
            rest = &rest[4 + len..];
            s
        };
        let reply = |numbers: &[u64]| Packet::ExtendedReply(ExtendedReply { id, data: numbers.iter().flat_map(|n| n.to_be_bytes()).collect() });
        match request.as_str() {
            POSIX_RENAME => {
                let (a, b) = (self.path(&next().into()), self.path(&next().into()));
                fs::rename(a, b).map(|()| Packet::Status(done(id))).map_err(failed)
            }
            FSYNC => {
                let h: SftpHandle = next().into();
                self.file(&h)?.sync_all().map(|()| Packet::Status(done(id))).map_err(failed)
            }
            LIMITS => Ok(reply(&[256 << 10, 128 << 10, 100_000, 100])),
            // Size of a block and of a fragment, then fragments in all, free, and free for us.
            STATVFS => Ok(reply(&[512, 1000, 10, 9, 7, 0, 0, 0, 0, 0, 255])),
            _ => Err(StatusCode::OpUnsupported.into()),
        }
    }
}
