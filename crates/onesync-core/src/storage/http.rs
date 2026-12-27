//! What storages that are reached with HTTPS have in common.

use super::*;
use crate::transfer::parts::Pace;
use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::Event;
use std::io::{self, BufReader};
use std::time::Duration;
use ureq::http::{self, HeaderMap};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, SendBody};

/// Answers larger than this are no listings.
const LONGEST_TEXT: u64 = 256 << 20;
/// Without a sign of life for this long, a request has failed. Servers may need a while to put
/// a large file together.
const SILENCE: Duration = Duration::from_secs(120);

/// Sends requests and keeps the connections open for the next ones.
pub struct Web {
    agent: Agent,
    /// Address of the server for messages.
    place: String,
}

pub enum Body<'a, 'c> {
    Nothing,
    Data(&'a [u8]),
    /// Heeds pause, stop and speed limit.
    Paced(&'a [u8], &'a mut Pace<'c>),
    /// Of this length.
    Stream(&'a mut dyn Read, u64),
}

pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    body: ureq::Body,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }
    /// Reading to the end is what makes the connection available again.
    pub fn xml(self, element: impl FnMut(&[String], &str)) -> io::Result<()> {
        walk(BufReader::new(self.body.into_with_config().limit(LONGEST_TEXT).reader()), element)
    }
    pub fn data(self) -> impl Read + Send + 'static {
        self.body.into_reader()
    }
    /// Read a part of a file into memory.
    pub fn fill(self, buf: &mut [u8], pace: &mut Pace, what: &str) -> Result<()> {
        let mut from = self.body.into_reader();
        let mut at = 0;
        while at < buf.len() {
            let most = pace.slice().min(buf.len() - at);
            match from.read(&mut buf[at..at + most]) {
                Ok(0) => return Err(Error::Network(text!("error.answer_incomplete", path = what))),
                Ok(n) => {
                    at += n;
                    pace.moved(n)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::Network(format!("{what}: {e}").into())),
            }
        }
        // Up to the end, so that the connection can be used again.
        let _ = from.read(&mut [0]);
        Ok(())
    }
}

/// Address of a server, checked. Passwords and files never travel without protection, except
/// within this computer.
pub fn address(url: &str) -> Result<http::Uri> {
    let url = url.trim();
    let url = if url.contains("://") { url.to_string() } else { format!("https://{url}") };
    let bad = || Error::other(text!("error.address", address = url.as_str()));
    let uri: http::Uri = url.parse().map_err(|_| bad())?;
    let host = uri.host().filter(|h| !h.is_empty()).ok_or_else(bad)?;
    if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        // Name and password have fields of their own, which are protected.
        return Err(bad());
    }
    let own = host.eq_ignore_ascii_case("localhost") || host == "[::1]" || host.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_loopback());
    match uri.scheme_str() {
        Some("https") => Ok(uri),
        Some("http") if own => Ok(uri),
        _ => Err(Error::other(text!("error.not_encrypted", address = url.as_str()))),
    }
}

