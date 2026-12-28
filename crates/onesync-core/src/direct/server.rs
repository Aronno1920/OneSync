//! Offers a folder to other computers.
//!
//! The same precautions apply as for local copies: files are written under a temporary name,
//! handed to the disk, compared on request and only then renamed, and nothing is replaced that
//! the other side does not know.

use super::*;
use crate::config::DataDir;
use crate::secret;
use crate::storage::local::LocalStorage;
use crate::storage::sftp::runtime;
use crate::storage::{ensure_unchanged, file_name, join, parent, temp_name, temp_prefix, Control, Storage, TEMP_SUFFIX};
use crate::transfer::native::{self, PartFile, Seen, Whole};
use crate::transfer::parts::{Buffer, Pace};
use crate::transfer::{facts::Place, local};
use aws_lc_rs::signature::Ed25519KeyPair;
use base64::engine::general_purpose::STANDARD;
use blake3::Hash;
use parking_lot::{Condvar, Mutex};
use quinn::{Connection, Endpoint, Incoming};
use rustls::pki_types::PrivateKeyDer;
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::sign::CertifiedKey;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::time::SystemTime;
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;

/// Time for a new connection to say who it is.
const HELLO_TIME: Duration = Duration::from_secs(10);
/// More connections than this at the same time are refused.
const MOST_CONNECTIONS: usize = 200;
/// From this number on, senders have to prove that their address is real.
const SUSPICIOUS: usize = 20;
/// An unfinished file that nobody has touched for this long is deleted.
const FORGOTTEN: Duration = Duration::from_secs(30 * 24 * 3600);
/// Begin the names of temporary files.
const COMPLETE: &str = "server, complete files";
const PARTS: &str = "server, files in parts";

pub type Say = Arc<dyn Fn(Text) + Send + Sync>;

/// The folder that is offered, and how.
pub struct Offer {
    pub folder: String,
    pub address: SocketAddr,
    pub read_only: bool,
    /// Old access codes stop working.
    pub new_code: bool,
}

/// All addresses of this computer. Some have no IPv6.
pub fn everywhere(port: u16) -> SocketAddr {
    let all = SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
    match socket((Ipv6Addr::UNSPECIFIED, 0).into()) {
        Ok(_) => all,
        Err(_) => (Ipv4Addr::UNSPECIFIED, port).into(),
    }
}

/// Runs until it is dropped.
pub struct Server {
    endpoint: Endpoint,
    code: Code,
}

impl Server {
    pub fn start(data: &DataDir, offer: Offer, say: Say) -> Result<Self> {
        let (key, code) = identity(data, offer.new_code)?;
        let folder = LocalStorage::new(&offer.folder)?;
        if !folder.root_exists()? {
            return Err(Error::NotFound(folder.display().into()));
        }
        let shared = Arc::new(Shared {
            folder: offer.folder,
            read_only: offer.read_only,
            secret: blake3::hash(code.secret_text().as_bytes()),
            flusher: Flusher::default(),
            writing: Mutex::default(),
            present: Mutex::default(),
            say,
        });
        let io = |e: std::io::Error| Error::io(e, offer.address);
        let _inside = runtime().enter();
        let socket = socket(offer.address).map_err(io)?;
        let runs_on = quinn::default_runtime().expect("this thread belongs to it");
        let endpoint = Endpoint::new(Default::default(), Some(server_config(&key)?), socket, runs_on).map_err(io)?;
        let accepting = endpoint.clone();
        runtime().spawn(async move {
            while let Some(new) = accepting.accept().await {
                match accepting.open_connections() {
                    n if n > MOST_CONNECTIONS => new.refuse(),
                    n if n > SUSPICIOUS && !new.remote_address_validated() => drop(new.retry()),
                    _ => drop(tokio::spawn(welcome(shared.clone(), new))),
                }
            }
        });
        Ok(Self { endpoint, code })
    }

    pub fn port(&self) -> u16 {
        self.endpoint.local_addr().map_or(0, |a| a.port())
    }

    /// What the other side needs besides the address.
    pub fn code(&self) -> String {
        self.code.to_string()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.endpoint.close(VarInt::from_u32(0), b"");
    }
}

