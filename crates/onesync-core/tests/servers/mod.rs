//! Small servers within the test program: SFTP, S3 and WebDAV. They follow the protocols as
//! strictly as the tests need it, and can misbehave on demand.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub mod s3;
pub mod sftp;
pub mod webdav;

/// Problems still to come.
#[derive(Default)]
pub struct Trouble {
    /// Requests that are answered with "try again later".
    pub busy: AtomicUsize,
    /// Requests that change something and are carried out, but never answered.
    pub lost: AtomicUsize,
    /// Answers that end in the middle.
    pub cut: AtomicUsize,
}

fn one_of(n: &AtomicUsize) -> bool {
    n.try_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok()
}

pub struct Request {
    pub method: String,
    /// As it was sent, without the query.
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub raw_query: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
    /// First and last byte that are wanted.
    pub fn range(&self, size: usize) -> Option<(usize, usize)> {
        let (a, b) = self.header("range")?.strip_prefix("bytes=")?.split_once('-')?;
        Some((a.parse().ok()?, b.parse::<usize>().ok()?.min(size.max(1) - 1)))
    }
}

pub struct Answer {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn new(status: u16) -> Self {
        Self { status, headers: vec![], body: vec![] }
    }
    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }
    /// The whole contents of a file, or the wanted part.
    pub fn data(r: &Request, data: &[u8], ranges: bool) -> Self {
        match r.range(data.len()).filter(|_| ranges) {
            Some((a, _)) if a >= data.len() => Self::new(416),
            Some((a, b)) => Self::new(206).with("content-range", format!("bytes {a}-{b}/{}", data.len())).body(&data[a..=b]),
            None => Self::new(200).body(data),
        }
    }
}

pub fn decode(text: &str) -> String {
    let (b, mut out, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// Answer requests until the program ends. Returns the port.
pub fn web(trouble: Arc<Trouble>, handler: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (handler, trouble) = (handler.clone(), trouble.clone());
            std::thread::spawn(move || {
                let same = stream.try_clone().unwrap();
                drop(talk(stream, &trouble, &*handler));
                // Programs that other tests start get a copy of every connection. Without this,
                // it would stay open until they end.
                same.shutdown(std::net::Shutdown::Both)
            });
        }
    });
    port
}

fn talk(stream: TcpStream, trouble: &Trouble, handler: &dyn Fn(&Request) -> Answer) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut out = stream.try_clone()?;
    let mut from = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if from.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut words = line.split_whitespace();
        let (method, target) = (words.next().unwrap().to_string(), words.next().unwrap().to_string());
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            from.read_line(&mut line)?;
            match line.trim_end().split_once(':') {
                Some((n, v)) => drop(headers.insert(n.to_lowercase(), v.trim().to_string())),
                None => break,
            }
        }
        assert!(!headers.contains_key("transfer-encoding"), "sizes are always known");
        let mut body = vec![0; headers.get("content-length").map_or(0, |l| l.parse().unwrap())];
        from.read_exact(&mut body)?;
        let (path, raw_query) = target.split_once('?').unwrap_or((&target, ""));
        let pairs = raw_query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, "")));
        let query = pairs.map(|(n, v)| (decode(n), decode(v))).collect();
        let r = Request { method, path: path.into(), query, raw_query: raw_query.into(), headers, body };

        let mut answer = if one_of(&trouble.busy) { Answer::new(503) } else { handler(&r) };
        let changes = !matches!(r.method.as_str(), "GET" | "HEAD" | "PROPFIND");
        if changes && answer.status < 300 && one_of(&trouble.lost) {
            return Ok(());
        }
        // The answer to `HEAD` says how long the file is.
        let len = match answer.headers.iter().position(|h| h.0 == "content-length") {
            Some(n) => answer.headers.remove(n).1,
            None => answer.body.len().to_string(),
        };
        let mut head = format!("HTTP/1.1 {} Status\r\ncontent-length: {len}\r\n", answer.status);
        answer.headers.iter().for_each(|(n, v)| head += &format!("{n}: {v}\r\n"));
        out.write_all((head + "\r\n").as_bytes())?;
        if r.method == "HEAD" {
            continue;
        }
        if r.method == "GET" && answer.status < 300 && !answer.body.is_empty() && one_of(&trouble.cut) {
            out.write_all(&answer.body[..answer.body.len() / 2])?;
            return Ok(());
        }
        out.write_all(&answer.body)?;
    }
}

/// Date as in headers.
pub fn http_date(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0).unwrap().format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub type Shared<T> = Arc<Mutex<T>>;
