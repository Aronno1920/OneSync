//! Cloud storage with the interface of Amazon S3, which most providers offer: Amazon,
//! Backblaze, Cloudflare, Google (with HMAC keys), Hetzner, IONOS, MinIO, Wasabi and others.
//!
//! - An object appears only once it is complete, so no temporary names are needed.
//! - The server compares a checksum (SHA-256) of everything that it receives.
//! - Writing and reading are bound to a version (`If-Match`), so nothing that somebody else has
//!   written in the meantime is overwritten.
//! - There are no folders. An empty object whose name ends with `/` stands for one, as in
//!   other programs.
//! - Original modification times are kept with the object in the same way as in rclone.

use super::http::{address, encode, http_date, refusal, tag, Body, Reply, Web};
use super::*;
use crate::transfer::parts::{Old, Pace};
use crate::transfer::retry;
use chrono::{DateTime, Utc};
use aws_lc_rs::{digest, hmac};
use std::collections::BTreeMap;

/// Useful size of a part. The least that the providers accept is 5 MB.
const PART: u64 = 8 << 20;
const CONNECTIONS: usize = 8;
/// Larger objects cannot be copied with a single request.
const LARGEST_COPY: u64 = 5 << 30;
/// Name for the modification time, which rclone and others use, too.
const MTIME: &str = "x-amz-meta-mtime";

pub struct Account {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
    pub path_style: bool,
}

/// Shared with threads that read or write parts.
struct Bucket {
    web: Web,
    account: Account,
    /// Such as `https://bucket.s3.amazonaws.com`, or with the bucket in the path.
    base: String,
    host: String,
    /// What stands before every key in the path that is signed.
    path: String,
    /// Whether the provider heeds the condition that nothing may be there yet.
    absent: Heeds,
    /// Whether it heeds the condition that a certain version must be there.
    same: Heeds,
}

/// Some providers refuse conditions for writing, and some ignore them silently.
#[derive(Default)]
struct Heeds(AtomicU32);

impl Heeds {
    const YES: u32 = 1;
    const NO: u32 = 2;
    fn is(&self, answer: u32) -> bool {
        self.0.load(Ordering::Relaxed) == answer
    }
    fn set(&self, answer: u32) {
        self.0.store(answer, Ordering::Relaxed);
    }
}

pub struct S3Storage {
    bucket: Arc<Bucket>,
    /// Empty, or ends with `/`.
    prefix: String,
    /// Folders that are known to have an object of their own.
    marked: Mutex<HashSet<String>>,
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn mac(key: &[u8], data: &str) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes()).as_ref().to_vec()
}

/// The `Authorization` header of version 4. `headers` have lower-case names and are sorted, and
/// so is the encoded `query`. All of them are signed.
fn authorization(a: &Account, method: &str, path: &str, query: &str, headers: &[(&str, String)], body: &str, time: &str) -> String {
    let signed: Vec<&str> = headers.iter().map(|h| h.0).collect();
    let signed = signed.join(";");
    let listed: String = headers.iter().map(|(n, v)| format!("{n}:{}\n", v.trim())).collect();
    let request = format!("{method}\n{path}\n{query}\n{listed}\n{signed}\n{body}");
    let day = &time[..8];
    let scope = format!("{day}/{}/s3/aws4_request", a.region);
    let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", sha256(request.as_bytes()));
    let key = [day, &a.region, "s3", "aws4_request"].iter().fold(format!("AWS4{}", a.secret_key).into_bytes(), |k, part| mac(&k, part));
    format!("AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={signed},Signature={}", a.access_key, hex(&mac(&key, &text)))
}

/// Message of an answer in XML, such as `NoSuchKey: The specified key does not exist.`
fn message(reply: Reply) -> (String, String) {
    let (mut code, mut text) = (String::new(), String::new());
    let _ = reply.xml(|path, t| match path.last().map(String::as_str) {
        Some("Code") => code = t.into(),
        Some("Message") => text = t.into(),
        _ => {}
    });
    let whole = if text.is_empty() { code.clone() } else { format!("{code}: {text}") };
    (code, whole)
}

impl Bucket {
    fn new(mut account: Account) -> Result<Self> {
        let uri = address(&account.endpoint)?;
        let authority = uri.authority().map(|a| a.to_string()).unwrap_or_default();
        let above = uri.path().trim_end_matches('/');
        account.bucket = account.bucket.trim().trim_matches('/').to_string();
        if account.region.trim().is_empty() {
            // `s3.eu-central-1.amazonaws.com` says it itself. Others hardly care.
            let mut names = authority.split('.').skip_while(|n| *n != "s3").skip(1);
            account.region = names.next().filter(|n| n.contains('-')).unwrap_or("us-east-1").into();
        }
        // A certificate for all buckets does not cover names with dots.
        let in_path = account.path_style || account.bucket.contains('.') || uri.host().is_some_and(|h| h == "localhost" || h.starts_with('[') || h.parse::<std::net::Ipv4Addr>().is_ok());
        let (host, path) = match in_path {
            true => (authority, format!("{above}/{}", encode(&account.bucket, true))),
            false => (format!("{}.{authority}", account.bucket), above.to_string()),
        };
        let base = format!("{}://{host}", uri.scheme_str().unwrap_or("https"));
        Ok(Self { web: Web::new(&host), account, base, host, path, absent: Heeds::default(), same: Heeds::default() })
    }

