//! Folders that OneSync offers on another computer. See `direct` for the protocol.

use super::sftp::{runtime, wait};
use super::*;
use crate::direct::{self, broken, receive, send, Answer, Ask, Code, Item, Look, Version};
use crate::transfer::parts::{Old, Pace};
use crate::transfer::retry;
use blake3::Hash;
use quinn::{Connection, Endpoint, RecvStream, SendStream, VarInt};
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

const CONNECT_TIME: Duration = Duration::from_secs(20);
/// Requests under way at the same time. They share one connection.
const REQUESTS: usize = 8;
/// Connections for large files. A single one keeps one processor busy with encryption, which is
/// not enough for a fast line.
const LINES: usize = 4;

#[derive(Clone)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub folder: String,
    /// The access code that the server shows.
    pub code: String,
}

struct Link {
    server: Server,
    code: Code,
    /// The connection, and what the server said about itself.
    open: Mutex<Option<(Endpoint, Connection, Welcome)>>,
}

#[derive(Clone)]
struct Welcome {
    case_insensitive: bool,
}

impl Link {
    fn place(&self) -> String {
        format!("{}:{}", self.server.host.to_lowercase(), self.server.port)
    }

    /// A working connection. Whoever comes while it is being made waits for it.
    fn connection(&self) -> Result<(Connection, Welcome)> {
        let mut open = self.open.lock();
        if let Some((_, c, w)) = open.as_ref().filter(|(_, c, _)| c.close_reason().is_none()) {
            return Ok((c.clone(), w.clone()));
        }
        *open = None;
        let new = wait(async { tokio::time::timeout(CONNECT_TIME, self.connect()).await });
        let new = new.unwrap_or_else(|_| Err(Error::Network(text!("error.no_answer", place = self.place()))))?;
        let (_, c, w) = open.insert(new);
        Ok((c.clone(), w.clone()))
    }

    async fn connect(&self) -> Result<(Endpoint, Connection, Welcome)> {
        let shown = |e: &dyn std::fmt::Display| Error::Network(format!("{}: {e}", self.place()).into());
        let addresses = tokio::net::lookup_host((self.server.host.as_str(), self.server.port)).await.map_err(|e| shown(&e))?;
        let mut last = Error::Network(text!("error.no_answer", place = self.place()));
        for to in addresses {
            let own: SocketAddr = if to.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
            let made = direct::socket(own).and_then(|s| {
                let runs_on = quinn::default_runtime().ok_or(io::ErrorKind::Other)?;
                Endpoint::new(Default::default(), None, s, runs_on)
            });
            let endpoint = made.map_err(|e| shown(&e))?;
            let connecting = endpoint.connect_with(direct::client_config(&self.code)?, to, "onesync").map_err(|e| shown(&e))?;
            match connecting.await {
                Ok(c) => {
                    let w = self.greet(&c).await?;
                    return Ok((endpoint, c, w));
                }
                // An alert of TLS, which has its own range of numbers: a server with another key.
                Err(quinn::ConnectionError::TransportError(e)) if (0x100..0x200).contains(&u64::from(e.code)) => {
                    return Err(Error::AccessDenied(self.place()));
                }
                Err(e) => last = shown(&e),
            }
        }
        Err(last)
    }

    async fn greet(&self, c: &Connection) -> Result<Welcome> {
        let hello = Ask::Hello { secret: self.code.secret_text(), folder: self.server.folder.clone() };
        let (answer, _) = ask(c, &hello, &[], &mut |_| Ok(())).await?;
        match answer {
            Answer::Welcome { case_insensitive, .. } => Ok(Welcome { case_insensitive }),
            Answer::Failed { kind: direct::Failure::Denied, .. } => Err(Error::AccessDenied(self.place())),
            other => Err(unexpected(other)),
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some((endpoint, c, _)) = self.open.get_mut().take() {
            c.close(VarInt::from_u32(0), b"");
            // The farewell is still on its way.
            runtime().spawn(async move { tokio::time::timeout(Duration::from_secs(3), endpoint.wait_idle()).await });
        }
    }
}


fn unexpected(a: Answer) -> Error {
    match a.check() {
        Err(e) => e,
        Ok(_) => Error::other(text!("error.internal")),
    }
}

/// Send a question, possibly with data, and get the beginning of the answer. `sent` hears how
/// far the data has come.
async fn ask(c: &Connection, question: &Ask, data: &[u8], sent: &mut dyn FnMut(usize) -> Result<()>) -> Result<(Answer, RecvStream)> {
    let (mut to, mut from) = c.open_bi().await.map_err(broken)?;
    send(&mut to, question).await?;
    let given = give(&mut to, data, sent).await;
    match given {
        // The other side has refused it and says why.
        Err(Error::Network(_)) => {}
        Err(e) => return Err(e),
        Ok(()) => {
            let _ = to.finish();
        }
    }
    Ok((receive(&mut from).await?, from))
}

async fn give(to: &mut SendStream, data: &[u8], sent: &mut dyn FnMut(usize) -> Result<()>) -> Result<()> {
    for piece in data.chunks(direct::PIECE) {
        to.write_all(piece).await.map_err(broken)?;
        sent(piece.len())?;
    }
    Ok(())
}

/// Wait for an answer that may take long, while heeding that somebody stops the job.
fn patiently<T>(ctl: &Control, f: impl Future<Output = Result<T>>) -> Result<T> {
    wait(async {
        tokio::pin!(f);
        loop {
            tokio::select! {
                done = &mut f => return done,
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if ctl.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                }
            }
        }
    })
}