/// The key that this computer identifies itself with, and the access code that belongs to it.
fn identity(data: &DataDir, new_code: bool) -> Result<(Vec<u8>, Code)> {
    #[derive(Serialize, Deserialize)]
    struct Stored {
        key: String,
        secret: String,
    }
    let path = data.0.join("server.json");
    let internal = || Error::other(text!("error.internal"));
    let stored = match std::fs::read(&path) {
        Ok(text) if !new_code => {
            let s: Stored = serde_json::from_slice(&text).map_err(|e| Error::other(format!("{}: {e}", path.display())))?;
            Some((secret::unprotect(&s.key)?, secret::unprotect(&s.secret)?))
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::io(e, path.display())),
        _ => None,
    };
    if let Some((key, secret)) = stored {
        let key = STANDARD.decode(key).map_err(|_| internal())?;
        let secret = URL_SAFE_NO_PAD.decode(secret).ok().and_then(|s| s.try_into().ok()).ok_or_else(internal)?;
        let code = Code { key: *blake3::hash(&public(&key)?.0).as_bytes(), secret };
        return Ok((key, code));
    }
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| internal())?.as_ref().to_vec();
    let code = Code::new(&public(&key)?.0)?;
    let s = Stored { key: secret::protect(&STANDARD.encode(&key))?, secret: secret::protect(&code.secret_text())? };
    let text = serde_json::to_string_pretty(&s).map_err(|_| internal())?;
    std::fs::write(&path, text).map_err(|e| Error::io(e, path.display()))?;
    Ok((key, code))
}

/// The public half of a key as it is sent, and the private half.
fn public(key: &[u8]) -> Result<(Vec<u8>, Arc<dyn rustls::sign::SigningKey>)> {
    let private = PrivateKeyDer::Pkcs8(key.to_vec().into());
    let private = provider().key_provider.load_private_key(private).map_err(|e| Error::other(e.to_string()))?;
    let public = private.public_key().ok_or_else(|| Error::other(text!("error.internal")))?.to_vec();
    Ok((public, private))
}

fn server_config(key: &[u8]) -> Result<quinn::ServerConfig> {
    let internal = |e: &dyn std::fmt::Display| Error::other(e.to_string());
    let (public, private) = public(key)?;
    let own = Arc::new(CertifiedKey::new(vec![CertificateDer::from(public)], private));
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| internal(&e))?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(own)));
    tls.alpn_protocols = vec![PROTOCOL.into()];
    let quic = quinn::crypto::rustls::QuicServerConfig::try_from(tls).map_err(|e| internal(&e))?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(quic));
    config.transport_config(Arc::new(transport()));
    Ok(config)
}

// ---------------------------------------------------------------- connections

/// What all connections have in common.
struct Shared {
    folder: String,
    read_only: bool,
    secret: Hash,
    flusher: Flusher,
    /// Temporary names of complete files that are being written.
    writing: Mutex<HashSet<String>>,
    /// Computers that are connected, and with how many connections.
    present: Mutex<HashMap<IpAddr, usize>>,
    say: Say,
}

async fn welcome(shared: Arc<Shared>, new: Incoming) {
    let from = new.remote_address().ip().to_canonical();
    let Ok(connection) = new.await else { return };
    let hello = tokio::time::timeout(HELLO_TIME, hello(&shared, &connection)).await;
    let session = match hello {
        Ok(Ok(s)) => Arc::new(s),
        Ok(Err(e)) => {
            if matches!(e, Error::AccessDenied(_)) {
                (shared.say)(text!("serve.refused", address = from.to_string()));
            }
            // The answer has to arrive before the connection ends.
            let _ = tokio::time::timeout(Duration::from_secs(5), connection.closed()).await;
            return connection.close(VarInt::from_u32(1), b"");
        }
        Err(_) => return connection.close(VarInt::from_u32(1), b""),
    };
    let is_new = {
        let mut present = shared.present.lock();
        let n = present.entry(from).or_default();
        *n += 1;
        *n == 1
    };
    if is_new {
        (shared.say)(text!("serve.connected", address = from.to_string()));
    }
    while let Ok((to, from)) = connection.accept_bi().await {
        tokio::spawn(session.clone().serve(to, from));
    }
    let has_left = {
        let mut present = shared.present.lock();
        let left = present.get(&from).map_or(0, |n| n - 1);
        match left {
            0 => present.remove(&from),
            _ => present.insert(from, left),
        };
        left == 0
    };
    if has_left {
        (shared.say)(text!("serve.left", address = from.to_string()));
    }
}