impl Web {
    pub fn new(place: &str) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            // Certificates are trusted if the operating system trusts them.
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .allow_non_standard_methods(true)
            .user_agent(concat!("OneSync/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_per_read(Some(SILENCE))
            .timeout_per_write(Some(SILENCE))
            .max_idle_connections(64)
            .max_idle_connections_per_host(64)
            .build()
            .new_agent();
        Self { agent, place: place.into() }
    }

    /// Send a request. Every status is an answer; only a missing one is an error.
    pub fn send(&self, method: &str, url: &str, headers: &[(&str, String)], body: Body, what: &str) -> Result<Reply> {
        let mut request = http::Request::builder().method(method).uri(url);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let bad = |e: http::Error| Error::other(format!("{what}: {e}"));
        let mut stopped = None;
        let answer = match body {
            Body::Nothing => self.agent.run(request.body(()).map_err(bad)?),
            Body::Data(data) => self.agent.run(request.body(data).map_err(bad)?),
            Body::Paced(data, pace) => {
                let request = request.header("content-length", data.len());
                let mut from = Paced { data, pace, stopped: None };
                let answer = self.agent.run(request.body(SendBody::from_reader(&mut from)).map_err(bad)?);
                stopped = from.stopped;
                answer
            }
            Body::Stream(from, len) => {
                let request = request.header("content-length", len);
                self.agent.run(request.body(SendBody::from_reader(from)).map_err(bad)?)
            }
        };
        if let Some(e) = stopped {
            return Err(e);
        }
        let (head, body) = answer.map_err(|e| self.error(e, what))?.into_parts();
        Ok(Reply { status: head.status.as_u16(), headers: head.headers, body })
    }

    fn error(&self, e: ureq::Error, what: &str) -> Error {
        use ureq::Error as E;
        let certificate = |e: &rustls::Error| Error::other(text!("error.certificate", place = self.place.as_str(), error = e.to_string()));
        match e {
            E::Io(e) => match e.get_ref() {
                Some(inner) if inner.downcast_ref::<Error>().is_some() => Error::io(e, what),
                Some(inner) => match inner.downcast_ref::<rustls::Error>() {
                    Some(tls) => certificate(tls),
                    None => Error::Network(format!("{}: {e}", self.place).into()),
                },
                None => Error::Network(format!("{}: {e}", self.place).into()),
            },
            E::Rustls(e) => certificate(&e),
            E::HostNotFound | E::ConnectionFailed | E::Timeout(_) | E::Protocol(_) | E::BodyStalled | E::ConnectProxyFailed(_) => {
                Error::Network(format!("{}: {e}", self.place).into())
            }
            other => Error::other(format!("{}: {other}", self.place)),
        }
    }
}

/// What a status means, if it is not the wanted one. `why` is what the server says about it.
pub fn refusal(status: u16, what: &str, why: &str) -> Error {
    let why = why.trim();
    let detailed = || if why.is_empty() { format!("{what}: HTTP {status}") } else { format!("{what}: {why} (HTTP {status})") };
    match status {
        401 | 403 => Error::AccessDenied(detailed()),
        404 | 410 => Error::NotFound(what.into()),
        // Something is there, or something else, or somebody is changing it at the same time.
        409 | 412 => Error::Stale(what.into()),
        423 => Error::Locked(what.into()),
        507 => Error::DiskFull(what.into()),
        408 | 425 | 429 | 500 | 502 | 503 | 504 => Error::Network(detailed().into()),
        _ => Error::other(detailed()),
    }
}

struct Paced<'a, 'c> {
    data: &'a [u8],
    pace: &'a mut Pace<'c>,
    stopped: Option<Error>,
}

impl Read for Paced<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.len().min(buf.len()).min(self.pace.slice());
        let (now, later) = self.data.split_at(n);
        buf[..n].copy_from_slice(now);
        self.data = later;
        if n > 0 {
            if let Err(e) = self.pace.moved(n) {
                self.stopped = Some(e.clone());
                return Err(io::Error::other(e));
            }
        }
        Ok(n)
    }
}

/// Percent-encoding for addresses. Everything but letters, digits and `-._~` is encoded, and
/// `/` only within a query.
pub fn encode(text: &str, query: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            b'/' if !query => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The opposite. `None` if the result is no text.
pub fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let mut digit = || (bytes.next()? as char).to_digit(16);
        out.push((digit()? << 4 | digit()?) as u8);
    }
    String::from_utf8(out).ok()
}

/// Seconds and nanoseconds since 1970 in one number, from the date in a header.
pub fn http_date(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc2822(text.trim()).ok()?.timestamp_nanos_opt()
}

/// The version identifier that a server gives a file, without decoration. A server may call it
/// weak as long as the file is very new.
pub fn tag(text: &str) -> Option<String> {
    let t = text.trim().trim_start_matches("W/").trim_matches('"');
    (!t.is_empty()).then(|| t.to_string())
}

