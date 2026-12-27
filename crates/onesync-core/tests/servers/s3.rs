//! Object storage in memory, with signatures, versions and uploads in parts.

use super::*;
use aws_lc_rs::{digest, hmac};

pub const ACCESS: &str = "TESTKEY";
pub const SECRET: &str = "secret/+=";

/// What a provider makes of conditions for writing.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Conditions {
    Heeded,
    Ignored,
    Refused,
}

#[derive(Clone, Default)]
pub struct Object {
    pub data: Vec<u8>,
    pub tag: String,
    pub time: Option<String>,
}

#[derive(Default)]
pub struct State {
    pub objects: BTreeMap<String, Object>,
    pub uploads: BTreeMap<String, Upload>,
    counter: usize,
    /// Number of requests by method.
    pub requests: BTreeMap<String, usize>,
    /// Bytes of parts that somebody sent.
    pub received: usize,
}

#[derive(Default)]
pub struct Upload {
    key: String,
    time: Option<String>,
    pub parts: BTreeMap<usize, Vec<u8>>,
}

pub struct S3 {
    pub port: u16,
    pub state: Shared<State>,
    pub trouble: Arc<Trouble>,
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha(d: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, d).as_ref())
}

/// Calculate the signature from what has arrived and compare it.
fn is_signed(r: &Request) -> bool {
    let auth = r.header("authorization").unwrap_or("");
    let field = |name: &str| auth.split([' ', ',']).find_map(|f| f.strip_prefix(name)).unwrap_or("");
    let (signed, scope) = (field("SignedHeaders="), field("Credential="));
    let Some((access, scope)) = scope.split_once('/') else { return false };
    let hash = r.header("x-amz-content-sha256").unwrap_or("");
    // Everything that matters has to be part of it.
    let all = r.headers.keys().filter(|h| h.starts_with("x-amz-") || *h == "host").all(|h| signed.split(';').any(|s| s == h));
    if access != ACCESS || !all || hash != sha(&r.body) {
        return false;
    }
    let mut query: Vec<&str> = r.raw_query.split('&').filter(|q| !q.is_empty()).collect();
    query.sort();
    let headers: String = signed.split(';').map(|h| format!("{h}:{}\n", r.header(h).unwrap_or(""))).collect();
    let request = format!("{}\n{}\n{}\n{headers}\n{signed}\n{hash}", r.method, r.path, query.join("&"));
    let text = format!("AWS4-HMAC-SHA256\n{}\n{scope}\n{}", r.header("x-amz-date").unwrap_or(""), sha(request.as_bytes()));
    let mac = |key: &[u8], d: &str| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), d.as_bytes()).as_ref().to_vec();
    let key = scope.split('/').fold(format!("AWS4{SECRET}").into_bytes(), |k, part| mac(&k, part));
    hex(&mac(&key, &text)) == field("Signature=")
}

fn error(status: u16, code: &str) -> Answer {
    let xml = format!("<?xml version=\"1.0\"?><Error><Code>{code}</Code><Message>About {code}.</Message></Error>");
    Answer::new(status).with("content-type", "application/xml").body(xml)
}

/// Everything but letters and digits, to see whether names are decoded.
fn encoded(key: &str) -> String {
    key.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else if b == b' ' { "+".into() } else { format!("%{b:02X}") }).collect()
}

impl S3 {
    pub fn start(conditions: Conditions) -> Self {
        let (state, trouble) = (Shared::<State>::default(), Arc::<Trouble>::default());
        let s = state.clone();
        let port = web(trouble.clone(), move |r| answer(r, &mut s.lock().unwrap(), conditions));
        Self { port, state, trouble }
    }
}