impl Shared {
    /// What went wrong. Where the offered folder is on this computer is nobody else's business.
    fn refusal(&self, e: &Error) -> Answer {
        let mut answer = Answer::from(e);
        if let Answer::Failed { text, .. } = &mut answer {
            let folder = LocalStorage::new(&self.folder).map_or(self.folder.clone(), |st| st.display());
            // Texts with several parts are JSON, where a backslash is written twice.
            for f in [folder.replace('\\', r"\\"), folder] {
                *text = text.replace(f.trim_end_matches(['\\', '/']), "…");
            }
        }
        answer
    }
}

async fn hello(shared: &Arc<Shared>, connection: &Connection) -> Result<Session> {
    let (mut to, mut from) = connection.accept_bi().await.map_err(broken)?;
    let opened = match receive(&mut from).await? {
        // Comparing checksums takes the same time however much of them is right.
        Ask::Hello { secret, folder } if blake3::hash(secret.as_bytes()) == shared.secret => {
            let shared = shared.clone();
            blocking(move || Session::open(shared, &folder)).await
        }
        Ask::Hello { .. } => {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Err(Error::AccessDenied(String::new()))
        }
        _ => return Err(broken("no greeting")),
    };
    let answer = match &opened {
        Ok(s) => Answer::Welcome {
            program: env!("CARGO_PKG_VERSION").into(),
            case_insensitive: s.st.caps().case_insensitive,
        },
        Err(e) => shared.refusal(e),
    };
    super::send(&mut to, &answer).await?;
    let _ = to.finish();
    opened
}

/// Run something that waits for the disk.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    spawn_blocking(work).await.unwrap_or_else(|_| Err(Error::other(text!("error.internal"))))
}

/// One client, with the folder that it has chosen.
struct Session {
    shared: Arc<Shared>,
    st: LocalStorage,
    place: Place,
}

type Body = mpsc::Receiver<Result<Vec<u8>>>;

impl Session {
    fn open(shared: Arc<Shared>, folder: &str) -> Result<Self> {
        let folder = folder.replace('\\', "/");
        let folder = folder.trim_matches('/');
        let outer = LocalStorage::new(&shared.folder)?;
        // It may still have to be created.
        guard_if_there(&outer, folder)?;
        let path = outer.plain_path(folder);
        let st = LocalStorage::new(path.to_str().ok_or_else(|| Error::other(text!("error.internal")))?)?;
        let place = st.place();
        Ok(Self { shared, st, place })
    }

    /// Answer one request.
    async fn serve(self: Arc<Self>, mut to: SendStream, mut from: RecvStream) {
        let Ok(ask) = receive::<Ask>(&mut from).await else { return };
        let shared = self.shared.clone();
        let done = self.answer(ask, &mut to, &mut from).await;
        if let Err(e) = done {
            // Where the answer had begun, it ends without the proper end.
            if super::send(&mut to, &shared.refusal(&e)).await.is_err() {
                return;
            }
        }
        let _ = to.finish();
        // Forgotten data would only be discarded.
        let _ = to.stopped().await;
    }

    async fn answer(self: Arc<Self>, ask: Ask, to: &mut SendStream, from: &mut RecvStream) -> Result<()> {
        if self.shared.read_only && changes(&ask) {
            return Err(Error::AccessDenied(self.st.display()));
        }
        let answer = match ask {
            Ask::Read { rel, version, at, len } => return self.read(to, rel, version, at, len).await,
            Ask::Tree => return self.tree(to).await,
            Ask::List { dir } => {
                let list = blocking(move || self.list(&dir)).await?;
                let text = serde_json::to_vec(&list).map_err(broken)?;
                super::send(to, &Answer::Data { len: text.len() as u64 }).await?;
                return to.write_all(&text).await.map_err(broken);
            }
            Ask::Put { rel, look, hash, over } => self.put(from, rel, look, hash, over).await?,
            Ask::Write { temp, at, len } => {
                let path = self.temp(&temp)?;
                into(from, path, at, len).await?;
                Answer::Done
            }
            Ask::Hash { rel, version, at, len, stored } => {
                let ctl = Arc::new(Control::default());
                let (s, c) = (self.clone(), ctl.clone());
                let work = blocking(move || s.hash(&rel, version, at, len, stored, &c));
                tokio::select! {
                    done = work => Answer::Text(done?.to_hex().to_string()),
                    // Nobody is interested any more.
                    _ = to.stopped() => {
                        ctl.cancel();
                        return Err(Error::Cancelled);
                    }
                }
            }
            other => blocking(move || self.act(other)).await?,
        };
        super::send(to, &answer).await
    }