/// Several connections that take turns. Each is made when it is needed for the first time.
struct Lines {
    all: Vec<Arc<Link>>,
    next: AtomicUsize,
}

impl Lines {
    fn next(&self) -> Arc<Link> {
        self.all[self.next.fetch_add(1, Relaxed) % self.all.len()].clone()
    }
}

pub struct OneSyncStorage {
    link: Arc<Link>,
    lines: Arc<Lines>,
    welcome: Welcome,
}

impl OneSyncStorage {
    pub fn open(server: Server) -> Result<Self> {
        let code = Code::parse(&server.code)?;
        let folder = server.folder.replace('\\', "/").trim_matches('/').to_string();
        check_rel(&folder)?;
        let server = Server { folder, ..server };
        let all: Vec<_> = (0..LINES).map(|_| Arc::new(Link { server: server.clone(), code: code.clone(), open: Mutex::new(None) })).collect();
        let link = all[0].clone();
        let (_, welcome) = link.connection()?;
        Ok(Self { link, lines: Arc::new(Lines { all, next: AtomicUsize::new(0) }), welcome })
    }

    /// Ask something that can be asked again if the connection breaks.
    fn ask(&self, question: Ask) -> Result<Answer> {
        self.link.ask(&Control::default(), question)
    }

    /// The same for something that fails when it is done for the second time. `was_it_us` finds
    /// out what happened if the first answer got lost.
    fn change(&self, question: Ask, was_it_us: impl Fn() -> bool) -> Result<()> {
        let mut lost = false;
        let answer = retry::persist(&Control::default(), || {
            let r = self.link.once(&question, &[], &mut |_| Ok(()));
            lost |= matches!(r, Err(Error::Network(_)));
            r
        });
        match answer {
            Err(e) if lost && !matches!(e, Error::Network(_)) && was_it_us() => {
                let _ = e;
                Ok(())
            }
            other => other.map(|_| ()),
        }
    }

    fn gone(&self, rel: &str) -> bool {
        matches!(self.stat(rel), Ok(None))
    }
}

impl Link {
    fn once(&self, question: &Ask, data: &[u8], sent: &mut dyn FnMut(usize) -> Result<()>) -> Result<Answer> {
        let (c, _) = self.connection()?;
        wait(ask(&c, question, data, sent))?.0.check()
    }

    fn ask(&self, ctl: &Control, question: Ask) -> Result<Answer> {
        retry::persist(ctl, || {
            let (c, _) = self.connection()?;
            patiently(ctl, ask(&c, &question, &[], &mut |_| Ok(())))?.0.check()
        })
    }

    /// Checksum of a part of a file, calculated where it is.
    fn hash(&self, ctl: &Control, rel: &str, version: Option<Version>, at: u64, len: u64, stored: bool) -> Result<Hash> {
        match self.ask(ctl, Ask::Hash { rel: rel.into(), version, at, len, stored })? {
            Answer::Text(t) => Hash::from_hex(t).map_err(broken),
            other => Err(unexpected(other)),
        }
    }

    fn done(&self, ctl: &Control, question: Ask) -> Result<()> {
        match self.ask(ctl, question)? {
            Answer::Done => Ok(()),
            other => Err(unexpected(other)),
        }
    }
}

fn item(a: Answer) -> Result<Option<Entry>> {
    match a {
        Answer::Item(i) => Ok(i.map(Into::into)),
        other => Err(unexpected(other)),
    }
}