/// Go through XML and call `element` for every element at its end, with the names of all that
/// surround it and its own (without prefixes), and with its text.
pub fn walk(from: impl io::BufRead, mut element: impl FnMut(&[String], &str)) -> io::Result<()> {
    let mut xml = quick_xml::Reader::from_reader(from);
    let bad = |e: &dyn std::fmt::Display| io::Error::new(io::ErrorKind::InvalidData, e.to_string());
    let (mut path, mut texts, mut buf) = (Vec::<String>::new(), vec![String::new()], Vec::new());
    loop {
        let event = xml.read_event_into(&mut buf).map_err(|e| bad(&e))?;
        let name = |n: quick_xml::name::LocalName| n.as_ref().to_string();
        match event {
            Event::Start(e) => {
                path.push(name(e.local_name()));
                texts.push(String::new());
            }
            Event::Empty(e) => {
                path.push(name(e.local_name()));
                element(&path, "");
                path.pop();
            }
            Event::End(_) => {
                let text = texts.pop().unwrap_or_default();
                element(&path, &text);
                path.pop();
            }
            Event::Text(t) => texts.last_mut().expect("never empty").push_str(&t.xml10_content()),
            Event::CData(t) => texts.last_mut().expect("never empty").push_str(&t.xml10_content()),
            Event::GeneralRef(r) => {
                let text = texts.last_mut().expect("never empty");
                match r.resolve_char_ref().map_err(|e| bad(&e))? {
                    Some(c) => text.push(c),
                    // Entities that a document defines itself are of no use here, only of harm.
                    None => text.push_str(resolve_xml_entity(&r.xml10_content()).ok_or_else(|| bad(&"unknown entity"))?),
                }
            }
            Event::Eof => return if path.is_empty() { Ok(()) } else { Err(bad(&"incomplete")) },
            _ => {}
        }
        buf.clear();
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_protected_addresses() {
        for good in ["https://cloud.example.com/dav", "cloud.example.com", "http://127.0.0.1:9000", "http://localhost/x", "http://[::1]:80/"] {
            assert!(address(good).is_ok(), "{good}");
        }
        for bad in ["http://cloud.example.com", "ftp://x", "http://localhost.example.com", "http://127.0.0.1.example.com/", "", "https://", "https://me:secret@x.example.com"] {
            assert!(address(bad).is_err(), "{bad}");
        }
        assert_eq!(address("host:9000/a").unwrap().to_string(), "https://host:9000/a");
    }

    #[test]
    fn encoding() {
        assert_eq!(encode("a b/ü+~", false), "a%20b/%C3%BC%2B~");
        assert_eq!(encode("a/b=", true), "a%2Fb%3D");
        for s in ["a b/ü+~", "100%", "?#&"] {
            assert_eq!(decode(&encode(s, false)).as_deref(), Some(s));
        }
        assert_eq!((decode("%FF"), decode("%4")), (None, None), "no text, no complete code");
        assert_eq!(tag("W/\"abc\"").as_deref(), Some("abc"));
        assert_eq!(http_date("Wed, 12 Oct 2009 17:50:00 GMT"), None, "the wrong day of the week");
        assert_eq!(http_date("Mon, 12 Oct 2009 17:50:00 GMT"), Some(1_255_369_800_000_000_000));
    }

    #[test]
    fn xml_with_prefixes_and_special_characters() {
        let mut seen = Vec::new();
        let xml = r#"<?xml version="1.0"?><D:a xmlns:D="DAV:"><D:b>x &amp; y&#33;</D:b><c><D:d/></c><e><![CDATA[<z>]]></e></D:a>"#;
        walk(xml.as_bytes(), |p, t| seen.push((p.join("/"), t.to_string()))).unwrap();
        let expected = [("a/b", "x & y!"), ("a/c/d", ""), ("a/c", ""), ("a/e", "<z>"), ("a", "")];
        assert_eq!(seen, expected.map(|(a, b)| (a.to_string(), b.to_string())));
        assert!(walk("<a><b></a>".as_bytes(), |_, _| {}).is_err());
        assert!(walk("<a>".as_bytes(), |_, _| {}).is_err(), "cut off");
        assert!(walk("<!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>".as_bytes(), |_, _| {}).is_err());
    }
}
