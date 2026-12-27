//! Folders on web servers, reached with HTTPS (WebDAV): Nextcloud, ownCloud, many network
//! drives and providers.
//!
//! What servers do with a file that arrives incompletely differs, so every file is sent under
//! a temporary name and renamed once it is complete.

use super::http::{address, decode, encode, http_date, refusal, tag, Body, Reply, Web};
use super::*;
use crate::transfer::parts::Pace;
use crate::transfer::retry;
use base64::Engine as _;
use std::io;
use std::sync::OnceLock;

/// Files up to this size are sent from memory, so that they can be sent again.
const IN_MEMORY: u64 = 8 << 20;
const CONNECTIONS: usize = 6;
/// Useful size of a part when reading.
const PART: u64 = 8 << 20;

const LOOK: &str = "<resourcetype/><getcontentlength/><getlastmodified/><getetag/>";
const SPACE: &str = "<quota-available-bytes/>";

/// Shared with everything that reads a file.
struct Dav {
    web: Web,
    /// Such as `https://cloud.example.com`.
    server: String,
    /// Folder on the server, decoded and without a slash at the end.
    root: String,
    /// `Authorization` header.
    sign_in: Option<String>,
}

pub struct WebdavStorage {
    dav: Arc<Dav>,
    /// The server can send a part of a file.
    ranges: OnceLock<bool>,
}

/// What a server says about one item.
#[derive(Default)]
struct Found {
    /// Names of the path, decoded. `None` for one that is no text.
    path: Vec<Option<String>>,
    folder: bool,
    size: u64,
    mtime: i64,
    tag: Option<String>,
    space: Option<i64>,
}

impl Found {
    fn entry(self) -> Entry {
        // Names that cannot be written the same way again are left alone.
        let name = self.path.into_iter().next_back().unwrap_or_default();
        let kind = match name.as_deref() {
            None => Kind::Special,
            Some(n) if n.contains('/') => Kind::Special,
            _ if self.folder => Kind::Folder,
            _ => Kind::File,
        };
        let size = if kind == Kind::File { self.size } else { 0 };
        Entry { name: name.unwrap_or_else(|| "?".into()), kind, size, mtime: self.mtime, attrs: 0, tag: self.tag }
    }
}

/// Take the path of an item apart, whether it comes with the name of the server or not.
fn names(href: &str) -> Vec<Option<String>> {
    let href = href.trim();
    let path = match href.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, p)| p),
        None => href,
    };
    path.split('/').filter(|n| !n.is_empty()).map(decode).collect()
}

impl Dav {
    fn url(&self, rel: &str, folder: bool) -> Result<String> {
        check_rel(rel)?;
        let slash = |s: &str| if s.is_empty() { "" } else { "/" };
        let end = if folder { "/" } else { "" };
        Ok(format!("{}{}{}{}{end}", self.server, encode(&self.root, false), slash(rel), encode(rel, false)))
    }

    fn send(&self, method: &str, url: &str, more: &[(&str, String)], body: Body, what: &str) -> Result<Reply> {
        let mut headers = more.to_vec();
        headers.extend(self.sign_in.iter().map(|s| ("authorization", s.clone())));
        self.web.send(method, url, &headers, body, what)
    }

    /// The same, for requests with one good answer.
    fn ask(&self, method: &str, url: &str, more: &[(&str, String)], body: Body, what: &str) -> Result<Reply> {
        let reply = self.send(method, url, more, body, what)?;
        match reply.status {
            // An answer in several parts is about what went wrong.
            207 if method != "PROPFIND" => Err(refusal(207, what, "")),
            200..=299 => Ok(reply),
            status => Err(self.failure(status, reply, what)),
        }
    }

    fn failure(&self, status: u16, reply: Reply, what: &str) -> Error {
        // Going there would tell another server the password.
        if let (300..=399, Some(to)) = (status, reply.header("location")) {
            return Error::other(text!("error.moved", place = self.server.as_str(), address = to));
        }
        let mut why = String::new();
        // Nextcloud and its relatives explain themselves. Others send web pages.
        if reply.header("content-type").is_some_and(|t| t.contains("xml")) {
            let _ = reply.xml(|path, text| {
                if path.last().is_some_and(|n| n == "message") {
                    why = text.into();
                }
            });
        }
        refusal(status, what, &why)
    }