/// A name from another computer, which is not trusted.
fn named(list: Vec<Item>) -> Vec<Entry> {
    list.into_iter().map(Entry::from).filter(|e| !e.name.is_empty() && !e.name.contains('/')).collect()
}

impl Storage for OneSyncStorage {
    fn caps(&self) -> Caps {
        Caps {
            keeps_mtime: true,
            case_insensitive: self.welcome.case_insensitive,
            atomic_write: true,
            checks_writes: true,
            checks_reads: true,
        }
    }

    fn display(&self) -> String {
        format!("onesync://{}/{}", self.link.place(), self.link.server.folder)
    }

    fn root_exists(&self) -> Result<bool> {
        match self.ask(Ask::RootExists)? {
            Answer::Yes(there) => Ok(there),
            other => Err(unexpected(other)),
        }
    }

    fn create_root(&self) -> Result<()> {
        self.link.done(&Control::default(), Ask::CreateRoot)
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let question = Ask::List { dir: dir.into() };
        retry::persist(&Control::default(), || {
            let (c, _) = self.link.connection()?;
            wait(async {
                let (answer, mut from) = ask(&c, &question, &[], &mut |_| Ok(())).await?;
                let Answer::Data { len } = answer else { return Err(unexpected(answer)) };
                let mut text = vec![0; len as usize];
                from.read_exact(&mut text).await.map_err(broken)?;
                serde_json::from_slice(&text).map(named).map_err(broken)
            })
        })
    }