fn answer(r: &Request, s: &mut State, conditions: Conditions) -> Answer {
    *s.requests.entry(r.method.clone()).or_default() += 1;
    if !is_signed(r) {
        return error(403, "SignatureDoesNotMatch");
    }
    let path = decode(&r.path);
    let Some(key) = path.strip_prefix("/bucket/").or((path == "/bucket").then_some("")) else { return error(404, "NoSuchBucket") };
    let q = |name: &str| r.query.get(name).map(String::as_str);
    let there = s.objects.get(key).cloned();
    let conflict = || {
        let refused = r.header("if-none-match") == Some("*") && there.is_some()
            || r.header("if-match").is_some_and(|t| there.as_ref().is_none_or(|o| o.tag != t));
        conditions == Conditions::Heeded && refused
    };
    let conditional = r.header("if-none-match").is_some() || r.header("if-match").is_some();
    if conditional && conditions == Conditions::Refused && r.method != "GET" {
        return error(501, "NotImplemented");
    }
    match (r.method.as_str(), q("uploadId")) {
        ("GET", None) if key.is_empty() => list(r, s),
        ("GET" | "HEAD", None) => {
            let Some(o) = there else { return error(404, "NoSuchKey") };
            if r.header("if-match").is_some_and(|t| t != o.tag) {
                return error(412, "PreconditionFailed");
            }
            let mut a = Answer::data(r, &o.data, true).with("etag", o.tag).with("last-modified", http_date(1_700_000_000));
            a.headers.extend(o.time.map(|t| ("x-amz-meta-mtime", t)));
            if r.method == "HEAD" { a.with("content-length", o.data.len().to_string()) } else { a }
        }
        ("PUT", None) => {
            if conflict() {
                return error(412, "PreconditionFailed");
            }
            let mut new = Object { data: r.body.clone(), time: r.header("x-amz-meta-mtime").map(Into::into), ..Default::default() };
            if let Some(from) = r.header("x-amz-copy-source") {
                let from = decode(from);
                let Some(o) = s.objects.get(from.strip_prefix("/bucket/").unwrap()) else { return error(404, "NoSuchKey") };
                if r.header("x-amz-copy-source-if-match").is_some_and(|t| t != o.tag) {
                    return error(412, "PreconditionFailed");
                }
                new = o.clone();
            }
            new.tag = format!("\"{}\"", &sha(&new.data)[..32]);
            let a = Answer::new(200).with("etag", new.tag.clone()).with("date", http_date(1_700_000_000));
            let copied = r.header("x-amz-copy-source").is_some();
            let xml = format!("<CopyObjectResult><ETag>{}</ETag></CopyObjectResult>", new.tag);
            s.objects.insert(key.into(), new);
            if copied { a.body(xml) } else { a }
        }
        ("DELETE", None) => {
            s.objects.remove(key);
            Answer::new(204)
        }
        ("POST", None) if q("uploads").is_some() => {
            s.counter += 1;
            let id = format!("up+load/{}", s.counter);
            s.uploads.insert(id.clone(), Upload { key: key.into(), time: r.header("x-amz-meta-mtime").map(Into::into), ..Default::default() });
            Answer::new(200).body(format!("<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"))
        }
        (method, Some(id)) => {
            let Some(u) = s.uploads.get_mut(id).filter(|u| u.key == key) else { return error(404, "NoSuchUpload") };
            let number = || q("partNumber").unwrap().parse().unwrap();
            match (method, r.header("x-amz-copy-source")) {
                ("PUT", Some(from)) => {
                    let from = decode(from);
                    let Some(o) = s.objects.get(from.strip_prefix("/bucket/").unwrap()) else { return error(404, "NoSuchKey") };
                    if r.header("x-amz-copy-source-if-match").is_some_and(|t| t != o.tag) {
                        return error(412, "PreconditionFailed");
                    }
                    let range = r.header("x-amz-copy-source-range").unwrap().strip_prefix("bytes=").unwrap();
                    let (a, z) = range.split_once('-').map(|(a, z)| (a.parse::<usize>().unwrap(), z.parse::<usize>().unwrap())).unwrap();
                    let Some(part) = o.data.get(a..=z) else { return error(400, "InvalidRange") };
                    u.parts.insert(number(), part.to_vec());
                    Answer::new(200).body(format!("<CopyPartResult><ETag>&quot;{}&quot;</ETag></CopyPartResult>", sha(part)))
                }
                ("PUT", None) => {
                    let tag = format!("\"{}\"", sha(&r.body));
                    s.received += r.body.len();
                    u.parts.insert(number(), r.body.clone());
                    Answer::new(200).with("etag", tag)
                }
                ("GET", _) => {
                    // Two at a time, to see whether the next ones are asked for.
                    let after: usize = q("part-number-marker").unwrap().parse().unwrap();
                    let mut rest = u.parts.range(after + 1..);
                    let some: Vec<_> = rest.by_ref().take(2).collect();
                    let parts: String = some
                        .iter()
                        .map(|(n, d)| format!("<Part><PartNumber>{n}</PartNumber><ETag>&quot;{}&quot;</ETag><Size>{}</Size></Part>", sha(d), d.len()))
                        .collect();
                    let next = some.last().map_or(0, |p| *p.0);
                    let more = rest.next().is_some();
                    Answer::new(200).body(format!("<ListPartsResult>{parts}<NextPartNumberMarker>{next}</NextPartNumberMarker><IsTruncated>{more}</IsTruncated></ListPartsResult>"))
                }
                ("DELETE", _) => {
                    s.uploads.remove(id);
                    Answer::new(204)
                }
                ("POST", _) => {
                    if conflict() {
                        return error(412, "PreconditionFailed");
                    }
                    let xml = String::from_utf8(r.body.clone()).unwrap();
                    let wanted: Vec<(usize, String)> = xml
                        .split("<Part>")
                        .skip(1)
                        .map(|p| {
                            let field = |n: &str| p.split(&format!("<{n}>")).nth(1).unwrap().split("</").next().unwrap().to_string();
                            (field("PartNumber").parse().unwrap(), field("ETag"))
                        })
                        .collect();
                    let same = wanted.len() == u.parts.len() && wanted.iter().all(|(n, t)| u.parts.get(n).is_some_and(|d| *t == format!("\"{}\"", sha(d))));
                    // All but the last must have a certain size.
                    let sizes = u.parts.values().rev().skip(1).all(|d| d.len() >= 5 << 20);
                    if !same || !sizes {
                        return error(400, "InvalidPart");
                    }
                    let u = s.uploads.remove(id).unwrap();
                    let data: Vec<u8> = u.parts.into_values().flatten().collect();
                    let tag = format!("\"{}-{}\"", &sha(&data)[..32], wanted.len());
                    s.objects.insert(key.into(), Object { data, tag: tag.clone(), time: u.time });
                    Answer::new(200).body(format!("<CompleteMultipartUploadResult><ETag>{}</ETag></CompleteMultipartUploadResult>", tag.replace('"', "&quot;")))
                }
                _ => error(405, "MethodNotAllowed"),
            }
        }
        _ => error(405, "MethodNotAllowed"),
    }
}