    /// Send a signed request. `what` is the name for messages.
    fn send(&self, method: &str, key: &str, query: &[(&str, &str)], more: &[(&str, String)], body: Body, what: &str) -> Result<Reply> {
        let hash = match &body {
            Body::Data(d) | Body::Paced(d, _) => sha256(d),
            Body::Nothing => sha256(b""),
            Body::Stream(..) => "UNSIGNED-PAYLOAD".into(),
        };
        let time = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let path = format!("{}/{}", self.path, encode(key, false));
        let mut query: Vec<String> = query.iter().map(|(n, v)| format!("{}={}", encode(n, true), encode(v, true))).collect();
        query.sort();
        let query = query.join("&");
        let mut headers = vec![("host", self.host.clone()), ("x-amz-content-sha256", hash.clone()), ("x-amz-date", time.clone())];
        headers.extend(more.iter().cloned());
        headers.sort();
        let signature = authorization(&self.account, method, &path, &query, &headers, &hash, &time);
        // Every client adds this one itself.
        headers.retain(|h| h.0 != "host");
        headers.push(("authorization", signature));
        let url = format!("{}{path}{}{query}", self.base, if query.is_empty() { "" } else { "?" });
        self.web.send(method, &url, &headers, body, what)
    }

    /// The same, for requests with one good answer.
    fn ask(&self, method: &str, key: &str, query: &[(&str, &str)], more: &[(&str, String)], body: Body, what: &str) -> Result<Reply> {
        let reply = self.send(method, key, query, more, body, what)?;
        match reply.status {
            200..=299 => Ok(reply),
            301 | 307 | 308 => {
                let region = reply.header("x-amz-bucket-region").unwrap_or("?").to_string();
                Err(Error::other(text!("error.bucket_elsewhere", bucket = self.account.bucket.as_str(), region = region)))
            }
            status => {
                let (code, text) = message(reply);
                Err(match code.as_str() {
                    // Nothing that a missing file could be mistaken for.
                    "NoSuchBucket" => Error::DeviceNotFound(text!("error.no_bucket", bucket = self.account.bucket.as_str())),
                    "RequestTimeTooSkewed" => Error::other(text!("error.clock")),
                    "SlowDown" | "InternalError" | "ServiceUnavailable" | "RequestTimeout" => Error::Network(format!("{what}: {text}").into()),
                    _ => refusal(status, what, &text),
                })
            }
        }
    }

    fn heeds(&self, over: Option<&Entry>) -> &Heeds {
        if over.is_some() { &self.same } else { &self.absent }
    }

    /// The condition for replacing `over`, or for creating something new.
    fn condition(&self, over: Option<&Entry>) -> Option<(&'static str, String)> {
        if self.heeds(over).is(Heeds::NO) {
            return None;
        }
        match over.map(|o| o.tag.as_deref()) {
            None => Some(("if-none-match", "*".into())),
            Some(tag) => tag.map(|t| ("if-match", format!("\"{t}\""))),
        }
    }
    fn head(&self, key: &str, what: &str) -> Result<Option<Entry>> {
        let reply = self.send("HEAD", key, &[], &[], Body::Nothing, what)?;
        match reply.status {
            200..=299 => Ok(Some(object(&reply, what))),
            404 => Ok(None),
            // Answers without a body say no more than this.
            status => Err(refusal(status, what, "")),
        }
    }

    /// Copy an object without moving its data. Returns the identifier of the copy.
    fn copy(&self, from: &str, version: &Entry, to: &str, what: &str) -> Result<()> {
        if version.size <= LARGEST_COPY {
            let source = self.source(from, version);
            return self.ask("PUT", to, &[], &source, Body::Data(b""), what).and_then(|r| finished(r, what)).map(|_| ());
        }
        let begun = Multipart::begin(self, to, version.mtime, what)?;
        let layout = Layout::new(version.size, 1 << 30);
        let copy = || -> Result<()> {
            for n in 0..layout.count() {
                self.copy_part(from, version, to, &begun, n, layout.range(n), what)?;
            }
            begun.complete(self, to, None, layout.count(), what).map(|_| ())
        };
        copy().inspect_err(|_| begun.abort(self, to))
    }

    /// Headers that name what is to be copied. The provider makes sure that it is this version.
    fn source(&self, from: &str, version: &Entry) -> Vec<(&'static str, String)> {
        let mut headers = vec![("x-amz-copy-source", format!("/{}/{}", self.account.bucket, encode(from, false)))];
        if let Some(t) = &version.tag {
            headers.push(("x-amz-copy-source-if-match", format!("\"{t}\"")));
        }
        headers
    }