    fn tree(&self, ctl: &Control, seen: &dyn Fn(usize)) -> Result<Option<HashMap<String, Vec<Entry>>>> {
        let read = || async {
            let (c, _) = self.link.connection()?;
            let (answer, mut from) = ask(&c, &Ask::Tree, &[], &mut |_| Ok(())).await?;
            if !matches!(answer, Answer::Done) {
                return Err(unexpected(answer));
            }
            let (mut tree, mut rest, mut files) = (HashMap::new(), Vec::new(), 0);
            loop {
                let Some(piece) = from.read_chunk(1 << 20, true).await.map_err(broken)? else {
                    // The empty line did not come.
                    return Err(broken("the listing is not complete"));
                };
                rest.extend_from_slice(&piece.bytes);
                let mut done = 0;
                while let Some(n) = rest[done..].iter().position(|b| *b == b'\n') {
                    let line = &rest[done..done + n];
                    if line.is_empty() {
                        return Ok(tree);
                    }
                    let (dir, list): (String, Vec<Item>) = serde_json::from_slice(line).map_err(broken)?;
                    files += list.len();
                    tree.insert(dir, named(list));
                    done += n + 1;
                }
                rest.drain(..done);
                seen(files);
            }
        };
        retry::persist(ctl, || {
            // Connecting blocks, so it happens before.
            self.link.connection()?;
            patiently(ctl, read())
        })
        .map(Some)
    }

    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        check_rel(rel)?;
        item(self.ask(Ask::Stat { rel: rel.into() })?)
    }

    fn read(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Opened> {
        check_rel(rel)?;
        let question = Ask::Read { rel: rel.into(), version: version.map(Version::of), at: 0, len: None };
        let (from, left) = retry::persist(ctl, || self.link.begin_read(&question))?;
        Ok(Opened::new(Download { from, left, done: false, rel: rel.into() }))
    }

    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>> {
        // Small files take the way through `put`, large ones arrive in parts. This is for the
        // few that somebody writes without either, such as records.
        let mut all = Vec::new();
        data.read_to_end(&mut all).map_err(|e| Error::io(e, rel))?;
        let now = self.stat(rel)?;
        let like = Entry { size: all.len() as u64, ..meta.clone() };
        self.put(rel, &all, &like, now.as_ref(), ctl).map(Some)
    }

    fn put(&self, rel: &str, data: &[u8], meta: &Entry, over: Option<&Entry>, ctl: &Control) -> Result<Entry> {
        check_rel(rel)?;
        let look = Look { size: data.len() as u64, ..Look::of(meta) };
        let hash = blake3::hash(data);
        let question = Ask::Put { rel: rel.into(), look, hash: hash.to_hex().to_string(), over: over.map(Version::of) };
        let mut lost = false;
        let done = retry::persist(ctl, || {
            // Everything has been counted when it was read.
            let r = self.link.once(&question, data, &mut |_| ctl.check());
            lost |= matches!(r, Err(Error::Network(_)));
            r
        });
        match done {
            // If only the answer got lost, the file is there.
            Err(e @ Error::Stale(_)) if lost => match self.stat(rel)? {
                Some(now) if (now.size, now.mtime) == (look.size, look.mtime) => {
                    let there = self.link.hash(ctl, rel, Some(Version::of(&now)), 0, now.size, true)?;
                    if there == hash { Ok(now) } else { Err(e) }
                }
                _ => Err(e),
            },
            other => item(other?)?.ok_or_else(|| Error::other(text!("error.internal"))),
        }
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        check_rel(to)?;
        self.change(Ask::Rename { from: from.into(), to: to.into(), replace: true }, || self.gone(from) && !self.gone(to))
    }

    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        check_rel(to)?;
        self.change(Ask::Rename { from: from.into(), to: to.into(), replace: false }, || self.gone(from) && !self.gone(to))
    }

    fn delete_file(&self, rel: &str) -> Result<()> {
        self.change(Ask::DeleteFile { rel: rel.into() }, || self.gone(rel))
    }

    fn delete_dir(&self, rel: &str) -> Result<()> {
        if rel.is_empty() {
            return Err(Error::other(text!("error.delete_root")));
        }
        self.change(Ask::DeleteDir { rel: rel.into() }, || self.gone(rel))
    }

    fn create_dir(&self, rel: &str) -> Result<()> {
        check_rel(rel)?;
        self.change(Ask::CreateDir { rel: rel.into() }, || !self.gone(rel))
    }

    fn place(&self) -> Place {
        Place {
            reads_parts: true,
            writes_parts: true,
            takes_over: true,
            connections: REQUESTS,
            ..Place::remote(&self.link.place())
        }
    }

    fn part_reader(&self, rel: &str, version: &Entry, _: bool) -> Result<Option<Box<dyn PartReader>>> {
        check_rel(rel)?;
        Ok(Some(Box::new(From { link: self.lines.next(), rel: rel.into(), version: Version::of(version) })))
    }

    fn unfinished(&self, rel: &str, meta: &Entry, layout: Layout, _: bool, token: Option<&str>) -> Result<Option<Box<dyn Unfinished>>> {
        check_rel(rel)?;
        let none = Control::default();
        let temp = match token {
            Some(t) => {
                self.link.done(&none, Ask::Resume { temp: t.into(), size: layout.size })?;
                t.to_string()
            }
            None => match self.ask(Ask::Begin { rel: rel.into(), size: layout.size })? {
                Answer::Text(t) => t,
                other => return Err(unexpected(other)),
            },
        };
        Ok(Some(Box::new(Upload { link: self.link.clone(), lines: self.lines.clone(), temp, rel: rel.into(), look: Look { size: layout.size, ..Look::of(meta) } })))
    }

    fn discard(&self, rel: &str, token: &str) -> Result<()> {
        if token.is_empty() {
            return if rel.ends_with(TEMP_SUFFIX) { self.delete_file(rel) } else { Ok(()) };
        }
        match self.link.done(&Control::default(), Ask::Discard { temp: token.into() }) {
            Err(Error::NotFound(_)) => Ok(()),
            other => other,
        }
    }

    fn hash(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Option<Hash>> {
        let now = match version {
            Some(v) => v.clone(),
            None => self.stat(rel)?.ok_or_else(|| Error::NotFound(rel.into()))?,
        };
        self.link.hash(ctl, rel, Some(Version::of(&now)), 0, now.size, false).map(Some)
    }

    fn hash_stored(&self, rel: &str, version: &Entry, at: u64, len: u64, ctl: &Control) -> Result<Option<Hash>> {
        self.link.hash(ctl, rel, Some(Version::of(version)), at, len, true).map(Some)
    }

    fn free_space(&self) -> Option<u64> {
        match self.ask(Ask::Free) {
            Ok(Answer::Number(n)) => n,
            _ => None,
        }
    }
}

impl Link {
    fn begin_read(&self, question: &Ask) -> Result<(RecvStream, u64)> {
        let (c, _) = self.connection()?;
        let (answer, from) = wait(ask(&c, question, &[], &mut |_| Ok(())))?;
        match answer {
            Answer::Data { len } => Ok((from, len)),
            other => Err(unexpected(other)),
        }
    }
}

/// The last byte tells whether the file was the same until the end.
async fn verdict(from: &mut RecvStream, rel: &str) -> Result<()> {
    let mut last = [0];
    from.read_exact(&mut last).await.map_err(broken)?;
    if last == [1] { Ok(()) } else { Err(Error::Stale(rel.into())) }
}