    /// Ask for properties of an item, and with `inside` of everything directly in it.
    fn look(&self, rel: &str, folder: bool, inside: bool, wanted: &str) -> Result<Vec<Found>> {
        let xml = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><propfind xmlns=\"DAV:\"><prop>{wanted}</prop></propfind>");
        let headers = [("depth", if inside { "1" } else { "0" }.to_string()), ("content-type", "application/xml; charset=utf-8".into())];
        let what = if rel.is_empty() { self.display() } else { rel.to_string() };
        let ask = |url: &str| self.send("PROPFIND", url, &headers, Body::Data(xml.as_bytes()), &what);
        let mut reply = ask(&self.url(rel, folder)?)?;
        if !folder && matches!(reply.status, 301 | 302 | 307 | 308) {
            // Some servers insist on a slash at the end of a folder.
            reply = ask(&self.url(rel, true)?)?;
        }
        if reply.status != 207 {
            return Err(match reply.status {
                200..=299 | 405 | 501 => Error::other(text!("error.no_webdav", address = self.display())),
                status => self.failure(status, reply, &what),
            });
        }
        let (mut out, mut item, mut new) = (Vec::new(), Found::default(), Found::default());
        let mut good = false;
        let read = reply.xml(|path, text| {
            let names: Vec<&str> = path.iter().skip(2).map(String::as_str).collect();
            match names[..] {
                ["href"] => item.path = self::names(text),
                ["propstat", "prop", "resourcetype", "collection"] => new.folder = true,
                ["propstat", "prop", "getcontentlength"] => new.size = text.trim().parse().unwrap_or(0),
                ["propstat", "prop", "getlastmodified"] => new.mtime = http_date(text).unwrap_or(0),
                ["propstat", "prop", "getetag"] => new.tag = tag(text),
                ["propstat", "prop", "quota-available-bytes"] => new.space = text.trim().parse().ok(),
                ["propstat", "status"] => good = text.split_whitespace().nth(1) == Some("200"),
                // Properties that a server does not know come in a group of their own.
                ["propstat"] => {
                    let new = std::mem::take(&mut new);
                    if std::mem::take(&mut good) {
                        item = Found { path: std::mem::take(&mut item.path), ..new };
                    }
                }
                [] if path.len() == 2 => out.push(std::mem::take(&mut item)),
                _ => {}
            }
        });
        read.map_err(|e| Error::Network(format!("{what}: {e}").into()))?;
        Ok(out)
    }

    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        match self.look(rel, rel.is_empty(), false, LOOK) {
            Ok(mut found) => match found.pop() {
                Some(f) => Ok(Some(Entry { name: file_name(rel).into(), ..f.entry() })),
                None => Err(Error::Network(text!("error.answer_incomplete", path = rel))),
            },
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn display(&self) -> String {
        format!("{}{}/", self.server, self.root)
    }

    /// Whether an answer is about this version of a file.
    fn is_about(&self, reply: &Reply, rel: &str, version: &Entry, whole: bool) -> bool {
        let now = Entry {
            name: file_name(rel).into(),
            kind: Kind::File,
            size: match reply.header("content-length").and_then(|l| l.parse().ok()) {
                Some(size) if whole => size,
                _ => version.size,
            },
            mtime: reply.header("last-modified").and_then(http_date).unwrap_or(version.mtime),
            attrs: 0,
            tag: reply.header("etag").and_then(tag),
        };
        now.same_version(version)
    }
}

impl WebdavStorage {
    pub fn open(url: &str, login: &str, password: &str) -> Result<Self> {
        let url = url.trim().trim_end_matches('/');
        let host = url.find("://").map_or(0, |i| i + 3);
        let (server, path) = url.split_at(url[host..].find('/').map_or(url.len(), |i| host + i));
        let uri = address(server)?;
        let server = format!("{}://{}", uri.scheme_str().unwrap_or("https"), uri.authority().map_or("", |a| a.as_str()));
        // Addresses are copied from browsers as well as typed by hand.
        let root = decode(path).unwrap_or_else(|| path.into());
        check_rel(root.trim_start_matches('/'))?;
        let sign_in = (!login.is_empty()).then(|| {
            let both = base64::engine::general_purpose::STANDARD.encode(format!("{login}:{password}"));
            format!("Basic {both}")
        });
        let web = Web::new(uri.authority().map_or("", |a| a.as_str()));
        Ok(Self { dav: Arc::new(Dav { web, server, root, sign_in }), ranges: OnceLock::new() })
    }

    /// Requests that change nothing, or the same thing again, may be repeated.
    fn again<T>(&self, op: impl FnMut() -> Result<T>) -> Result<T> {
        retry::persist(&Control::default(), op)
    }