    fn act(&self, ask: Ask) -> Result<Answer> {
        Ok(match ask {
            Ask::RootExists => Answer::Yes(self.st.root_exists()?),
            Ask::CreateRoot => done(self.st.create_root())?,
            Ask::Free => Answer::Number(self.st.free_space()),
            Ask::Stat { rel } => {
                guard_if_there(&self.st, parent(&rel))?;
                Answer::Item(self.st.stat(&rel)?.map(Into::into))
            }
            Ask::Begin { rel, size } => {
                let temp = join(parent(&rel), &temp_name(PARTS));
                PartFile::create(&self.path(&temp)?, size).map_err(|e| Error::io(e, &rel))?;
                Answer::Text(temp)
            }
            Ask::Resume { temp, size } => {
                let path = self.temp(&temp)?;
                match std::fs::metadata(path) {
                    Ok(md) if md.len() == size => Answer::Done,
                    _ => return Err(Error::Stale(temp)),
                }
            }
            Ask::TakeOver { rel, version, temp, at, len } => {
                let to = PartFile::open_target(&self.temp(&temp)?, false).map_err(|e| Error::io(e, &temp))?;
                let ctl = Control::default();
                self.pieces(&rel, Some(version), at, len, false, &ctl, |at, piece| to.write_at(at, piece).map_err(|e| Error::io(e, &temp)))?;
                Answer::Done
            }
            Ask::Flush { temp } => {
                let file = PartFile::open_target(&self.temp(&temp)?, false);
                done(file.and_then(|f| f.flush()).map_err(|e| Error::io(e, &temp)))?
            }
            Ask::Finish { temp, rel, look, over } => {
                let path = self.temp(&temp)?;
                native::dress_path(&path, &seen(&look)).map_err(|e| Error::io(e, &rel))?;
                let w = native::open_copy(&path).map_err(|e| Error::io(e, &rel))?;
                Answer::Item(Some(self.publish(w, &path, &rel, None, over)?))
            }
            Ask::Discard { temp } => {
                self.temp(&temp)?;
                done(self.st.delete_file(&temp))?
            }
            Ask::Rename { from, to, replace } => {
                (self.path(&from)?, self.path(&to)?);
                done(if replace { self.st.rename(&from, &to) } else { self.st.rename_new(&from, &to) })?
            }
            Ask::DeleteFile { rel } => {
                self.path(&rel)?;
                done(self.st.delete_file(&rel))?
            }
            Ask::DeleteDir { rel } => {
                self.path(&rel)?;
                done(self.st.delete_dir(&rel))?
            }
            Ask::CreateDir { rel } => {
                self.path(&rel)?;
                done(self.st.create_dir(&rel))?
            }
            // All others have been handled already.
            _ => return Err(Error::other(text!("error.internal"))),
        })
    }

    /// Path of something inside the folder.
    fn path(&self, rel: &str) -> Result<PathBuf> {
        guard(&self.st, parent(rel))?;
        self.st.local_path(rel).ok_or_else(|| Error::other(text!("error.bad_name", path = rel)))
    }

    /// Path of an unfinished file. Others cannot be written to.
    fn temp(&self, temp: &str) -> Result<PathBuf> {
        let name = file_name(temp);
        if !name.starts_with(&temp_prefix(PARTS)) || !name.ends_with(TEMP_SUFFIX) {
            return Err(Error::other(text!("error.bad_name", path = temp)));
        }
        self.path(temp)
    }

    fn list(&self, dir: &str) -> Result<Vec<Item>> {
        guard(&self.st, dir)?;
        let mut list = self.st.list(dir)?;
        list.retain(|e| !self.clean(dir, e));
        Ok(list.into_iter().map(Into::into).collect())
    }

