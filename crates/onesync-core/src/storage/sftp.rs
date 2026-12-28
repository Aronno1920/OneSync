//! Folders on servers with SSH, reached with its file transfer protocol (SFTP).
//!
//! A server answers the requests of one connection one after the other, and every answer has a
//! long way to go. So many requests are under way at the same time, and several connections
//! share the work.

use super::*;
use crate::transfer::parts::{Old, Pace};
use crate::transfer::retry;
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesOrdered, StreamExt};
use russh::client::{self, KeyboardInteractiveAuthResponse as Answer};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::MethodKind;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config, RawSftpSession};
use russh_sftp::extensions::{FSYNC, LIMITS, POSIX_RENAME, STATVFS};
use russh_sftp::protocol::{FileAttributes, OpenFlags, Packet, SftpHandle, StatusCode};
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::sync::atomic::AtomicUsize;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;

/// Connections to one server. Each has its own process there, which also spreads the
/// encryption over several processors. More are refused by many servers.
const CONNECTIONS: usize = 4;
/// Bytes that are requested or sent before the first answer has to be there.
const AHEAD: usize = 4 << 20;
/// The same while there is a speed limit.
const AHEAD_LIMITED: usize = 64 << 10;
/// Every server accepts requests of this size. Larger ones only if it says so.
const REQUEST: u64 = 32 << 10;
/// OpenSSH for Windows answers longer ones several times more slowly if the way is long. Many
/// short ones under way at the same time are as fast everywhere.
const LONGEST_READ: u64 = 64 << 10;/// Copies a part of one open file to another one, all of it on the server. Since OpenSSH 9.0.
const COPY_DATA: &str = "copy-data";
const CONNECT_TIME: Duration = Duration::from_secs(20);
/// Includes signing in, which some servers delay on purpose.
const LOGIN_TIME: Duration = Duration::from_secs(60);
/// Writing a large file to a slow disk takes its time. Whether the server is still there is
/// checked independently of this.
const ANSWER_TIME: Duration = Duration::from_secs(600);

/// Runs everything that waits for a server. Threads that need an answer block until it is there.
pub(crate) fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 8);
        let builder = tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().build();
        builder.expect("threads can be started")
    })
}