    fn change(&self, method: &str, rel: &str, folder: bool, more: &[(&str, String)]) -> Result<()> {
        let url = self.dav.url(rel, folder)?;
        self.dav.ask(method, &url, more, Body::Nothing, rel).map(|_| ())
    }

    /// Rename an item. `Overwrite: F` makes the server refuse to replace anything.
    fn move_to(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        let over = if replace { "T" } else { "F" };
        let headers = [("destination", self.dav.url(to, false)?), ("overwrite", over.into())];
        let mut lost = false;
        let moved = self.again(|| self.change("MOVE", from, false, &headers).inspect_err(|e| lost |= retry::is_passing(e)));
        match moved {
            // Perhaps an earlier attempt worked, and only its answer got lost.
            Err(e @ (Error::Stale(_) | Error::NotFound(_))) if lost => {
                match (self.stat(from)?, self.stat(to)?) {
                    (None, Some(_)) => Ok(()),
                    _ => Err(e),
                }
            }
            Err(Error::Stale(_)) => Err(Error::Stale(to.into())),
            other => other,
        }
    }
}

impl Storage for WebdavStorage {
    fn caps(&self) -> Caps {
        // There is no common way to set the time of a file. Nextcloud and ownCloud have one.
        let keeps_mtime = self.dav.root.contains("/remote.php/");
        Caps { keeps_mtime, case_insensitive: false, atomic_write: false, checks_writes: false, checks_reads: true }
    }

    fn display(&self) -> String {
        self.dav.display()
    }

    fn root_exists(&self) -> Result<bool> {
        match self.again(|| self.dav.stat(""))? {
            Some(e) if e.kind == Kind::File => Err(Error::other(text!("error.no_folder", path = self.display()))),
            found => Ok(found.is_some()),
        }
    }

    fn create_root(&self) -> Result<()> {
        // Everything that is missing on the way. Folders above may not be visible.
        let mut missing = vec![self.dav.root.as_str()];
        loop {
            let last = *missing.last().expect("never empty");
            let url = format!("{}{}/", self.dav.server, encode(last, false));
            match self.dav.ask("MKCOL", &url, &[], Body::Nothing, last) {
                Ok(_) => drop(missing.pop()),
                // The folder above does not exist.
                Err(Error::Stale(_) | Error::NotFound(_)) if last.matches('/').count() > 1 && missing.len() < 64 => {
                    missing.push(last.rsplit_once('/').map_or("", |(above, _)| above));
                    continue;
                }
                Err(e) => return Err(e),
            }
            if missing.is_empty() {
                return Ok(());
            }
        }
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let found = self.again(|| self.dav.look(dir, true, true, LOOK))?;
        // The folder itself is part of the answer. Behind a gateway its path may be another one
        // than outside, so it is recognized by being the shortest.
        let own = found.iter().map(|f| f.path.len()).min().unwrap_or(0);
        Ok(found.into_iter().filter(|f| f.path.len() == own + 1).map(Found::entry).collect())
    }

    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        self.again(|| self.dav.stat(rel))
    }

    fn read(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Opened> {
        let url = self.dav.url(rel, false)?;
        let reply = retry::persist(ctl, || self.dav.ask("GET", &url, &[], Body::Nothing, rel))?;
        if version.is_some_and(|v| !self.dav.is_about(&reply, rel, v, true)) {
            return Err(Error::Stale(rel.into()));
        }
        Ok(Opened::new(Download { data: Box::new(reply.data()), dav: self.dav.clone(), rel: rel.into(), version: version.cloned() }))
    }

    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>> {
        let url = self.dav.url(rel, false)?;
        let headers = [("x-oc-mtime", meta.mtime.div_euclid(1_000_000_000).to_string())];
        if meta.size > IN_MEMORY {
            self.dav.ask("PUT", &url, &headers, Body::Stream(data, meta.size), rel)?;
        } else {
            let mut all = Vec::with_capacity(meta.size as usize);
            pump(data, &mut all, ctl, rel)?;
            retry::persist(ctl, || self.dav.ask("PUT", &url, &headers, Body::Data(&all), rel).map(|_| ()))?;
        }
        // Only a look at the file under its final name tells how listings will show it.
        Ok(None)
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.move_to(from, to, true)
    }

    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        self.move_to(from, to, false)
    }

    fn delete_file(&self, rel: &str) -> Result<()> {
        self.again(|| self.change("DELETE", rel, false, &[]))
    }

    fn delete_dir(&self, rel: &str) -> Result<()> {
        if rel.is_empty() {
            return Err(Error::other(text!("error.delete_root")));
        }
        // The server would delete everything inside, too.
        if !self.list(rel)?.is_empty() {
            return Err(Error::other(text!("error.not_empty", path = rel)));
        }
        self.change("DELETE", rel, true, &[])
    }

    fn create_dir(&self, rel: &str) -> Result<()> {
        self.change("MKCOL", rel, true, &[])
    }

    fn place(&self) -> Place {
        Place { reads_parts: true, part: PART, connections: CONNECTIONS, ..Place::remote(self.dav.server.as_str()) }
    }

    fn part_reader(&self, rel: &str, version: &Entry, _: bool) -> Result<Option<Box<dyn PartReader>>> {
        let url = self.dav.url(rel, false)?;
        let able = match self.ranges.get() {
            Some(able) => *able,
            None => {
                let first = [("range", "bytes=0-0".to_string())];
                let able = self.again(|| self.dav.ask("GET", &url, &first, Body::Nothing, rel))?.status == 206;
                *self.ranges.get_or_init(|| able)
            }
        };
        let part = Part { dav: self.dav.clone(), url, rel: rel.into(), version: version.clone() };
        Ok(able.then(|| Box::new(part) as Box<dyn PartReader>))
    }

    fn free_space(&self) -> Option<u64> {
        // Negative numbers mean that there is no limit, or that nobody knows.
        let found = self.dav.look("", true, false, SPACE).ok()?;
        found.first()?.space.and_then(|s| u64::try_from(s).ok())
    }
}