    /// Delete what an earlier run of this server has left behind, and what nobody finishes.
    fn clean(&self, dir: &str, e: &Entry) -> bool {
        if e.kind != Kind::File || !e.name.ends_with(TEMP_SUFFIX) || self.shared.read_only {
            return false;
        }
        let old = || SystemTime::now().duration_since(SystemTime::UNIX_EPOCH + Duration::from_nanos(e.mtime.max(0) as u64)).is_ok_and(|d| d > FORGOTTEN);
        let gone = (e.name.starts_with(&temp_prefix(COMPLETE)) && !self.shared.writing.lock().contains(&e.name))
            || (e.name.starts_with(&temp_prefix(PARTS)) && old());
        if gone {
            let _ = self.st.delete_file(&join(dir, &e.name));
        }
        // They are nobody else's business.
        gone || e.name.starts_with(&temp_prefix(COMPLETE))
    }

    /// One line for every folder, and an empty one at the end. A folder that cannot be read has
    /// no line, so that the other side asks for it and hears why.
    async fn tree(self: Arc<Self>, to: &mut SendStream) -> Result<()> {
        super::send(to, &Answer::Done).await?;
        let (lines, mut ready) = mpsc::channel::<Vec<u8>>(16);
        let work = spawn_blocking(move || {
            let mut todo = vec![String::new()];
            let mut block = Vec::new();
            while let Some(dir) = todo.pop() {
                let Ok(list) = self.list(&dir) else { continue };
                todo.extend(list.iter().filter(|i| i.k == 'd').map(|i| join(&dir, &i.n)));
                if serde_json::to_writer(&mut block, &(dir, list)).is_err() {
                    return;
                }
                block.push(b'\n');
                if (block.len() > 64 << 10 || todo.is_empty()) && lines.blocking_send(std::mem::take(&mut block)).is_err() {
                    return;
                }
            }
            let _ = lines.blocking_send([&block[..], b"\n"].concat());
        });
        while let Some(block) = ready.recv().await {
            to.write_all(&block).await.map_err(broken)?;
        }
        work.await.map_err(broken)
    }

    /// Read a range of a file piece by piece. Fails if it is not that version, or not any more.
    #[allow(clippy::too_many_arguments)]
    fn pieces(
        &self,
        rel: &str,
        version: Option<Version>,
        at: u64,
        len: u64,
        stored: bool,
        ctl: &Control,
        mut use_it: impl FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let path = self.path(rel)?;
        self.look(rel, version)?;
        let mut from = local::reader(&path, stored)?;
        // Past the cache, the disk serves every request separately, so few large ones are faster.
        let most = if stored { 32 * PIECE } else { PIECE };
        let mut buf = Buffer::new(most.min(len.next_multiple_of(4096) as usize));
        let (mut at, end) = (at, at + len);
        while at < end {
            let piece = buf.get((end - at).min(most as u64) as usize);
            from.read_at(at, piece, &mut Pace::uncounted(ctl))?;
            use_it(at, piece)?;
            at += piece.len() as u64;
        }
        self.look(rel, version).map(|_| ())
    }

    /// A file as it is now, if it is the version that is wanted.
    fn look(&self, rel: &str, version: Option<Version>) -> Result<Entry> {
        let missing = || Error::NotFound(rel.into());
        let now = match version {
            Some(v) => ensure_unchanged(&self.st, rel, Some(&v.entry()))?,
            None => self.st.stat(rel)?,
        };
        // A link could lead anywhere.
        now.filter(|e| e.kind == Kind::File).ok_or_else(missing)
    }

    fn hash(&self, rel: &str, version: Option<Version>, at: u64, len: u64, stored: bool, ctl: &Control) -> Result<Hash> {
        let mut hash = blake3::Hasher::new();
        self.pieces(rel, version, at, len, stored, ctl, |_, piece| {
            hash.update(piece);
            Ok(())
        })?;
        Ok(hash.finalize())
    }