    /// Copy a part of an object to an unfinished one. `range` is its position and length.
    #[allow(clippy::too_many_arguments)]
    fn copy_part(&self, from: &str, version: &Entry, to: &str, upload: &Multipart, n: usize, range: (u64, usize), what: &str) -> Result<()> {
        let mut headers = self.source(from, version);
        headers.push(("x-amz-copy-source-range", format!("bytes={}-{}", range.0, range.0 + range.1 as u64 - 1)));
        let part = (n + 1).to_string();
        let query = [("partNumber", part.as_str()), ("uploadId", upload.id.as_str())];
        let reply = self.ask("PUT", to, &query, &headers, Body::Data(b""), what)?;
        upload.tags.lock().insert(n, finished(reply, what)?.ok_or_else(|| Error::other(text!("error.internal")))?);
        Ok(())
    }
}

/// Some requests take so long that the answer begins before the result is known. Then the
/// error is in the text. Returns the identifier of the new object.
fn finished(reply: Reply, what: &str) -> Result<Option<String>> {
    let (mut id, mut code, mut text, mut root) = (None, String::new(), String::new(), String::new());
    let read = reply.xml(|path, t| {
        root = path[0].clone();
        match path.last().map(String::as_str) {
            Some("ETag") => id = tag(t),
            Some("Code") => code = t.into(),
            Some("Message") => text = t.into(),
            _ => {}
        }
    });
    read.map_err(|e| Error::Network(format!("{what}: {e}").into()))?;
    match root.as_str() {
        "Error" if code == "PreconditionFailed" => Err(Error::Stale(what.into())),
        "Error" => Err(Error::Network(format!("{what}: {code}: {text}").into())),
        _ => Ok(id),
    }
}

/// What the headers say about an object.
fn object(r: &Reply, rel: &str) -> Entry {
    let own = r.header(MTIME).and_then(precise);
    Entry {
        name: file_name(rel).into(),
        kind: Kind::File,
        size: r.header("content-length").and_then(|l| l.parse().ok()).unwrap_or(0),
        mtime: own.or_else(|| r.header("last-modified").and_then(http_date)).unwrap_or(0),
        attrs: 0,
        tag: r.header("etag").and_then(tag),
    }
}

/// Seconds since 1970 with a fraction, as text, to nanoseconds.
fn precise(text: &str) -> Option<i64> {
    let (seconds, fraction) = text.trim().split_once('.').unwrap_or((text.trim(), ""));
    let nanos: String = fraction.chars().chain("000000000".chars()).take(9).collect();
    let (s, n) = (seconds.parse::<i64>().ok()?, nanos.parse::<i64>().ok()?);
    s.checked_mul(1_000_000_000)?.checked_add(if text.trim().starts_with('-') { -n } else { n })
}

fn written(mtime: i64) -> String {
    let sign = if mtime < 0 { "-" } else { "" };
    let t = mtime.unsigned_abs();
    format!("{sign}{}.{:09}", t / 1_000_000_000, t % 1_000_000_000)
}

impl S3Storage {
    pub fn open(account: Account) -> Result<Self> {
        let prefix = account.prefix.trim().replace('\\', "/").trim_matches('/').to_string();
        check_rel(&prefix)?;
        let prefix = if prefix.is_empty() { prefix } else { prefix + "/" };
        Ok(Self { bucket: Arc::new(Bucket::new(account)?), prefix, marked: Mutex::default() })
    }

    fn key(&self, rel: &str) -> Result<String> {
        check_rel(rel)?;
        Ok(format!("{}{rel}", self.prefix))
    }

    /// Requests that change nothing, or the same thing again, may be repeated.
    fn again<T>(&self, op: impl FnMut() -> Result<T>) -> Result<T> {
        retry::persist(&Control::default(), op)
    }