/// Reads a file from beginning to end.
struct Download {
    from: RecvStream,
    left: u64,
    done: bool,
    rel: String,
}

impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        let most = (self.left as usize).min(buf.len());
        let read = wait(async {
            if most == 0 {
                return verdict(&mut self.from, &self.rel).await.map(|()| 0);
            }
            match self.from.read(&mut buf[..most]).await.map_err(broken)? {
                Some(n) => Ok(n),
                None => Err(broken("the file is not complete")),
            }
        });
        let n = read.map_err(io::Error::other)?;
        self.left -= n as u64;
        self.done = most == 0;
        Ok(n)
    }
}

/// Reads parts of a file.
struct From {
    link: Arc<Link>,
    rel: String,
    version: Version,
}

impl PartReader for From {
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        let question = Ask::Read { rel: self.rel.clone(), version: Some(self.version), at, len: Some(buf.len() as u64) };
        let (mut from, len) = self.link.begin_read(&question)?;
        if len != buf.len() as u64 {
            return Err(Error::Stale(self.rel.clone()));
        }
        wait(async {
            for piece in buf.chunks_mut(pace.slice().min(1 << 20)) {
                from.read_exact(piece).await.map_err(broken)?;
                pace.moved(piece.len())?;
            }
            verdict(&mut from, &self.rel).await
        })
    }
}

/// A large file on its way.
struct Upload {
    link: Arc<Link>,
    lines: Arc<Lines>,
    temp: String,
    rel: String,
    look: Look,
}

impl Unfinished for Upload {
    fn token(&self) -> String {
        self.temp.clone()
    }
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        Ok(Box::new(To { link: self.lines.next(), temp: self.temp.clone() }))
    }
    fn finish(&self, over: Option<&Entry>) -> Result<Option<Entry>> {
        let none = Control::default();
        let question = Ask::Finish { temp: self.temp.clone(), rel: self.rel.clone(), look: self.look, over: over.map(Version::of) };
        let mut lost = false;
        let done = retry::persist(&none, || {
            let (c, _) = self.link.connection()?;
            let r = patiently(&none, ask(&c, &question, &[], &mut |_| Ok(()))).and_then(|(a, _)| a.check());
            lost |= matches!(r, Err(Error::Network(_)));
            r
        });
        match done {
            Err(e) if lost && !matches!(e, Error::Network(_)) => {
                // The unfinished file is gone, and one that looks like it has the name.
                let there = item(self.link.ask(&none, Ask::Stat { rel: self.rel.clone() })?)?;
                there.filter(|n| (n.size, n.mtime) == (self.look.size, self.look.mtime)).ok_or(e).map(Some)
            }
            other => item(other?),
        }
    }
}

/// Writes parts of it.
struct To {
    link: Arc<Link>,
    temp: String,
}

impl PartWriter for To {
    fn write_part(&mut self, _: usize, at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
        let (c, _) = self.link.connection()?;
        let question = Ask::Write { temp: self.temp.clone(), at, len: data.len() as u64 };
        let small = pace.slice() < direct::PIECE;
        let answer = wait(async {
            let (mut to, mut from) = c.open_bi().await.map_err(broken)?;
            send(&mut to, &question).await?;
            for piece in data.chunks(if small { pace.slice() } else { direct::PIECE }) {
                if to.write_all(piece).await.is_err() {
                    // The other side has refused it and says why.
                    break;
                }
                pace.moved(piece.len())?;
            }
            let _ = to.finish();
            receive::<Answer>(&mut from).await
        })?;
        match answer.check()? {
            Answer::Done => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn read_back(&mut self, _: u64, _: &mut [u8], _: &mut Pace) -> Result<()> {
        // Never asked for, see below.
        Err(Error::other(text!("error.internal")))
    }

    /// The other side reads it, so that nothing has to come back.
    fn stored_hash(&mut self, at: u64, len: usize, _: &mut Buffer, pace: &mut Pace) -> Result<Hash> {
        self.link.hash(pace.control(), &self.temp, None, at, len as u64, true)
    }

    fn flush(&mut self) -> Result<()> {
        self.link.done(&Control::default(), Ask::Flush { temp: self.temp.clone() })
    }

    fn take_over(&mut self, _: usize, at: u64, len: usize, old: &Old) -> Result<()> {
        let version = Version::of(&old.version);
        self.link.done(&Control::default(), Ask::TakeOver { rel: old.rel.clone(), version, temp: self.temp.clone(), at, len: len as u64 })
    }
}