/// Block this thread until there is a result. In contrast to `block_on`, this also works in
/// threads that belong to a runtime themselves, such as those of the window.
pub(crate) fn wait<T>(f: impl Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let _inside = runtime().enter();
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut context = std::task::Context::from_waker(&waker);
    let mut f = std::pin::pin!(f);
    loop {
        match f.as_mut().poll(&mut context) {
            std::task::Poll::Ready(result) => return result,
            std::task::Poll::Pending => std::thread::park(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub login: String,
    pub password: String,
    pub key_file: String,
    /// Fingerprint of the key that the server must prove to have.
    pub host_key: String,
}

impl Server {
    fn place(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

// ---------------------------------------------------------------- connecting

/// Checks who is answering.
struct Client {
    wanted: String,
    /// The key that the server has shown.
    shown: Arc<Mutex<Option<String>>>,
    /// The name of its program.
    program: Arc<Mutex<Vec<u8>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let print = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let same = !self.wanted.is_empty() && digest(&print) == digest(&self.wanted);
        *self.shown.lock() = Some(print);
        Ok(same)
    }
    async fn kex_done(
        &mut self,
        _: Option<&[u8]>,
        _: &russh::Names,
        session: &mut client::Session,
    ) -> std::result::Result<(), Self::Error> {
        *self.program.lock() = session.remote_sshid().to_vec();
        Ok(())
    }
}

/// The part of a fingerprint that counts. Programs write it with and without `SHA256:`, the
/// kind of key and filling characters.
fn digest(print: &str) -> &str {
    let last = print.split_whitespace().find(|w| w.trim_start_matches("SHA256:").trim_end_matches('=').len() == 43);
    last.unwrap_or(print).trim_start_matches("SHA256:").trim_end_matches('=')
}

/// One connection, with everything the server says about itself.
struct Link {
    ssh: client::Handle<Client>,
    sftp: RawSftpSession,
    /// OpenSSH. It does strictly one thing after the other, and writes parts of a file in any
    /// order. Others handle several requests at the same time, although they must not let a
    /// later one overtake, or need the data from the beginning to the end because they pass
    /// it on to some other storage.
    openssh: bool,
    /// It is the one for Windows, where only one can write to a file at the same time.
    windows: bool,
    /// The server can replace a file in one step.
    posix: bool,
    fsync: bool,
    statvfs: bool,
    copies: bool,
    /// Largest request for reading and for writing.
    reads: usize,
    writes: usize,
    busy: AtomicUsize,
    broken: AtomicBool,
}

async fn connect(s: &Server) -> Result<Link> {
    let place = s.place();
    let lost = |e: &dyn std::fmt::Display| Error::Network(format!("{place}: {e}").into());
    let timed_out = || Error::Network(text!("error.no_answer", place = place.as_str()));
    let tcp = tokio::time::timeout(CONNECT_TIME, TcpStream::connect((s.host.as_str(), s.port))).await;
    let tcp = tcp.map_err(|_| timed_out())?.map_err(|e| lost(&e))?;
    tcp.set_nodelay(true).map_err(|e| lost(&e))?;

    let (shown, program) = (Arc::new(Mutex::new(None)), Arc::<Mutex<Vec<u8>>>::default());
    let client = Client { wanted: s.host_key.trim().into(), shown: shown.clone(), program: program.clone() };
    let mut config = client::Config::default();
    // What may be under way to us. With less, a fast line with a long way is never full.
    config.window_size = 16 << 20;
    config.keepalive_interval = Some(Duration::from_secs(15));
    config.keepalive_max = 3;
    config.nodelay = true;
    let start = async {
        let mut ssh = match client::connect_stream(Arc::new(config), tcp, client).await {
            Ok(ssh) => ssh,
            Err(e) => {
                let key = shown.lock().take();
                return Err(match key.filter(|k| s.host_key.trim().is_empty() || digest(k) != digest(&s.host_key)) {
                    Some(k) if s.host_key.trim().is_empty() => Error::other(text!("error.host_key_new", place = place.as_str(), key = k)),
                    Some(k) => Error::other(text!("error.host_key_other", place = place.as_str(), key = k)),
                    None => lost(&e),
                });
            }
        };
        sign_in(&mut ssh, s).await?;
        let channel = ssh.channel_open_session().await.map_err(|e| lost(&e))?;
        channel.request_subsystem(true, "sftp").await.map_err(|e| lost(&e))?;
        let config = Config { request_timeout_secs: ANSWER_TIME.as_secs(), max_packet_len: 1 << 20, ..Default::default() };
        let sftp = RawSftpSession::new_with_config(channel.into_stream(), config);
        let offers = sftp.init().await.map_err(|e| lost(&e))?.extensions;
        let has = |name: &str| offers.contains_key(name);
        let (mut reads, mut writes) = (REQUEST, REQUEST);
        if has(LIMITS) {
            if let Ok(l) = sftp.limits().await {
                (reads, writes) = (l.max_read_len.clamp(REQUEST, LONGEST_READ), l.max_write_len.clamp(REQUEST, 255 << 10));
            }
        }
        let is = |name: &[u8]| program.lock().starts_with(name);
        Ok(Link {
            openssh: is(b"SSH-2.0-OpenSSH"),
            windows: is(b"SSH-2.0-OpenSSH_for_Windows"),
            posix: has(POSIX_RENAME),
            fsync: has(FSYNC),
            statvfs: has(STATVFS),
            copies: has(COPY_DATA),
            reads: reads as usize,
            writes: writes as usize,
            ssh,
            sftp,
            busy: AtomicUsize::new(0),
            broken: AtomicBool::new(false),
        })
    };
    tokio::time::timeout(LOGIN_TIME, start).await.map_err(|_| timed_out())?
}

async fn sign_in(ssh: &mut client::Handle<Client>, s: &Server) -> Result<()> {
    let lost = |e: russh::Error| Error::Network(format!("{}: {e}", s.place()).into());
    if !s.key_file.is_empty() {
        let secret = Some(s.password.as_str()).filter(|p| !p.is_empty());
        let key = keys::load_secret_key(&s.key_file, secret)
            .map_err(|e| Error::other(text!("error.key_file", path = s.key_file.as_str(), error = e.to_string())))?;
        // Servers that say nothing about it are old, but not as old as SHA-1.
        let hash = ssh.best_supported_rsa_hash().await.map_err(lost)?.unwrap_or(Some(HashAlg::Sha256));
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        if ssh.authenticate_publickey(&s.login, key).await.map_err(lost)?.success() {
            return Ok(());
        }
    }
    if !s.password.is_empty() {
        let client::AuthResult::Failure { remaining_methods, .. } =
            ssh.authenticate_password(&s.login, &s.password).await.map_err(lost)?
        else {
            return Ok(());
        };
        // Some servers ask questions instead, and the password is the answer. Every further
        // attempt counts as an attack for others, so only if the server offers it.
        if remaining_methods.contains(&MethodKind::KeyboardInteractive) {
            let mut answer = ssh.authenticate_keyboard_interactive_start(&s.login, None).await.map_err(lost)?;
            for _ in 0..3 {
                match answer {
                    Answer::Success => return Ok(()),
                    Answer::Failure { .. } => break,
                    Answer::InfoRequest { prompts, .. } => {
                        let replies = prompts.iter().map(|p| if p.echo { String::new() } else { s.password.clone() });
                        let replies = replies.collect();
                        answer = ssh.authenticate_keyboard_interactive_respond(replies).await.map_err(lost)?;
                    }
                }
            }
        }
    }
    Err(Error::AccessDenied(format!("{}@{}", s.login, s.place())))
}

/// Ask a server for the key it identifies itself with. Whether it is the right one, only
/// people can know.
pub fn host_key(host: &str, port: u16) -> Result<String> {
    let nobody = Server {
        host: host.trim().into(),
        port,
        login: String::new(),
        password: String::new(),
        key_file: String::new(),
        host_key: String::new(),
    };
    let shown = Arc::new(Mutex::new(None));
    let client = Client { wanted: String::new(), shown: shown.clone(), program: Arc::default() };
    let ask = async {
        let tcp = TcpStream::connect((nobody.host.as_str(), port)).await.map_err(|e| e.to_string())?;
        client::connect_stream(Arc::new(client::Config::default()), tcp, client).await.map(|_| ()).map_err(|e| e.to_string())
    };
    let result = wait(async { tokio::time::timeout(CONNECT_TIME, ask).await });
    let key = shown.lock().take();
    key.ok_or_else(|| match result {
        Ok(Err(e)) => Error::Network(format!("{}: {e}", nobody.place()).into()),
        _ => Error::Network(text!("error.no_answer", place = nobody.place())),
    })
}

// ---------------------------------------------------------------- sharing connections

struct Pool {
    server: Server,
    links: Mutex<Vec<Arc<Link>>>,
    /// Held while connecting. Servers take many connections at once for an attack. Contains the
    /// reason why the last attempt failed.
    opening: Mutex<Option<Error>>,
    attempts: AtomicUsize,
    most: AtomicUsize,
    /// Files and folders that are being closed. With Windows on the server, nothing can rename
    /// or replace an open file, and a request on another connection may arrive earlier.
    closing: Arc<(Mutex<Vec<String>>, Condvar)>,
}

/// A connection for one task.
struct Lease(Arc<Link>);

impl Lease {
    fn new(link: &Arc<Link>) -> Self {
        link.busy.fetch_add(1, Ordering::Relaxed);
        Self(link.clone())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::Relaxed);
    }
}
impl std::ops::Deref for Lease {
    type Target = Link;
    fn deref(&self) -> &Link {
        &self.0
    }
}

impl Pool {
    /// The connection with the least to do, or another one if all are busy.
    fn lease(&self) -> Result<Lease> {
        let choose = || {
            let mut links = self.links.lock();
            links.retain(|l| !l.broken.load(Ordering::Relaxed) && !l.ssh.is_closed());
            let best = links.iter().min_by_key(|l| l.busy.load(Ordering::Relaxed)).map(Lease::new);
            // The lease itself counts as one.
            let enough = links.len() >= self.most.load(Ordering::Relaxed)
                || best.as_ref().is_some_and(|l| l.busy.load(Ordering::Relaxed) == 1);
            (best, enough)
        };
        let attempts = self.attempts.load(Ordering::Relaxed);
        let mut failure = match choose() {
            (Some(l), true) => return Ok(l),
            // Somebody else is about to open one. Until then, those that are there have to do.
            (Some(l), false) => match self.opening.try_lock() {
                Some(o) => o,
                None => return Ok(l),
            },
            (None, _) => self.opening.lock(),
        };
        let first = match choose() {
            (Some(l), true) => return Ok(l),
            (first, _) => first,
        };
        if first.is_none() {
            match &*failure {
                // Trying a wrong password again and again locks accounts.
                Some(e @ Error::AccessDenied(_)) => return Err(e.clone()),
                // Somebody else has just tried in vain, while this thread was waiting.
                Some(e) if self.attempts.load(Ordering::Relaxed) != attempts => return Err(e.clone()),
                _ => {}
            }
        }
        let result = wait(connect(&self.server));
        self.attempts.fetch_add(1, Ordering::Relaxed);
        *failure = result.as_ref().err().cloned();
        match result {
            Ok(link) => {
                let link = Arc::new(link);
                let lease = Lease::new(&link);
                self.links.lock().push(link);
                Ok(lease)
            }
            Err(e) => match first {
                // The server does not want more of them.
                Some(l) => {
                    self.most.store(self.links.lock().len().max(1), Ordering::Relaxed);
                    Ok(l)
                }
                None => Err(e),
            },
        }
    }

    /// Close a file or folder without waiting for the answer.
    fn close(&self, link: Lease, h: SftpHandle, path: String) {
        let closing = self.closing.clone();
        closing.0.lock().push(path.clone());
        runtime().spawn(async move {
            let _ = link.sftp.close(h).await;
            let mut open = closing.0.lock();
            if let Some(n) = open.iter().position(|p| *p == path) {
                open.swap_remove(n);
            }
            closing.1.notify_all();
        });
    }

    /// Wait for the answers to that, as far as these files are concerned.
    fn closed(&self, paths: &[&str]) {
        let end = Instant::now() + Duration::from_secs(30);
        let mut open = self.closing.0.lock();
        while open.iter().any(|o| paths.contains(&o.as_str())) {
            if self.closing.1.wait_until(&mut open, end).timed_out() {
                return;
            }
        }
    }
}

impl Link {
    /// What a failed request means for the program.
    fn error(&self, e: SftpError, what: &str) -> Error {
        match e {
            SftpError::Status(s) => match s.status_code {
                StatusCode::NoSuchFile => Error::NotFound(what.into()),
                StatusCode::PermissionDenied => Error::AccessDenied(what.into()),
                StatusCode::NoConnection | StatusCode::ConnectionLost => self.lost(&s.error_message, what),
                code if s.error_message.is_empty() => Error::other(format!("{what}: {code}")),
                _ => Error::other(format!("{what}: {}", s.error_message)),
            },
            SftpError::Limited(m) => Error::other(format!("{what}: {m}")),
            other => self.lost(&other, what),
        }
    }
    fn lost(&self, e: &dyn std::fmt::Display, what: &str) -> Error {
        // Whoever comes next gets a new connection.
        self.broken.store(true, Ordering::Relaxed);
        Error::Network(format!("{what}: {e}").into())
    }

    async fn open(&self, path: &str, flags: OpenFlags) -> std::result::Result<SftpHandle, SftpError> {
        self.sftp.open(path, flags, FileAttributes::empty()).await.map(|h| h.handle)
    }

    /// Let the server copy a part of one open file to the same position in another.
    async fn copy_data(&self, from: &SftpHandle, to: &SftpHandle, at: u64, len: u64) -> std::result::Result<(), SftpError> {
        let mut data = Vec::new();
        let mut handle = |h: &SftpHandle, numbers: &[u64]| {
            data.extend((h.as_bytes().len() as u32).to_be_bytes());
            data.extend(h.as_bytes());
            numbers.iter().for_each(|n| data.extend(n.to_be_bytes()));
        };
        handle(from, &[at, len]);
        handle(to, &[at]);
        match self.sftp.extended(COPY_DATA, data).await? {
            Packet::Status(s) if s.status_code == StatusCode::Ok => Ok(()),
            Packet::Status(s) => Err(SftpError::Status(s)),
            _ => Err(SftpError::UnexpectedPacket),
        }
    }

    /// Apply times and permissions, wait for the disk of the server, look at the result and
    /// close the file. All of its data has to be there, or on its way to OpenSSH.
    async fn complete(&self, h: SftpHandle, meta: &Entry) -> std::result::Result<FileAttributes, SftpError> {
        let time = meta.mtime.div_euclid(1_000_000_000).clamp(0, u32::MAX as i64) as u32;
        let wanted =
            FileAttributes { atime: Some(time), mtime: Some(time), permissions: attr::mode(meta.attrs), ..FileAttributes::empty() };
        let store = async {
            if self.fsync {
                self.sftp.fsync(h.clone()).await?;
            }
            Ok::<(), SftpError>(())
        };
        // Everything is sent at once. The answers come one after the other.
        let (set, stored, seen, closed) = tokio::join!(
            biased;
            self.sftp.fsetstat(h.clone(), wanted),
            store,
            self.sftp.fstat(h.clone()),
            async { if self.openssh { Some(self.sftp.close(h.clone()).await) } else { None } },
        );
        // Whoever looks too early sees another time than everybody later.
        let seen = match seen {
            Ok(s) if set.is_ok() && s.attrs.mtime != Some(time) && closed.is_none() => self.sftp.fstat(h.clone()).await,
            seen => seen,
        };
        // Some servers pass the file on to another storage at this point, which may fail.
        let closed = match closed {
            Some(c) => c,
            None => self.sftp.close(h).await,
        };
        stored?;
        closed?;
        // Some servers do not let anybody change times. The data is what matters, and the
        // record will have the time that the server shows.
        match set {
            Err(SftpError::Status(_)) | Ok(_) => {}
            Err(e) => return Err(e),
        }
        Ok(seen?.attrs)
    }
}

// ---------------------------------------------------------------- storage

pub struct SftpStorage {
    pool: Arc<Pool>,
    /// Without a slash at the end. Empty for the topmost folder of the server.
    root: String,
    /// Renaming fails if the new name is taken, see [`SftpStorage::refuses`].
    refuses: OnceLock<bool>,
}

fn entry(name: &str, a: &FileAttributes, long: &str) -> Entry {
    let mode = a.permissions.unwrap_or(0);
    let kind = match (mode & 0o170_000, long.as_bytes().first()) {
        (0o100_000, _) | (0, Some(b'-') | None) => Kind::File,
        (0o040_000, _) | (0, Some(b'd')) => Kind::Folder,
        _ => Kind::Special,
    };
    Entry {
        name: name.into(),
        kind,
        size: if kind == Kind::File { a.size.unwrap_or(0) } else { 0 },
        mtime: a.mtime.unwrap_or(0) as i64 * 1_000_000_000,
        attrs: attr::of_mode(mode),
        tag: None,
    }
}

impl SftpStorage {
    /// Connect and find the folder. A path that does not begin with `/` starts at the home
    /// folder of the user.
    pub fn open(server: Server, path: &str) -> Result<Self> {
        let pool = Pool {
            server,
            links: Mutex::default(),
            opening: Mutex::default(),
            attempts: AtomicUsize::new(0),
            most: AtomicUsize::new(CONNECTIONS),
            closing: Arc::default(),
        };
        let path = path.trim().replace('\\', "/");
        let path = path.strip_prefix("~/").unwrap_or(&path);
        let mut root = path.trim_end_matches('/').to_string();
        let link = pool.lease()?;
        if !path.starts_with('/') {
            let home = wait(link.sftp.realpath(".")).map_err(|e| link.error(e, "."))?;
            let home = home.files.first().map(|f| f.filename.to_string_lossy().into_owned()).unwrap_or_default();
            root = match (home.trim_end_matches('/'), root.as_str()) {
                (home, "" | "." | "~") => home.into(),
                (home, inside) => format!("{home}/{inside}"),
            };
        }
        drop(link);
        Ok(Self { pool: Arc::new(pool), root, refuses: OnceLock::new() })
    }

    fn path(&self, rel: &str) -> Result<String> {
        check_rel(rel)?;
        Ok(match (rel, self.root.as_str()) {
            ("", "") => "/".into(),
            ("", root) => root.into(),
            (rel, root) => format!("{root}/{rel}"),
        })
    }

    /// Ask for something that can be asked twice. A connection that broke down is no reason to
    /// give up.
    fn ask<T, F>(&self, rel: &str, request: impl Fn(Arc<Link>, String) -> F) -> Result<T>
    where
        F: Future<Output = std::result::Result<T, SftpError>>,
    {
        let path = self.path(rel)?;
        retry::persist(&Control::default(), || {
            let link = self.pool.lease()?;
            wait(request(link.0.clone(), path.clone())).map_err(|e| link.error(e, &path))
        })
    }

    /// Whether renaming fails if the new name is taken. The protocol says so, but some servers
    /// replace the file. So two files of our own show it once, next to `rel`.
    fn refuses(&self, rel: &str) -> bool {
        let find_out = || -> std::result::Result<bool, SftpError> {
            let Ok(link) = self.pool.lease() else { return Ok(false) };
            let name = || self.path(&join(parent(rel), &format!("{}{TEMP_SUFFIX}", uuid::Uuid::new_v4().simple())));
            let (Ok(a), Ok(b)) = (name(), name()) else { return Ok(false) };
            wait(async {
                for path in [&a, &b] {
                    let h = link.open(path, OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE).await?;
                    link.sftp.close(h).await?;
                }
                let replaced = link.sftp.rename(&a, &b).await;
                let (first, second) = (link.sftp.remove(&a).await, link.sftp.remove(&b).await);
                Ok(matches!(replaced, Err(SftpError::Status(_))) && first.is_ok() && second.is_ok())
            })
        };
        *self.refuses.get_or_init(|| find_out().unwrap_or(false))
    }

    fn look(&self, rel: &str) -> Result<Option<Entry>> {
        // The folder itself may be reached through a link. Inside, links are not followed.
        let top = rel.is_empty();
        let seen = self.ask(rel, |l, p| async move { if top { l.sftp.stat(p).await } else { l.sftp.lstat(p).await } });
        match seen {
            Ok(a) => Ok(Some(entry(file_name(rel), &a.attrs, ""))),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Storage for SftpStorage {
    fn caps(&self) -> Caps {
        Caps { keeps_mtime: true, case_insensitive: false, atomic_write: false, checks_writes: false, checks_reads: true }
    }

    fn display(&self) -> String {
        let s = &self.pool.server;
        format!("sftp://{}@{}:{}{}/", s.login, s.host.to_lowercase(), s.port, self.root)
    }

    fn root_exists(&self) -> Result<bool> {
        match self.look("")? {
            Some(e) if e.kind == Kind::Folder => Ok(true),
            Some(_) => Err(Error::other(text!("error.no_folder", path = self.display()))),
            None => Ok(false),
        }
    }

    fn create_root(&self) -> Result<()> {
        let link = self.pool.lease()?;
        let ends = self.root.match_indices('/').map(|(i, _)| i).chain([self.root.len()]).filter(|i| *i > 0);
        for path in ends.map(|i| &self.root[..i]) {
            let made = wait(link.sftp.mkdir(path, FileAttributes::empty()));
            if let Err(e) = made {
                // It may have been there before.
                if wait(link.sftp.stat(path)).is_err() {
                    return Err(link.error(e, path));
                }
            }
        }
        Ok(())
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let list = |pool: Arc<Pool>, link: Arc<Link>, path: String| async move {
            let h = link.sftp.opendir(&path).await?.handle;
            let mut out = Vec::new();
            // The second question is under way before the first is answered. For most folders
            // the answer to it is that there is nothing more.
            let more = || {
                let (link, h) = (link.clone(), h.clone());
                async move { link.sftp.readdir(h).await }
            };
            let mut asked: FuturesOrdered<_> = (0..if link.openssh { 2 } else { 1 }).map(|_| more()).collect();
            let mut end = Ok(());
            while let Some(answer) = asked.next().await {
                match answer {
                    Ok(names) if end.is_ok() => {
                        out.extend(names.files);
                        asked.push_back(more());
                    }
                    Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => end = Err(None),
                    Err(e) if end.is_ok() => end = Err(Some(e)),
                    _ => {}
                }
            }
            pool.close(Lease::new(&link), h, path);
            match end {
                Err(Some(e)) => Err(e),
                _ => Ok(out),
            }
        };
        self.ask(dir, |link, path| list(self.pool.clone(), link, path)).map(|files| {
            let own = |f: &russh_sftp::protocol::File| matches!(f.filename.as_bytes(), b"." | b"..");
            files
                .iter()
                .filter(|f| !own(f))
                .map(|f| match f.filename.to_str() {
                    Ok(name) => entry(name, &f.attrs, &f.longname),
                    // Nobody could write such a name again exactly, so better leave it alone.
                    Err(_) => Entry { kind: Kind::Special, ..entry(&f.filename.to_string_lossy(), &f.attrs, "") },
                })
                .collect()
        })
    }

    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        self.look(rel)
    }

    fn read(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Opened> {
        let path = self.path(rel)?;
        let (link, h) = retry::persist(ctl, || {
            let link = self.pool.lease()?;
            let h = wait(link.open(&path, OpenFlags::READ)).map_err(|e| link.error(e, &path))?;
            Ok((link, h))
        })?;
        Ok(Opened::new(Download {
            pool: self.pool.clone(),
            request: link.reads,
            link: Some(link),
            h,
            path,
            rel: rel.into(),
            version: version.cloned(),
            ahead: if ctl.is_limited() { AHEAD_LIMITED } else { AHEAD },
            asked: FuturesOrdered::new(),
            next: 0,
            data: (Vec::new(), 0),
            short: false,
            looking: false,
            done: false,
        }))
    }

    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>> {
        let path = self.path(rel)?;
        let link = self.pool.lease()?;
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
        let h = wait(link.open(&path, flags)).map_err(|e| link.error(e, &path))?;
        let ahead = if ctl.is_limited() { AHEAD_LIMITED } else { AHEAD } / link.writes;
        let mut under_way = VecDeque::new();
        // The data may come from another server, so nothing may wait for it as part of a task.
        let mut send = || {
            let mut buf = vec![0u8; link.writes];
            let mut at = 0;
            loop {
                ctl.check()?;
                let mut n = 0;
                while n < buf.len() {
                    match data.read(&mut buf[n..]) {
                        Ok(0) => break,
                        Ok(more) => n += more,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) if ctl.is_cancelled() => return Err(Error::Cancelled),
                        Err(e) => return Err(Error::io(e, rel)),
                    }
                }
                if n == 0 {
                    return Ok(());
                }
                if under_way.len() >= ahead.max(1) {
                    let first: russh_sftp::client::rawsession::PendingWrite = under_way.pop_front().expect("not empty");
                    wait(first).map_err(|e| link.error(e, &path))?;
                }
                under_way.push_back(link.sftp.write_nowait(&h, at, &buf[..n]).map_err(|e| link.error(e, &path))?);
                at += n as u64;
            }
        };
        if let Err(e) = send() {
            self.pool.close(link, h, path);
            return Err(e);
        }
        let written = async {
            for w in under_way {
                w.await?;
            }
            Ok(())
        };
        let seen = wait(async {
            if link.openssh {
                let (written, seen) = tokio::join!(biased; written, link.complete(h, meta));
                return written.and(seen);
            }
            match written.await {
                Ok(()) => link.complete(h, meta).await,
                Err(e) => link.sftp.close(h).await.and(Err(e)),
            }
        });
        seen.map(|a| Some(entry(file_name(rel), &a, ""))).map_err(|e| link.error(e, &path))
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (a, b) = (self.path(from)?, self.path(to)?);
        self.pool.closed(&[&a, &b]);
        let link = self.pool.lease()?;
        if link.posix {
            return wait(link.sftp.posix_rename(&a, &b)).map(|_| ()).map_err(|e| link.error(e, &b));
        }
        // Without a replacement in one step, the old file steps aside until the new one is there.
        let aside = format!("{b}.{}{TEMP_SUFFIX}", uuid::Uuid::new_v4().simple());
        let there = self.look(to)?.is_some();
        if there {
            wait(link.sftp.rename(&b, &aside)).map_err(|e| link.error(e, &b))?;
        }
        if let Err(e) = wait(link.sftp.rename(&a, &b)) {
            if there {
                let _ = wait(link.sftp.rename(&aside, &b));
            }
            return Err(link.error(e, &b));
        }
        if there {
            wait(link.sftp.remove(&aside)).map_err(|e| link.error(e, &aside))?;
        }
        Ok(())
    }

    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        let (a, b) = (self.path(from)?, self.path(to)?);
        if !self.refuses(to) && self.look(to)?.is_some() {
            return Err(Error::Stale(to.into()));
        }
        self.pool.closed(&[&a]);
        let link = self.pool.lease()?;
        wait(link.sftp.rename(&a, &b)).map(|_| ()).map_err(|e| match link.error(e, &b) {
            // The protocol has no code of its own for a name that is taken.
            Error::Other(why) if !matches!(self.look(to), Ok(None)) => {
                if self.look(from).is_ok_and(|f| f.is_some()) { Error::Stale(to.into()) } else { Error::Other(why) }
            }
            other => other,
        })
    }

    fn delete_file(&self, rel: &str) -> Result<()> {
        self.pool.closed(&[&self.path(rel)?]);
        self.ask(rel, |l, p| async move { l.sftp.remove(p).await }).map(|_| ())
    }

    fn delete_dir(&self, rel: &str) -> Result<()> {
        if rel.is_empty() {
            return Err(Error::other(text!("error.delete_root")));
        }
        self.pool.closed(&[&self.path(rel)?]);
        self.ask(rel, |l, p| async move { l.sftp.rmdir(p).await }).map(|_| ())
    }

    fn create_dir(&self, rel: &str) -> Result<()> {
        self.ask(rel, |l, p| async move { l.sftp.mkdir(p, FileAttributes::empty()).await }).map(|_| ())
    }

    fn place(&self) -> Place {
        let place = Place { reads_parts: true, connections: CONNECTIONS, ..Place::remote(&self.pool.server.place()) };
        match self.pool.lease() {
            // Very old versions cannot say when something is on the disk, so there would be no
            // point from which to continue.
            Ok(l) if l.openssh && l.fsync => Place { writes_parts: true, takes_over: l.copies, one_writer: l.windows, ..place },
            _ => place,
        }
    }

    fn part_reader(&self, rel: &str, _version: &Entry, _unbuffered: bool) -> Result<Option<Box<dyn PartReader>>> {
        let (pool, path) = (self.pool.clone(), self.path(rel)?);
        Ok(Some(Box::new(End { pool, root: self.root.clone(), path, rel: rel.into(), flags: OpenFlags::READ, open: None, old: None })))
    }

    fn unfinished(&self, rel: &str, meta: &Entry, _: Layout, _: bool, token: Option<&str>) -> Result<Option<Box<dyn Unfinished>>> {
        let (pool, root) = (self.pool.clone(), self.root.clone());
        let u = Upload { pool, root, path: self.path(rel)?, rel: rel.into(), meta: meta.clone() };
        // A file that is to be continued must be there, and a new one must not.
        let flags = if token.is_some() { OpenFlags::WRITE } else { OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE };
        u.end(flags).file()?;
        Ok(Some(Box::new(u)))
    }

    fn free_space(&self) -> Option<u64> {
        let link = self.pool.lease().ok().filter(|l| l.statvfs)?;
        let s = wait(link.sftp.statvfs(self.path("").ok()?)).ok()?;
        Some(s.blocks_avail.saturating_mul(s.fragment_size))
    }
}

/// Reads a file from the beginning, and asks for the next pieces before they are needed.
struct Download {
    pool: Arc<Pool>,
    link: Option<Lease>,
    h: SftpHandle,
    path: String,
    rel: String,
    version: Option<Entry>,
    request: usize,
    ahead: usize,
    asked: FuturesOrdered<BoxFuture<'static, Reply>>,
    /// Position from which nothing has been asked for yet.
    next: u64,
    /// The piece that is being handed out, and how much of it is gone.
    data: (Vec<u8>, usize),
    /// An answer had less than was asked for. Usually that is the end of the file.
    short: bool,
    /// The question what the file looks like is under way, behind all pieces.
    looking: bool,
    done: bool,
}

enum Reply {
    Piece(u64, usize, std::result::Result<Vec<u8>, SftpError>),
    Look(std::result::Result<FileAttributes, SftpError>),
}

impl Download {
    fn ask(&mut self, at: u64, len: usize, first: bool) {
        let Some(link) = self.link.as_ref().map(|l| l.0.clone()) else { return };
        let h = self.h.clone();
        let one = Box::pin(async move { Reply::Piece(at, len, link.sftp.read(h, at, len as u32).await.map(|d| d.data)) });
        if first {
            self.asked.push_front(one);
        } else {
            self.asked.push_back(one);
        }
    }

    /// Everything that has not been asked for, as far as it is time to do so.
    fn ask_ahead(&mut self) {
        let size = self.version.as_ref().map(|v| v.size);
        // Without a known size, it may well be a tiny file.
        let most = if size.is_none() && self.next == 0 { 2 } else { (self.ahead / self.request).max(1) };
        while self.asked.len() < most && size.map_or(!self.short || self.asked.is_empty(), |s| self.next < s) {
            let len = size.map_or(self.request, |s| (s - self.next).min(self.request as u64) as usize);
            self.ask(self.next, len, false);
            self.next += len as u64;
        }
        // What somebody else writes into the open file changes its time. So asking once, after
        // everything has been read, is enough.
        if size == Some(self.next) && !self.looking {
            let Some(link) = self.link.as_ref().map(|l| l.0.clone()) else { return };
            if !link.openssh && !self.asked.is_empty() {
                return;
            }
            let h = self.h.clone();
            self.asked.push_back(Box::pin(async move { Reply::Look(link.sftp.fstat(h).await.map(|a| a.attrs)) }));
            self.looking = true;
        }
    }

    /// The next piece, or nothing at the end.
    fn piece(&mut self) -> Result<Vec<u8>> {
        loop {
            self.ask_ahead();
            let Some(reply) = wait(self.asked.next()) else { return Ok(Vec::new()) };
            let failed = |e| match &self.link {
                Some(l) => l.error(e, &self.path),
                None => Error::Network(self.path.as_str().into()),
            };
            let stale = || Error::Stale(self.rel.clone());
            match reply {
                Reply::Piece(_, len, Ok(data)) if data.is_empty() || data.len() > len => return Err(stale()),
                Reply::Piece(at, len, Ok(data)) => {
                    if data.len() < len {
                        self.short = true;
                        self.ask(at + data.len() as u64, len - data.len(), true);
                    }
                    return Ok(data);
                }
                Reply::Piece(_, _, Err(SftpError::Status(s))) if s.status_code == StatusCode::Eof => {
                    if self.version.is_some() {
                        return Err(stale());
                    }
                    self.asked.clear();
                    return Ok(Vec::new());
                }
                Reply::Look(Ok(now)) => {
                    if self.version.as_ref().is_some_and(|v| !entry("", &now, "").same_version(v)) {
                        return Err(stale());
                    }
                }
                Reply::Piece(_, _, Err(e)) | Reply::Look(Err(e)) => return Err(failed(e)),
            }
        }
    }
}
impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The kind of error survives the way through the reading interface.
        let pack = |e: Error| io::Error::other(e);
        while self.data.1 == self.data.0.len() {
            if self.done || buf.is_empty() {
                return Ok(0);
            }
            self.data = (self.piece().map_err(pack)?, 0);
            self.done = self.data.0.is_empty();
        }
        let rest = &self.data.0[self.data.1..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.data.1 += n;
        Ok(n)
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        if let Some(link) = self.link.take() {
            self.pool.close(link, self.h.clone(), std::mem::take(&mut self.path));
        }
    }
}

/// A file that is read or written at any position.
struct End {
    pool: Arc<Pool>,
    root: String,
    path: String,
    rel: String,
    flags: OpenFlags,
    open: Option<(Lease, SftpHandle)>,
    /// The version that parts are taken over from, open on the same connection, and its path.
    old: Option<(SftpHandle, String)>,
}

impl End {
    fn file(&mut self) -> Result<(&Lease, &SftpHandle)> {
        if self.open.as_ref().is_some_and(|(l, _)| l.broken.load(Ordering::Relaxed)) {
            (self.open, self.old) = (None, None);
        }
        if self.open.is_none() {
            if self.flags.contains(OpenFlags::WRITE) {
                self.pool.closed(&[&self.path]);
            }
            let link = self.pool.lease()?;
            let h = wait(link.open(&self.path, self.flags)).map_err(|e| link.error(e, &self.path))?;
            self.open = Some((link, h));
        }
        let (link, h) = self.open.as_ref().expect("opened above");
        Ok((link, h))
    }
}

impl Drop for End {
    fn drop(&mut self) {
        if let Some((link, h)) = self.open.take() {
            if let Some((old, path)) = self.old.take() {
                self.pool.close(Lease::new(&link.0), old, path);
            }
            self.pool.close(link, h, self.path.clone());
        }
    }
}

impl PartReader for End {
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        let (path, rel) = (self.path.clone(), self.rel.clone());
        let (link, h) = self.file()?;
        let most = (pace.slice() / link.reads).max(1);
        let one = |from: usize, len: usize| async move {
            (from, len, link.sftp.read(h.clone(), at + from as u64, len as u32).await)
        };
        wait(async {
            let mut asked = FuturesOrdered::new();
            let mut next = 0;
            loop {
                while asked.len() < most && next < buf.len() {
                    let len = link.reads.min(buf.len() - next);
                    asked.push_back(one(next, len));
                    next += len;
                }
                let Some((from, len, answer)) = asked.next().await else { return Ok(()) };
                let data = match answer {
                    Ok(d) if !d.data.is_empty() && d.data.len() <= len => d.data,
                    // Shorter than it was.
                    Ok(_) => return Err(Error::Stale(rel)),
                    Err(SftpError::Status(s)) if s.status_code == StatusCode::Eof => return Err(Error::Stale(rel)),
                    Err(e) => return Err(link.error(e, &path)),
                };
                buf[from..from + data.len()].copy_from_slice(&data);
                if data.len() < len {
                    asked.push_front(one(from + data.len(), len - data.len()));
                }
                pace.moved(data.len())?;
            }
        })
    }
}

impl PartWriter for End {
    fn write_part(&mut self, _number: usize, at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
        let path = self.path.clone();
        let (link, h) = self.file()?;
        let most = (pace.slice() / link.writes).max(1);
        wait(async {
            let failed = |e| link.error(e, &path);
            let mut under_way = VecDeque::new();
            let mut pieces = data.chunks(link.writes);
            let mut next = at;
            loop {
                while under_way.len() < most {
                    let Some(p) = pieces.next() else { break };
                    under_way.push_back((p.len(), link.sftp.write_nowait(h, next, p).map_err(failed)?));
                    next += p.len() as u64;
                }
                let Some((n, first)) = under_way.pop_front() else { return Ok(()) };
                first.await.map_err(failed)?;
                pace.moved(n)?;
            }
        })
    }

    fn read_back(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        self.read_at(at, buf, pace)
    }

    fn flush(&mut self) -> Result<()> {
        let path = self.path.clone();
        let (link, h) = self.file()?;
        match link.fsync {
            true => wait(link.sftp.fsync(h.clone())).map(|_| ()).map_err(|e| link.error(e, &path)),
            false => Ok(()),
        }
    }

    fn take_over(&mut self, _number: usize, at: u64, len: usize, old: &Old) -> Result<()> {
        let path = format!("{}/{}", self.root, old.rel);
        self.file()?;
        let (link, new) = self.open.as_ref().expect("opened above");
        let failed = |e| link.error(e, &path);
        if self.old.is_none() {
            let h = wait(link.open(&path, OpenFlags::READ)).map_err(failed)?;
            self.old = Some((h, path.clone()));
        }
        let (h, _) = self.old.as_ref().expect("opened above");
        let now = wait(async {
            link.copy_data(h, new, at, len as u64).await?;
            // It has to be the known version after copying, too.
            link.sftp.fstat(h.clone()).await
        });
        match entry("", &now.map_err(failed)?.attrs, "").same_version(&old.version) {
            true => Ok(()),
            false => Err(Error::Stale(old.rel.clone())),
        }
    }
}

/// A file that is being uploaded in parts, under its temporary name.
struct Upload {
    pool: Arc<Pool>,
    root: String,
    path: String,
    rel: String,
    meta: Entry,
}

impl Upload {
    fn end(&self, flags: OpenFlags) -> End {
        let (pool, root) = (self.pool.clone(), self.root.clone());
        End { pool, root, path: self.path.clone(), rel: self.rel.clone(), flags, open: None, old: None }
    }
}

impl Unfinished for Upload {
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        Ok(Box::new(self.end(OpenFlags::READ | OpenFlags::WRITE)))
    }
    fn finish(&self, _over: Option<&Entry>) -> Result<Option<Entry>> {
        self.pool.closed(&[&self.path]);
        let link = self.pool.lease()?;
        let failed = |e| link.error(e, &self.path);
        let h = wait(link.open(&self.path, OpenFlags::WRITE)).map_err(failed)?;
        let seen = wait(link.complete(h, &self.meta)).map_err(failed)?;
        Ok(Some(entry(file_name(&self.rel), &seen, "")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_works_in_threads_of_another_runtime() {
        let asked = || wait(async { tokio::time::timeout(Duration::from_millis(5), std::future::pending::<()>()).await.is_err() });
        assert!(asked());
        for mut other in [tokio::runtime::Builder::new_current_thread(), tokio::runtime::Builder::new_multi_thread()] {
            assert!(other.build().unwrap().block_on(async { asked() }));
        }
    }

    #[test]
    fn fingerprints_are_the_same_however_they_are_written() {
        let d = "uNiVztksCsDhcc0u9e8BrTYJ1HnfUvYtCWmGIGRkJHQ";
        for f in [format!("SHA256:{d}"), d.to_string(), format!("{d}="), format!("ssh-ed25519 255 {d}="), format!("256 SHA256:{d} me@host (ED25519)")] {
            assert_eq!(digest(&f), d, "{f}");
        }
        assert_ne!(digest("SHA256:other"), d);
    }

    #[test]
    fn kinds_of_entries() {
        let a = |mode| FileAttributes { permissions: mode, size: Some(7), mtime: Some(5), ..FileAttributes::empty() };
        let kind = |mode, long| entry("x", &a(mode), long).kind;
        assert_eq!(kind(Some(0o100_644), ""), Kind::File);
        assert_eq!(kind(Some(0o040_755), ""), Kind::Folder);
        assert_eq!(kind(Some(0o120_777), ""), Kind::Special);
        // Servers that leave out the kind usually show it in the text for people.
        assert_eq!((kind(None, "drwxr-xr-x 1 a a"), kind(None, "lrwxrwxrwx 1 a a"), kind(None, "-rw-r--r-- 1")), (Kind::Folder, Kind::Special, Kind::File));
        let e = entry("x", &a(Some(0o100_755)), "");
        assert_eq!((e.size, e.mtime, attr::mode(e.attrs)), (7, 5_000_000_000, Some(0o755)));
    }
}