    /// One page of a listing. `page` is where to go on, and empty after the last one.
    fn page(&self, prefix: &str, flat: bool, most: usize, page: &mut Option<String>) -> Result<Vec<Entry>> {
        let most = most.to_string();
        let mut query = vec![("list-type", "2"), ("encoding-type", "url"), ("prefix", prefix), ("max-keys", most.as_str())];
        if !flat {
            query.push(("delimiter", "/"));
        }
        if let Some(p) = page.as_deref() {
            query.push(("continuation-token", p));
        }
        let what = self.display();
        let (out, next) = self.again(|| {
            let reply = self.bucket.ask("GET", "", &query, &[], Body::Nothing, &what)?;
            let (mut out, mut next, mut encoded) = (Vec::<Entry>::new(), None, false);
            let mut e = blank();
            let read = reply.xml(|path, text| {
                let names: Vec<&str> = path.iter().skip(1).map(String::as_str).collect();
                match names[..] {
                    // The name is the whole key for now.
                    ["Contents", "Key"] => e.name = text.into(),
                    ["Contents", "Size"] => e.size = text.parse().unwrap_or(0),
                    ["Contents", "ETag"] => e.tag = tag(text),
                    ["Contents", "LastModified"] => {
                        e.mtime = DateTime::parse_from_rfc3339(text).ok().and_then(|t| t.timestamp_nanos_opt()).unwrap_or(0)
                    }
                    ["Contents"] => out.push(std::mem::replace(&mut e, blank())),
                    ["CommonPrefixes", "Prefix"] => out.push(Entry { name: text.into(), kind: Kind::Folder, ..blank() }),
                    ["NextContinuationToken"] => next = Some(text.to_string()),
                    // Not every provider does what it was asked for, and this may come last.
                    ["EncodingType"] => encoded = text == "url",
                    _ => {}
                }
            });
            read.map_err(|e| Error::Network(format!("{what}: {e}").into()))?;
            for e in out.iter_mut().filter(|_| encoded) {
                e.name = super::http::decode(&e.name.replace('+', " "))
                    .ok_or_else(|| Error::other(text!("error.bad_name", path = e.name.as_str())))?;
            }
            Ok((out, next))
        })?;
        *page = next;
        Ok(out)
    }

    /// Everything that begins with `prefix`.
    fn all(&self, prefix: &str, flat: bool, ctl: &Control, mut each: impl FnMut(Entry)) -> Result<()> {
        let mut page = None;
        loop {
            ctl.check()?;
            self.page(prefix, flat, 1000, &mut page)?.into_iter().for_each(&mut each);
            if page.is_none() {
                return Ok(());
            }
        }
    }

    /// Give a folder an object of its own, so that it stays when it becomes empty.
    fn mark(&self, dir: &str) -> Result<()> {
        if dir.is_empty() || self.marked.lock().contains(dir) {
            return Ok(());
        }
        let key = format!("{}/", self.key(dir)?);
        self.again(|| self.bucket.ask("PUT", &key, &[], &[], Body::Data(b""), dir).map(|_| ()))?;
        self.marked.lock().insert(dir.into());
        Ok(())
    }

    fn remove(&self, rel: &str) -> Result<()> {
        let key = self.key(rel)?;
        self.mark(parent(rel))?;
        self.again(|| self.bucket.ask("DELETE", &key, &[], &[], Body::Nothing, rel).map(|_| ()))
    }

    fn copy(&self, from: &str, to: &str) -> Result<()> {
        let (a, b) = (self.key(from)?, self.key(to)?);
        let version = self.again(|| self.bucket.head(&a, from))?.ok_or_else(|| Error::NotFound(from.into()))?;
        self.again(|| self.bucket.copy(&a, &version, &b, to))
    }
}

fn blank() -> Entry {
    Entry { name: String::new(), kind: Kind::File, size: 0, mtime: 0, attrs: 0, tag: None }
}

impl Storage for S3Storage {
    fn caps(&self) -> Caps {
        // A listing only shows when an object was stored, not the time of the original.
        Caps { keeps_mtime: false, case_insensitive: false, atomic_write: true, checks_writes: true, checks_reads: true }
    }

    fn display(&self) -> String {
        format!("s3://{}/{}/{}", self.bucket.web_place(), self.bucket.account.bucket, self.prefix)
    }

    fn root_exists(&self) -> Result<bool> {
        // Also finds out whether bucket, keys and rights are fine.
        let found = !self.page(&self.prefix, false, 1, &mut None)?.is_empty();
        Ok(found || self.prefix.is_empty())
    }

    fn create_root(&self) -> Result<()> {
        if self.prefix.is_empty() {
            return Ok(());
        }
        let what = self.display();
        self.again(|| self.bucket.ask("PUT", &self.prefix, &[], &[], Body::Data(b""), &what).map(|_| ()))
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let prefix = if dir.is_empty() { self.prefix.clone() } else { format!("{}/", self.key(dir)?) };
        let mut out = Vec::new();
        self.all(&prefix, false, &Control::default(), |mut e| {
            let name = e.name.strip_prefix(prefix.as_str()).unwrap_or(&e.name).to_string();
            match e.kind {
                // The object that stands for the folder itself.
                Kind::File if name.is_empty() => drop(self.marked.lock().insert(dir.into())),
                Kind::File => {
                    e.name = name;
                    out.push(e);
                }
                _ => {
                    e.name = name.strip_suffix('/').unwrap_or(&name).to_string();
                    out.push(e);
                }
            }
        })?;
        Ok(out)
    }