fn list(r: &Request, s: &State) -> Answer {
    let q = |name: &str| r.query.get(name).map_or("", String::as_str);
    let (prefix, delimiter, after) = (q("prefix"), q("delimiter"), q("continuation-token"));
    // Pages of three, to see whether the next ones are asked for.
    let most = q("max-keys").parse::<usize>().unwrap().min(3);
    let mut items: Vec<(String, Option<&Object>)> = Vec::new();
    for (key, o) in s.objects.iter().filter(|(k, _)| k.starts_with(prefix)) {
        let inside = &key[prefix.len()..];
        let item = match inside.find('/').filter(|_| !delimiter.is_empty()) {
            Some(end) => (key[..prefix.len() + end + 1].to_string(), None),
            None => (key.clone(), Some(o)),
        };
        if items.last().is_none_or(|l| l.0 != item.0) {
            items.push(item);
        }
    }
    items.retain(|i| i.0.as_str() > after);
    let more = items.len() > most;
    items.truncate(most);
    let mut xml = String::from("<?xml version=\"1.0\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
    for (key, o) in &items {
        xml += &match o {
            Some(o) => format!(
                "<Contents><Key>{}</Key><LastModified>2023-11-14T22:13:20.000Z</LastModified><ETag>{}</ETag><Size>{}</Size></Contents>",
                encoded(key),
                o.tag.replace('"', "&quot;"),
                o.data.len()
            ),
            None => format!("<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>", encoded(key)),
        };
    }
    if more {
        xml += &format!("<NextContinuationToken>{}</NextContinuationToken>", escape(&items.last().unwrap().0));
    }
    Answer::new(200).body(xml + "<EncodingType>url</EncodingType></ListBucketResult>")
}