    async fn read(self: Arc<Self>, to: &mut SendStream, rel: String, version: Option<Version>, at: u64, len: Option<u64>) -> Result<()> {
        let (ready, mut body) = mpsc::channel(4);
        let s = self.clone();
        let work = spawn_blocking(move || {
            let opened = s.path(&rel).and_then(|_| s.look(&rel, version));
            let e = match opened {
                Ok(e) => e,
                Err(e) => return drop(ready.blocking_send(Err(e))),
            };
            let len = len.unwrap_or(e.size.saturating_sub(at));
            if at + len > e.size {
                return drop(ready.blocking_send(Err(Error::Stale(rel))));
            }
            // The answer in front, and the verdict behind.
            let mut first = Vec::new();
            let text = serde_json::to_vec(&Answer::Data { len }).expect("a plain structure");
            first.extend((text.len() as u32).to_le_bytes());
            first.extend(text);
            let mut left = len;
            let ctl = Control::default();
            let done = s.pieces(&rel, Some(Version::of(&e)), at, len, false, &ctl, |_, piece| {
                let mut block = std::mem::take(&mut first);
                block.extend(piece);
                left -= piece.len() as u64;
                match left {
                    // Together with the verdict.
                    0 => first = block,
                    _ => ready.blocking_send(Ok(block)).map_err(|_| Error::Cancelled)?,
                }
                Ok(())
            });
            match done {
                Err(e) if !matches!(e, Error::Stale(_)) => drop(ready.blocking_send(Err(e))),
                other => {
                    first.push(other.is_ok() as u8);
                    let _ = ready.blocking_send(Ok(first));
                }
            }
        });
        let sent = pass_on(&mut body, to).await;
        drop(body);
        work.await.map_err(broken)?;
        sent
    }

    async fn put(self: Arc<Self>, from: &mut RecvStream, rel: String, look: Look, hash: String, over: Option<Version>) -> Result<Answer> {
        let hash = Hash::from_hex(hash).map_err(broken)?;
        let name = temp_name(COMPLETE);
        let temp = join(parent(&rel), &name);
        self.shared.writing.lock().insert(name.clone());
        let mut guard = Temporary { session: self.clone(), temp: temp.clone(), name, created: false };
        let small = look.size <= PIECE as u64;
        let mut data = vec![0; if small { look.size as usize } else { 0 }];
        if small {
            from.read_exact(&mut data).await.map_err(broken)?;
        } else {
            let (s, r, t) = (self.clone(), rel.clone(), temp.clone());
            blocking(move || PartFile::create(&s.path(&t)?, look.size).map_err(|e| Error::io(e, &r))).await?;
            guard.created = true;
            into(from, self.path(&temp)?, 0, look.size).await?;
        }
        guard.created = true;
        let item = blocking(move || {
            let path = self.path(&temp)?;
            let shown = |e| Error::io(e, &rel);
            let w = if small {
                native::write_whole(&path, &data, &seen(&look)).map_err(shown)?
            } else {
                native::dress_path(&path, &seen(&look)).map_err(shown)?;
                native::open_copy(&path).map_err(shown)?
            };
            self.publish(w, &path, &rel, Some(hash), over)
        })
        .await?;
        guard.created = false;
        Ok(Answer::Item(Some(item)))
    }

    /// Hand a finished file to the disk, compare it and give it its name.
    fn publish(&self, w: Whole, temp: &std::path::Path, rel: &str, hash: Option<Hash>, over: Option<Version>) -> Result<Item> {
        let w = Arc::new(w);
        self.shared.flusher.flush(&w).map_err(|e| Error::io(e, rel))?;
        if let Some(h) = hash {
            let mut buf = Buffer::new((w.seen.size as usize + 1).next_multiple_of(4096).min(PIECE));
            if native::hash_stored(temp, &mut buf, &Control::default())? != h {
                return Err(Error::other(text!("error.copy_differs", path = rel)));
            }
        }
        let to = self.path(rel)?;
        if let Some(v) = over {
            ensure_unchanged(&self.st, rel, Some(&v.entry()))?;
        }
        native::publish(&w.file, temp, &to, over.is_some()).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists if over.is_none() => Error::Stale(rel.into()),
            _ => Error::io(e, rel),
        })?;
        let Seen { size, mtime, attrs } = w.seen;
        drop(w);
        let entry = match self.place.is_exact() {
            true => Entry { name: file_name(rel).into(), kind: Kind::File, size, mtime, attrs, tag: None },
            false => self.look(rel, None)?,
        };
        Ok(entry.into())
    }
}

fn done(r: Result<()>) -> Result<Answer> {
    r.map(|()| Answer::Done)
}

fn seen(l: &Look) -> Seen {
    Seen { size: l.size, mtime: l.mtime, attrs: l.attrs }
}

fn changes(ask: &Ask) -> bool {
    !matches!(
        ask,
        Ask::Hello { .. } | Ask::RootExists | Ask::Free | Ask::List { .. } | Ask::Tree | Ask::Stat { .. } | Ask::Read { .. } | Ask::Hash { .. }
    )
}