    fn tree(&self, ctl: &Control, seen: &dyn Fn(usize)) -> Result<Option<HashMap<String, Vec<Entry>>>> {
        let mut tree: HashMap<String, Vec<Entry>> = HashMap::from([(String::new(), vec![])]);
        let mut files = 0;
        self.all(&self.prefix, true, ctl, |mut e| {
            let rel = e.name.strip_prefix(self.prefix.as_str()).unwrap_or(&e.name).to_string();
            let (dir, name) = rel.rsplit_once('/').unwrap_or(("", &rel));
            // All folders on the way that are new.
            let mut missing = Vec::new();
            let mut d = dir;
            while !tree.contains_key(d) {
                missing.push(d);
                d = parent(d);
            }
            for d in missing.into_iter().rev() {
                let folder = Entry { name: file_name(d).into(), kind: Kind::Folder, ..blank() };
                tree.entry(parent(d).into()).or_default().push(folder);
                tree.insert(d.into(), vec![]);
            }
            if rel.ends_with('/') {
                self.marked.lock().insert(dir.into());
            } else if !name.is_empty() {
                e.name = name.into();
                tree.entry(dir.into()).or_default().push(e);
                files += 1;
                if files % 1000 == 0 {
                    seen(files);
                }
            }
        })?;
        Ok(Some(tree))
    }

    fn stat(&self, rel: &str) -> Result<Option<Entry>> {
        let folder = || Entry { name: file_name(rel).into(), kind: Kind::Folder, ..blank() };
        if rel.is_empty() {
            return Ok(self.root_exists()?.then(folder));
        }
        let key = self.key(rel)?;
        if let Some(e) = self.again(|| self.bucket.head(&key, rel))? {
            return Ok(Some(e));
        }
        let inside = self.page(&format!("{key}/"), false, 1, &mut None)?;
        Ok((!inside.is_empty()).then(folder))
    }

    fn read(&self, rel: &str, version: Option<&Entry>, ctl: &Control) -> Result<Opened> {
        let key = self.key(rel)?;
        let same = version.and_then(|v| v.tag.as_ref()).map(|t| ("if-match", format!("\"{t}\"")));
        let headers: Vec<_> = same.into_iter().collect();
        let reply = retry::persist(ctl, || self.bucket.ask("GET", &key, &[], &headers, Body::Nothing, rel))?;
        let now = object(&reply, rel);
        if version.is_some_and(|v| !now.same_version(v)) {
            return Err(Error::Stale(rel.into()));
        }
        Ok(Opened { mtime: Some(now.mtime), data: Box::new(reply.data()) })
    }

    fn write(&self, rel: &str, data: &mut dyn Read, meta: &Entry, ctl: &Control) -> Result<Option<Entry>> {
        let mut all = Vec::with_capacity(meta.size.min(PART) as usize);
        pump(data, &mut all, ctl, rel)?;
        let key = self.key(rel)?;
        let headers = [(MTIME, written(meta.mtime))];
        let reply = self.again(|| self.bucket.ask("PUT", &key, &[], &headers, Body::Data(&all), rel))?;
        Ok(stored(&reply, rel, all.len() as u64))
    }

    fn put(&self, rel: &str, data: &[u8], meta: &Entry, over: Option<&Entry>, ctl: &Control) -> Result<Entry> {
        let key = self.key(rel)?;
        let heeds = self.bucket.heeds(over);
        let send = |condition: Option<(&'static str, String)>| {
            let mut headers = vec![(MTIME, written(meta.mtime))];
            headers.extend(condition);
            self.bucket.ask("PUT", &key, &[], &headers, Body::Data(data), rel)
        };
        let mut lost = false;
        let reply = retry::persist(ctl, || {
            let condition = self.bucket.condition(over);
            if condition.is_none() {
                // The next best thing.
                ensure_unchanged(self, rel, over)?;
            }
            match send(condition.clone()) {
                Err(e) if condition.is_some() && is_unknown(&e) => {
                    heeds.set(Heeds::NO);
                    Err(Error::Network(e.text()))
                }
                Err(e @ Error::Network(_)) => {
                    lost = true;
                    Err(e)
                }
                other => other,
            }
        });
        let new = match reply {
            Ok(r) => match stored(&r, rel, data.len() as u64) {
                Some(e) => e,
                None => self.stat(rel)?.ok_or_else(|| Error::other(text!("error.copy_gone", path = rel)))?,
            },
            // The answer to an attempt got lost. Perhaps what is there now is our own.
            Err(e @ Error::Stale(_)) if lost => match self.again(|| self.bucket.head(&key, rel))? {
                Some(now) if now.size == data.len() as u64 && now.mtime == meta.mtime => now,
                _ => return Err(e),
            },
            Err(e) => return Err(e),
        };
        let other = over.is_none_or(|o| o.tag != new.tag);
        if let Some(condition) = self.bucket.condition(over).filter(|_| other && !heeds.is(Heeds::YES)) {
            // Now that it cannot be true any more, the same request shows whether the provider
            // heeds the condition. If not, the same data is stored once more.
            match send(Some(condition)) {
                Err(Error::Stale(_)) => heeds.set(Heeds::YES),
                Ok(r) => {
                    heeds.set(Heeds::NO);
                    return Ok(stored(&r, rel, data.len() as u64).unwrap_or(new));
                }
                Err(_) => {}
            }
        }
        Ok(new)
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.copy(from, to)?;
        self.remove(from)
    }

