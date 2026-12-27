//! A web server with folders, in memory.

use super::*;

/// What the server is like.
#[derive(Clone, Copy, Default)]
pub struct Kind {
    /// It sends parts of files.
    pub ranges: bool,
    /// It lets programs set the time of a file, as Nextcloud does.
    pub times: bool,
    /// Its answers have other paths than the requests, as behind some gateways.
    pub gateway: bool,
    /// It has no version identifiers.
    pub no_tags: bool,
}

#[derive(Clone)]
pub enum Item {
    Folder,
    File { data: Vec<u8>, time: i64, version: usize },
}

#[derive(Default)]
pub struct State {
    /// By path, decoded, without a slash at the end.
    pub items: BTreeMap<String, Item>,
    counter: usize,
}

impl State {
    pub fn put(&mut self, path: &str, data: &[u8], time: i64) {
        self.counter += 1;
        self.items.insert(path.into(), Item::File { data: data.into(), time, version: self.counter });
    }
}

pub struct Webdav {
    pub port: u16,
    /// The folder that the tests use.
    pub top: &'static str,
    pub state: Shared<State>,
    pub trouble: Arc<Trouble>,
}

fn above(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(a, _)| a)
}

impl Webdav {
    pub fn start(kind: Kind) -> Self {
        let (state, trouble) = (Shared::<State>::default(), Arc::<Trouble>::default());
        let top = if kind.times { "/remote.php/dav/files/me" } else { "/dav/me" };
        for (end, _) in top.match_indices('/').skip(1).chain([(top.len(), "")]) {
            state.lock().unwrap().items.insert(top[..end].into(), Item::Folder);
        }
        let s = state.clone();
        let port = web(trouble.clone(), move |r| answer(r, &mut s.lock().unwrap(), kind));
        Self { port, top, state, trouble }
    }
}

fn tag(version: usize, kind: Kind) -> Vec<(&'static str, String)> {
    if kind.no_tags { vec![] } else { vec![("etag", format!("\"v{version}\""))] }
}

fn answer(r: &Request, s: &mut State, kind: Kind) -> Answer {
    // "me:se:cret"
    if r.header("authorization") != Some("Basic bWU6c2U6Y3JldA==") {
        return Answer::new(401);
    }
    let whole = decode(&r.path);
    let path = whole.trim_end_matches('/').to_string();
    let there = s.items.get(&path).cloned();
    match r.method.as_str() {
        "PROPFIND" => match there {
            None => Answer::new(404),
            // As strict as the most widespread server.
            Some(Item::Folder) if !whole.ends_with('/') => Answer::new(301).with("location", format!("{}/", r.path)),
            Some(_) => {
                let inside = r.header("depth") == Some("1");
                let shown = s.items.iter().filter(|(p, _)| **p == path || inside && above(p) == path);
                let all: String = shown.map(|(p, i)| describe(p, i, kind)).collect();
                let xml = format!("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\">{all}</d:multistatus>");
                Answer::new(207).with("content-type", "application/xml").body(xml)
            }
        },
        "GET" => match there {
            Some(Item::File { data, time, version }) => {
                let mut a = Answer::data(r, &data, kind.ranges).with("last-modified", http_date(time));
                a.headers.extend(tag(version, kind));
                a
            }
            _ => Answer::new(404),
        },
        "PUT" => {
            if !matches!(s.items.get(above(&path)), Some(Item::Folder)) {
                return Answer::new(409);
            }
            let wanted = r.header("x-oc-mtime").filter(|_| kind.times).map(|t| t.parse().unwrap());
            s.put(&path, &r.body, wanted.unwrap_or(1_700_000_000));
            Answer::new(if there.is_some() { 204 } else { 201 })
        }
        "MKCOL" if there.is_some() => Answer::new(405),
        "MKCOL" if !matches!(s.items.get(above(&path)), Some(Item::Folder)) => Answer::new(409),
        "MKCOL" => {
            s.items.insert(path, Item::Folder);
            Answer::new(201)
        }
        "DELETE" | "MOVE" if there.is_none() => Answer::new(404),
        "DELETE" => {
            s.items.retain(|p, _| *p != path && !p.starts_with(&format!("{path}/")));
            Answer::new(204)
        }
        "MOVE" => {
            let to = decode(r.header("destination").unwrap().split_once("://").unwrap().1);
            let to = to[to.find('/').unwrap()..].trim_end_matches('/').to_string();
            if s.items.contains_key(&to) && r.header("overwrite") == Some("F") {
                return Answer::new(412);
            }
            s.items.retain(|p, _| *p != to && !p.starts_with(&format!("{to}/")));
            let moved: Vec<String> = s.items.keys().filter(|p| **p == path || p.starts_with(&format!("{path}/"))).cloned().collect();
            for p in moved {
                let item = s.items.remove(&p).unwrap();
                s.items.insert(format!("{to}{}", &p[path.len()..]), item);
            }
            Answer::new(201)
        }
        _ => Answer::new(405),
    }
}

fn describe(path: &str, item: &Item, kind: Kind) -> String {
    let encoded: String =
        path.bytes().map(|b| if b.is_ascii_alphanumeric() || b"/.-_".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let path = if kind.gateway { format!("http://inside.example.com:81/other{encoded}") } else { encoded };
    let ok = "<d:status>HTTP/1.1 200 OK</d:status>";
    let missing = "<d:propstat><d:prop><d:quota-available-bytes/><d:getetag>\"wrong\"</d:getetag></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>";
    match item {
        Item::Folder => format!(
            "<d:response><d:href>{path}/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:quota-available-bytes>5000</d:quota-available-bytes></d:prop>{ok}</d:propstat></d:response>"
        ),
        Item::File { data, time, version } => {
            let tag = tag(*version, kind).pop().map_or(String::new(), |t| format!("<d:getetag>{}</d:getetag>", t.1.replace('"', "&quot;")));
            format!(
                "<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>{}</d:getcontentlength><d:getlastmodified>{}</d:getlastmodified>{tag}</d:prop>{ok}</d:propstat>{missing}</d:response>",
                data.len(),
                http_date(*time)
            )
        }
    }
}