/// A whole file. Whether it was still the same at the end shows only afterwards.
struct Download {
    data: Box<dyn Read + Send>,
    dav: Arc<Dav>,
    rel: String,
    /// Not checked yet.
    version: Option<Entry>,
}

impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(buf)?;
        if n == 0 && !buf.is_empty() {
            if let Some(v) = self.version.take() {
                let now = retry::persist(&Control::default(), || self.dav.stat(&self.rel)).map_err(io::Error::other)?;
                if !now.is_some_and(|now| now.same_version(&v)) {
                    return Err(io::Error::other(Error::Stale(self.rel.clone())));
                }
            }
        }
        Ok(n)
    }
}

/// Reads parts of a file.
struct Part {
    dav: Arc<Dav>,
    url: String,
    rel: String,
    version: Entry,
}

impl PartReader for Part {
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        let range = [("range", format!("bytes={at}-{}", at + buf.len() as u64 - 1))];
        let reply = match self.dav.ask("GET", &self.url, &range, Body::Nothing, &self.rel) {
            // Shorter than it was.
            Err(Error::Other(t)) if t.to_string().contains("(HTTP 416)") || t.to_string().ends_with("HTTP 416") => {
                return Err(Error::Stale(self.rel.clone()));
            }
            other => other?,
        };
        if reply.status != 206 {
            return Err(Error::other(text!("error.no_parts", path = self.rel.as_str())));
        }
        if !self.dav.is_about(&reply, &self.rel, &self.version, false) {
            return Err(Error::Stale(self.rel.clone()));
        }
        reply.fill(buf, pace, &self.rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_understood_however_they_are_written() {
        let url = |a: &str, rel: &str| WebdavStorage::open(a, "", "").unwrap().dav.url(rel, false).unwrap();
        let both = "https://cloud.example.com/my%20files/%C3%BC/a%23b";
        assert_eq!(url("https://cloud.example.com/my files/ü/", "a#b"), both);
        assert_eq!(url("https://cloud.example.com/my%20files/%C3%BC", "a#b"), both);
        assert_eq!(url("cloud.example.com:8443", "a/b"), "https://cloud.example.com:8443/a/b");
        assert_eq!(WebdavStorage::open("https://c.example.com/x/", "", "").unwrap().display(), "https://c.example.com/x/");
        for bad in ["http://cloud.example.com/", "https://c.example.com/a/../b", ""] {
            assert!(WebdavStorage::open(bad, "", "").is_err(), "{bad}");
        }
    }

    #[test]
    fn paths_in_answers() {
        let some = |v: &[&str]| v.iter().map(|s| Some(s.to_string())).collect::<Vec<_>>();
        assert_eq!(names("/dav/a%20b/"), some(&["dav", "a b"]));
        assert_eq!(names("https://x.example.com:80/dav/%C3%BC"), some(&["dav", "ü"]));
        assert_eq!(names("https://x.example.com"), some(&[]));
        assert_eq!(names("/a%2Fb/%FF"), [Some("a/b".to_string()), None], "a slash within a name, and no text");
    }
}