    fn copy_new(&self, from: &str, to: &str) -> Result<bool> {
        let key = self.key(to)?;
        if self.again(|| self.bucket.head(&key, to))?.is_some() {
            return Err(Error::Stale(to.into()));
        }
        self.copy(from, to).map(|()| true)
    }

    fn rename_new(&self, from: &str, to: &str) -> Result<()> {
        self.copy_new(from, to)?;
        self.remove(from)
    }

    fn delete_file(&self, rel: &str) -> Result<()> {
        self.remove(rel)
    }

    fn delete_dir(&self, rel: &str) -> Result<()> {
        if rel.is_empty() {
            return Err(Error::other(text!("error.delete_root")));
        }
        let own = format!("{}/", self.key(rel)?);
        if self.page(&own, true, 2, &mut None)?.iter().any(|e| e.name != own) {
            return Err(Error::other(text!("error.not_empty", path = rel)));
        }
        self.mark(parent(rel))?;
        self.again(|| self.bucket.ask("DELETE", &own, &[], &[], Body::Nothing, rel).map(|_| ()))?;
        self.marked.lock().remove(rel);
        Ok(())
    }

    fn create_dir(&self, rel: &str) -> Result<()> {
        self.mark(rel)
    }

    fn place(&self) -> Place {
        Place {
            reads_parts: true,
            writes_parts: true,
            takes_over: true,
            part: PART,
            connections: CONNECTIONS,
            ..Place::remote(self.bucket.web_place())
        }
    }

    fn part_reader(&self, rel: &str, version: &Entry, _: bool) -> Result<Option<Box<dyn PartReader>>> {
        Ok(Some(Box::new(Download { bucket: self.bucket.clone(), key: self.key(rel)?, rel: rel.into(), tag: version.tag.clone() })))
    }

    fn unfinished(&self, rel: &str, meta: &Entry, layout: Layout, _: bool, token: Option<&str>) -> Result<Option<Box<dyn Unfinished>>> {
        let key = self.key(rel)?;
        let parts = match token {
            None => self.again(|| Multipart::begin(&self.bucket, &key, meta.mtime, rel))?,
            Some(id) => self.again(|| Multipart::resume(&self.bucket, &key, id, layout, rel))?,
        };
        let upload = Upload { bucket: self.bucket.clone(), key, rel: rel.into(), meta: meta.clone(), layout, parts: Arc::new(parts) };
        Ok(Some(Box::new(upload)))
    }

    fn discard(&self, rel: &str, token: &str) -> Result<()> {
        if token.is_empty() {
            return if rel.ends_with(TEMP_SUFFIX) { self.delete_file(rel) } else { Ok(()) };
        }
        // What is left of an unfinished upload costs money without being visible anywhere.
        let key = self.key(rel)?;
        match self.again(|| self.bucket.ask("DELETE", &key, &[("uploadId", token)], &[], Body::Nothing, rel).map(|_| ())) {
            Err(Error::NotFound(_)) => Ok(()),
            other => other,
        }
    }
}

impl Bucket {
    fn web_place(&self) -> &str {
        self.host.strip_prefix(&format!("{}.", self.account.bucket)).unwrap_or(&self.host)
    }
}

/// The provider does not know this kind of condition.
fn is_unknown(e: &Error) -> bool {
    matches!(e, Error::Other(t) if t.to_string().contains("(HTTP 501)"))
}

/// The new object as the answer describes it.
fn stored(r: &Reply, rel: &str, size: u64) -> Option<Entry> {
    let mtime = r.header("date").and_then(http_date).unwrap_or(0);
    Some(Entry { name: file_name(rel).into(), size, mtime, tag: Some(r.header("etag").and_then(tag)?), ..blank() })
}

struct Download {
    bucket: Arc<Bucket>,
    key: String,
    rel: String,
    tag: Option<String>,
}

impl PartReader for Download {
    fn read_at(&mut self, at: u64, buf: &mut [u8], pace: &mut Pace) -> Result<()> {
        let mut headers = vec![("range", format!("bytes={at}-{}", at + buf.len() as u64 - 1))];
        headers.extend(self.tag.iter().map(|t| ("if-match", format!("\"{t}\""))));
        let reply = self.bucket.ask("GET", &self.key, &[], &headers, Body::Nothing, &self.rel)?;
        if reply.status != 206 && !(at == 0 && reply.header("content-length") == Some(&buf.len().to_string())) {
            return Err(Error::other(text!("error.no_parts", path = self.rel.as_str())));
        }
        reply.fill(buf, pace, &self.rel)
    }
}

/// An upload that has begun, and the identifiers of the parts that have arrived.
struct Multipart {
    id: String,
    tags: Mutex<BTreeMap<usize, String>>,
}