/// Links are never followed, because they could lead out of the folder that is offered. All
/// folders on the way to `dir` have to be real ones.
fn guard(st: &LocalStorage, dir: &str) -> Result<()> {
    match st.stat(dir)? {
        None if !dir.is_empty() => Err(Error::NotFound(dir.into())),
        _ => guard_if_there(st, dir),
    }
}

/// The same for something that need not exist.
fn guard_if_there(st: &LocalStorage, dir: &str) -> Result<()> {
    let mut dir = dir;
    while !dir.is_empty() {
        if st.stat(dir)?.is_some_and(|e| e.kind != Kind::Folder) {
            return Err(Error::NotFound(dir.into()));
        }
        dir = parent(dir);
    }
    Ok(())
}

/// The first piece decides whether the answer is an error. After that, a stream without the
/// proper end says that something went wrong.
async fn pass_on(body: &mut Body, to: &mut SendStream) -> Result<()> {
    let mut begun = false;
    while let Some(piece) = body.recv().await {
        match piece {
            Ok(p) => to.write_chunk(p.into()).await.map_err(broken)?,
            Err(e) if !begun => return Err(e),
            Err(_) => {
                let _ = to.reset(VarInt::from_u32(1));
                return Ok(());
            }
        }
        begun = true;
    }
    Ok(())
}

/// Write what arrives into a file that is there already.
async fn into(from: &mut RecvStream, path: PathBuf, mut at: u64, len: u64) -> Result<()> {
    let (ready, mut pieces) = mpsc::channel::<(u64, Vec<u8>)>(4);
    let work = blocking(move || {
        let shown = |e| Error::io(e, path.display());
        let file = PartFile::open_target(&path, false).map_err(shown)?;
        while let Some((at, piece)) = pieces.blocking_recv() {
            file.write_at(at, &piece).map_err(shown)?;
        }
        Ok(())
    });
    let read = async {
        let end = at + len;
        while at < end {
            let mut piece = vec![0; (end - at).min(PIECE as u64) as usize];
            from.read_exact(&mut piece).await.map_err(broken)?;
            let n = piece.len() as u64;
            if ready.send((at, piece)).await.is_err() {
                // The other half says why.
                break;
            }
            at += n;
        }
        drop(ready);
        Ok(())
    };
    let (read, written) = tokio::join!(read, work);
    written.and(read)
}

/// Removes a temporary file unless it got its name.
struct Temporary {
    session: Arc<Session>,
    temp: String,
    name: String,
    created: bool,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let (s, temp, name, created) = (self.session.clone(), std::mem::take(&mut self.temp), std::mem::take(&mut self.name), self.created);
        let clean = move || {
            if created {
                let _ = s.st.delete_file(&temp);
            }
            s.shared.writing.lock().remove(&name);
        };
        if created {
            drop(spawn_blocking(clean));
        } else {
            clean();
        }
    }
}

/// Waits for the disk on behalf of all files that arrive at about the same time, because that
/// takes no longer than for a single one.
#[derive(Default)]
struct Flusher {
    state: Mutex<Queue>,
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    waiting: Vec<(u64, Arc<Whole>)>,
    done: HashMap<u64, std::io::Result<()>>,
    next: u64,
    busy: bool,
}

impl Flusher {
    fn flush(&self, w: &Arc<Whole>) -> std::io::Result<()> {
        let mut q = self.state.lock();
        let own = q.next;
        q.next += 1;
        q.waiting.push((own, w.clone()));
        loop {
            if let Some(r) = q.done.remove(&own) {
                return r;
            }
            if q.busy {
                self.changed.wait(&mut q);
                continue;
            }
            q.busy = true;
            let group = std::mem::take(&mut q.waiting);
            drop(q);
            let all = native::flush_all(&group.iter().map(|(_, w)| &w.file).collect::<Vec<_>>());
            // If something is wrong, everybody hears about the own file.
            let results: Vec<_> = group.iter().map(|(n, w)| (*n, if all.is_ok() { Ok(()) } else { w.file.sync_all() })).collect();
            drop(group);
            q = self.state.lock();
            q.done.extend(results);
            q.busy = false;
            self.changed.notify_all();
        }
    }
}