impl Multipart {
    fn begin(b: &Bucket, key: &str, mtime: i64, what: &str) -> Result<Self> {
        let reply = b.ask("POST", key, &[("uploads", "")], &[(MTIME, written(mtime))], Body::Data(b""), what)?;
        let mut id = String::new();
        let read = reply.xml(|path, t| {
            if path.last().is_some_and(|n| n == "UploadId") {
                id = t.into();
            }
        });
        read.map_err(|e| Error::Network(format!("{what}: {e}").into()))?;
        match id.is_empty() {
            true => Err(Error::Network(text!("error.answer_incomplete", path = what))),
            false => Ok(Self { id, tags: Mutex::default() }),
        }
    }

    /// Find out which parts of an earlier upload have arrived.
    fn resume(b: &Bucket, key: &str, id: &str, layout: Layout, what: &str) -> Result<Self> {
        let mut tags = BTreeMap::new();
        let mut after = String::from("0");
        loop {
            let reply = b.ask("GET", key, &[("uploadId", id), ("part-number-marker", &after)], &[], Body::Nothing, what)?;
            let (mut number, mut size, mut own, mut more, mut next) = (0usize, 0u64, None, false, String::new());
            let read = reply.xml(|path, t| {
                let names: Vec<&str> = path.iter().skip(1).map(String::as_str).collect();
                match names[..] {
                    ["Part", "PartNumber"] => number = t.parse().unwrap_or(0),
                    ["Part", "Size"] => size = t.parse().unwrap_or(0),
                    ["Part", "ETag"] => own = tag(t),
                    ["Part"] => {
                        let fits = (1..=layout.count()).contains(&number) && layout.range(number - 1).1 as u64 == size;
                        if let Some(t) = own.take().filter(|_| fits) {
                            tags.insert(number - 1, t);
                        }
                    }
                    ["IsTruncated"] => more = t == "true",
                    ["NextPartNumberMarker"] => next = t.into(),
                    _ => {}
                }
            });
            read.map_err(|e| Error::Network(format!("{what}: {e}").into()))?;
            if !more || next == after {
                return Ok(Self { id: id.into(), tags: Mutex::new(tags) });
            }
            after = next;
        }
    }

    fn complete(&self, b: &Bucket, key: &str, over: Option<Option<&Entry>>, count: usize, what: &str) -> Result<Option<String>> {
        let tags = self.tags.lock().clone();
        if tags.len() != count {
            return Err(Error::other(text!("error.copy_incomplete", path = what)));
        }
        let parts: String =
            tags.iter().map(|(n, t)| format!("<Part><PartNumber>{}</PartNumber><ETag>\"{t}\"</ETag></Part>", n + 1)).collect();
        let xml = format!("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{parts}</CompleteMultipartUpload>");
        let condition: Vec<_> = over.and_then(|o| b.condition(o)).into_iter().collect();
        let reply = b.ask("POST", key, &[("uploadId", &self.id)], &condition, Body::Data(xml.as_bytes()), what)?;
        finished(reply, what)
    }

    fn abort(&self, b: &Bucket, key: &str) {
        let _ = b.ask("DELETE", key, &[("uploadId", &self.id)], &[], Body::Nothing, key);
    }
}

/// A large file on its way to the storage.
struct Upload {
    bucket: Arc<Bucket>,
    key: String,
    rel: String,
    meta: Entry,
    layout: Layout,
    parts: Arc<Multipart>,
}

impl Unfinished for Upload {
    fn token(&self) -> String {
        self.parts.id.clone()
    }
    fn writer(&self) -> Result<Box<dyn PartWriter>> {
        Ok(Box::new(Part { bucket: self.bucket.clone(), key: self.key.clone(), rel: self.rel.clone(), parts: self.parts.clone() }))
    }
    fn checks_itself(&self) -> bool {
        true
    }
    fn finish(&self, over: Option<&Entry>) -> Result<Option<Entry>> {
        let none = Control::default();
        let mut lost = false;
        let done = retry::persist(&none, || {
            if !self.bucket.heeds(over).is(Heeds::YES) && !lost {
                let now = self.bucket.head(&self.key, &self.rel)?;
                if now.as_ref().and_then(|n| n.tag.as_ref()) != over.and_then(|o| o.tag.as_ref()) {
                    return Err(Error::Stale(self.rel.clone()));
                }
            }
            let done = self.parts.complete(&self.bucket, &self.key, Some(over), self.layout.count(), &self.rel);
            match done {
                Err(e) if is_unknown(&e) && !self.bucket.heeds(over).is(Heeds::NO) => {
                    self.bucket.heeds(over).set(Heeds::NO);
                    Err(Error::Network(e.text()))
                }
                Err(e @ Error::Network(_)) => {
                    lost = true;
                    Err(e)
                }
                other => other,
            }
        });
        // If only the answer got lost, the upload is over and the object is there.
        let there = |e: Error| match self.bucket.head(&self.key, &self.rel) {
            Ok(Some(now)) if now.size == self.meta.size && now.mtime == self.meta.mtime => Ok(now.tag),
            _ => Err(e),
        };
        let id = match done {
            Err(e @ (Error::Stale(_) | Error::NotFound(_))) if lost => there(e)?,
            other => other?,
        };
        let now = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        Ok(id.map(|t| Entry { name: file_name(&self.rel).into(), size: self.meta.size, mtime: now, tag: Some(t), ..blank() }))
    }
}

struct Part {
    bucket: Arc<Bucket>,
    key: String,
    rel: String,
    parts: Arc<Multipart>,
}

impl PartWriter for Part {
    fn write_part(&mut self, number: usize, _at: u64, data: &[u8], pace: &mut Pace) -> Result<()> {
        let part = (number + 1).to_string();
        let query = [("partNumber", part.as_str()), ("uploadId", self.parts.id.as_str())];
        let reply = self.bucket.ask("PUT", &self.key, &query, &[], Body::Paced(data, pace), &self.rel)?;
        let id = reply.header("etag").and_then(tag).ok_or_else(|| Error::Network(text!("error.answer_incomplete", path = self.rel.as_str())))?;
        self.parts.tags.lock().insert(number, id);
        Ok(())
    }
    fn read_back(&mut self, _: u64, _: &mut [u8], _: &mut Pace) -> Result<()> {
        // Never asked for: the server has compared every part.
        Err(Error::other(text!("error.internal")))
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
    fn take_over(&mut self, number: usize, at: u64, len: usize, old: &Old) -> Result<()> {
        // The new version has the name of the old one, which stays until the upload is finished.
        if old.rel != self.rel || old.version.tag.is_none() {
            return Err(Error::Stale(old.rel.clone()));
        }
        self.bucket.copy_part(&self.key, &old.version, &self.key, &self.parts, number, (at, len), &self.rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(bucket: &str) -> Account {
        Account {
            endpoint: "s3.amazonaws.com".into(),
            region: String::new(),
            bucket: bucket.into(),
            prefix: String::new(),
            access_key: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            path_style: false,
        }
    }

    /// The examples from Amazon's documentation of the signature.
    #[test]
    fn signatures_are_those_of_the_documentation() {
        let b = Bucket::new(account("examplebucket")).unwrap();
        let nothing = sha256(b"");
        let sign = |method: &str, path: &str, query: &str, more: &[(&'static str, &str)], body: &str| {
            let mut h = vec![
                ("host", "examplebucket.s3.amazonaws.com".to_string()),
                ("x-amz-content-sha256", body.to_string()),
                ("x-amz-date", "20130524T000000Z".to_string()),
            ];
            h.extend(more.iter().map(|(n, v)| (*n, v.to_string())));
            h.sort();
            let a = authorization(&b.account, method, path, query, &h, body, "20130524T000000Z");
            a.rsplit_once("Signature=").unwrap().1.to_string()
        };
        assert_eq!(b.account.region, "us-east-1");
        assert_eq!(
            sign("GET", "/test.txt", "", &[("range", "bytes=0-9")], &nothing),
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        let more = [("date", "Fri, 24 May 2013 00:00:00 GMT"), ("x-amz-storage-class", "REDUCED_REDUNDANCY")];
        assert_eq!(
            sign("PUT", &format!("/{}", encode("test$file.text", false)), "", &more, &sha256(b"Welcome to Amazon S3.")),
            "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
        assert_eq!(sign("GET", "/", "lifecycle=", &[], &nothing), "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543");
        assert_eq!(
            sign("GET", "/", "max-keys=2&prefix=J", &[], &nothing),
            "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
    }

    #[test]
    fn addresses_of_buckets() {
        let address = |endpoint: &str, bucket: &str, path_style| {
            let b = Bucket::new(Account { endpoint: endpoint.into(), path_style, ..account(bucket) }).unwrap();
            (format!("{}{}", b.base, b.path), b.account.region)
        };
        assert_eq!(address("https://s3.eu-central-1.amazonaws.com/", "b", false), ("https://b.s3.eu-central-1.amazonaws.com".into(), "eu-central-1".into()));
        assert_eq!(address("s3.wasabisys.com", "b", true).0, "https://s3.wasabisys.com/b");
        // Names with dots and plain numbers do not work in front of the address.
        assert_eq!(address("s3.amazonaws.com", "my.bucket", false).0, "https://s3.amazonaws.com/my.bucket");
        assert_eq!(address("http://127.0.0.1:9000", "b", false).0, "http://127.0.0.1:9000/b");
    }

    #[test]
    fn times_survive() {
        for t in [0, 1, 1_700_000_000_123_456_789, 999_999_999, -1_500_000_000] {
            assert_eq!(precise(&written(t)), Some(t), "{t}");
        }
        // As rclone and others write them.
        assert_eq!(precise("1700000000.5"), Some(1_700_000_000_500_000_000));
        assert_eq!(precise("1700000000"), Some(1_700_000_000_000_000_000));
        assert_eq!(precise("2023-01-01"), None);
    }
}
