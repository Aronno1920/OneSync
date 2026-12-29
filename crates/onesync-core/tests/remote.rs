//! Remote storages. All of them have to keep the same promises, which the rest of the program
//! relies on, and each has its own ways to fail.

mod servers;

use onesync_core::config::DataDir;
use onesync_core::db::Db;
use onesync_core::direct::server::{Offer, Server};
use onesync_core::engine::{Engine, ViewKey};
use onesync_core::error::{Error, Result};
use onesync_core::model::*;
use onesync_core::plan::Action;
use onesync_core::session::Goal;
use onesync_core::storage::local::LocalStorage;
use onesync_core::storage::{self, Control, Entry, Kind, SharedStorage, Storage, TEMP_SUFFIX};
use onesync_core::transfer::checkpoint::Checkpoints;
use onesync_core::transfer::facts::Machine;
use onesync_core::transfer::limit::Limiter;
use onesync_core::transfer::select::{Method, Route};
use onesync_core::transfer::{settle, Buffers, Mover, Order, Trace};
use servers::s3::{Conditions, S3};
use servers::sftp::{Options, Sftp};
use servers::webdav::{self, Webdav};
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

fn s3(port: u16, prefix: &str) -> Location {
    Location::S3 {
        endpoint: format!("http://127.0.0.1:{port}"),
        region: String::new(),
        bucket: "bucket".into(),
        prefix: prefix.into(),
        access_key: servers::s3::ACCESS.into(),
        secret_key: servers::s3::SECRET.into(),
        path_style: true,
    }
}

fn dav(server: &Webdav, inside: &str) -> Location {
    let url = format!("http://localhost:{}{}{inside}", server.port, server.top);
    Location::Webdav { url, login: "me".into(), password: "se:cret".into() }
}

fn sftp(s: &Sftp, path: &str) -> Location {
    Location::Sftp {
        host: "127.0.0.1".into(),
        port: s.port,
        path: path.into(),
        login: "me".into(),
        password: "se:cret".into(),
        key_file: String::new(),
        host_key: s.key.clone(),
    }
}

fn open(l: &Location) -> SharedStorage {
    storage::open(l, chrono::Local::now()).unwrap().0
}

fn data(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[(i % 3) + 1]).collect()
}

/// A folder on this computer to copy from and to.
struct Here {
    dir: tempfile::TempDir,
    st: LocalStorage,
}

impl Here {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let st = LocalStorage::new(dir.path().to_str().unwrap()).unwrap();
        Self { dir, st }
    }
    fn put(&self, name: &str, data: &[u8], seconds: u64) {
        let p = self.dir.path().join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, data).unwrap();
        std::fs::File::options().write(true).open(p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
    }
    fn get(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.path().join(name)).unwrap()
    }
}

fn route(src: &dyn Storage, dst: &dyn Storage, verify: bool) -> Route {
    Route { from: src.place(), to: dst.place(), machine: Machine::now(), wish: Transfers::default(), verify }
}

/// Copy a file as jobs do it. `over` is what it may replace.
fn copy(src: &dyn Storage, from: &str, dst: &dyn Storage, to: &str, over: Option<&Entry>) -> Result<Entry> {
    let expected = src.list(storage::parent(from))?.into_iter().find(|e| e.name == storage::file_name(from)).unwrap();
    let (r, ctl) = (route(src, dst, true), Control::default());
    let mover = Mover { src, dst, route: &r, ctl: &ctl, job: "job", permissions: false };
    let order = Order { from, expected: &expected, to, trace: None };
    let mut b = Buffers::default();
    let staged = mover.stage(&order, &mut b)?;
    if let Some((_, e)) = settle(&[&staged], &ctl, &mut b).pop() {
        return Err(e);
    }
    let e = mover.publish(staged, &order, over)?;
    assert_eq!(ctl.bytes.load(Relaxed), expected.size, "{to}: progress");
    Ok(e)
}

/// Everything in a storage, without what the program keeps there for itself.
fn everything(st: &dyn Storage) -> BTreeMap<String, Option<Vec<u8>>> {
    let (mut out, mut todo) = (BTreeMap::new(), vec![String::new()]);
    while let Some(dir) = todo.pop() {
        for e in st.list(&dir).unwrap() {
            let rel = storage::join(&dir, &e.name);
            match e.kind {
                _ if rel == storage::SERVICE_DIR => {}
                Kind::Folder => {
                    out.insert(rel.clone(), None);
                    todo.push(rel);
                }
                _ => {
                    let mut all = vec![];
                    st.read(&rel, None, &Control::default()).unwrap().data.read_to_end(&mut all).unwrap();
                    out.insert(rel, Some(all));
                }
            }
        }
    }
    out
}

fn stale<T: std::fmt::Debug>(r: Result<T>) {
    assert!(matches!(r, Err(Error::Stale(_))), "{r:?}");
}

/// The promises.
fn keeps_its_promises(st: &dyn Storage) {
    let what = st.display();
    let here = Here::new();
    if !st.root_exists().unwrap() {
        st.create_root().unwrap();
    }
    assert!(st.root_exists().unwrap(), "{what}");
    assert_eq!(st.list("").unwrap(), [], "{what}");

    // Names with characters that mean something in addresses.
    let dir = "a & b/ü #1+2%20";
    let file = format!("{dir}/100% 'x' (1)=ß.txt");
    st.create_dir_all(dir).unwrap();
    assert_eq!(st.stat(dir).unwrap().unwrap().kind, Kind::Folder);
    assert_eq!(st.list("").unwrap().iter().map(|e| (e.name.as_str(), e.kind)).collect::<Vec<_>>(), [("a & b", Kind::Folder)]);
    assert_eq!(st.stat(&file).unwrap(), None);
    assert!(matches!(st.read(&file, None, &Control::default()), Err(Error::NotFound(_))));

    here.put("one", b"first", 1_600_000_001);
    let one = copy(&here.st, "one", st, &file, None).unwrap();
    let listed = st.list(dir).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].same_version(&one) && one.same_version(&st.stat(&file).unwrap().unwrap()), "{what}: {listed:?} {one:?}");
    assert_eq!((listed[0].name.as_str(), listed[0].size), ("100% 'x' (1)=ß.txt", 5));
    if st.caps().keeps_mtime {
        assert_eq!(one.mtime, 1_600_000_001_000_000_000, "{what}");
    }

    // Nothing is overwritten that is not known.
    here.put("two", b"second!", 1_600_000_002);
    stale(copy(&here.st, "two", st, &file, None));
    assert_eq!(everything(st)[&file].as_deref(), Some(&b"first"[..]));
    let two = copy(&here.st, "two", st, &file, Some(&one)).unwrap();
    assert_eq!(everything(st)[&file].as_deref(), Some(&b"second!"[..]));
    assert!(!two.same_version(&one));
    let read = |version| {
        let mut all = vec![];
        let from = st.read(&file, Some(version), &Control::default());
        from.and_then(|mut o| o.data.read_to_end(&mut all).map_err(|e| Error::io(e, "x"))).map(|_| all)
    };
    assert_eq!(read(&two).unwrap(), b"second!");
    stale(read(&one));

    // Renaming, with and without replacing.
    let other = format!("{dir}/other");
    copy(&here.st, "one", st, &other, None).unwrap();
    stale(st.rename_new(&other, &file));
    assert_eq!(everything(st).len(), 4, "two folders, two files");
    st.rename(&other, &file).unwrap();
    assert_eq!(everything(st)[&file].as_deref(), Some(&b"first"[..]));
    st.rename_new(&file, "moved").unwrap();
    assert_eq!(st.stat(&file).unwrap(), None);

    // Folders stay when their last file goes, and go only when they are empty.
    assert_eq!(everything(st).keys().collect::<Vec<_>>(), ["a & b", dir, "moved"], "{what}");
    assert!(st.delete_dir("a & b").is_err());
    st.delete_dir(dir).unwrap();
    st.delete_dir("a & b").unwrap();
    assert!(st.delete_dir("").is_err());

    // More than fits in one answer.
    for n in 0..10 {
        copy(&here.st, "one", st, &format!("many {n}"), None).unwrap();
    }
    assert_eq!(st.list("").unwrap().len(), 11, "{what}");
    st.delete_file("moved").unwrap();
    (0..10).for_each(|n| st.delete_file(&format!("many {n}")).unwrap());
    assert_eq!(everything(st).len(), 0, "{what}");
}

/// Files of all sizes, there and back.
fn returns_what_it_got(st: &dyn Storage, large: Method) {
    let (here, back) = (Here::new(), Here::new());
    for size in [0, 1, 70_000, (20 << 20) + 5] {
        let name = size.to_string();
        here.put(&name, &data(size), 1_650_000_000);
        let sent = copy(&here.st, &name, st, &name, None).unwrap();
        assert!(sent.same_version(&st.stat(&name).unwrap().unwrap()), "{}: {name}", st.display());
        let e = copy(st, &name, &back.st, &name, None).unwrap();
        assert!(back.get(&name) == data(size), "{}: {name}", st.display());
        if st.caps().keeps_mtime || st.caps().atomic_write {
            assert_eq!(e.mtime, 1_650_000_000_000_000_000, "{}: {name}", st.display());
        }
    }
    assert_eq!(route(&here.st, st, true).choose(20 << 20).method, large);
    assert!(st.list("").unwrap().iter().all(|e| !e.name.ends_with(TEMP_SUFFIX)));
    st.list("").unwrap().iter().for_each(|e| st.delete_file(&e.name).unwrap());
}

/// A job between this computer and a server, with changes on both sides.
fn synchronizes(location: Location) {
    let tmp = tempfile::tempdir().unwrap();
    let data = DataDir::locate(Some(tmp.path().join("data"))).unwrap();
    std::fs::write(data.settings(), r#"{"settings":{"language":"en"}}"#).unwrap();
    let eng = Engine::open(data, false, Box::new(|_| {})).unwrap();
    let here = Here::new();
    let folder = Location::Folder { path: here.dir.path().to_str().unwrap().into(), login: String::new(), password: String::new() };
    let mut job = Job { name: "Test".into(), ..Default::default() };
    job.roots = [folder, location.clone()].map(|location| Root { location, ..Default::default() }).into();
    job.handling.retry_delay_sec = 0;
    for p in [&mut job.handling.questionable, &mut job.handling.substantial_difference, &mut job.handling.other_warning] {
        p.manual = OnWarning::Ignore;
    }
    let id = job.id.clone();
    eng.save_job(job).unwrap();
    let there = open(&location);
    let sync = || {
        let run = eng.start(&id, Goal::Synchronize, false).unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        while !run.is_finished() {
            assert!(Instant::now() < end, "{:?}", eng.overview(&id).messages.into_iter().map(|m| m.text).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(5));
        }
        let log = || eng.log.since(0).into_iter().map(|l| l.text).collect::<Vec<_>>();
        assert!(run.join().unwrap(), "{:#?}", log());
        assert_eq!(everything(&here.st), everything(&*there), "{:#?}", log());
    };

    for (name, text) in [("a.txt", "one"), ("d/b.txt", "two"), ("d/e/c.txt", "three"), ("d/e/f.txt", "four")] {
        here.put(name, text.as_bytes(), 1_600_000_000);
    }
    std::fs::create_dir(here.dir.path().join("empty")).unwrap();
    sync();
    assert_eq!(everything(&*there).len(), 7);
    // Times of folders mean nothing, and some servers show them late.
    let files = |st: &dyn Storage, dir| st.list(dir).unwrap().into_iter().filter(|e| e.kind == Kind::File).collect::<Vec<_>>();
    let state = || (files(&*there, ""), files(&*there, "d"), files(&here.st, "d"));
    let before = state();
    sync();
    assert_eq!(state(), before, "nothing to do the second time");

    // One change of every kind, on both sides.
    here.put("a.txt", b"one, changed", 1_600_000_100);
    std::fs::remove_file(here.dir.path().join("d/e/c.txt")).unwrap();
    let other = Here::new();
    other.put("x", b"two, changed there", 1_600_000_200);
    other.put("new", b"new there", 1_600_000_300);
    let old = there.stat("d/b.txt").unwrap();
    copy(&other.st, "x", &*there, "d/b.txt", old.as_ref()).unwrap();
    copy(&other.st, "new", &*there, "d/new.txt", None).unwrap();
    there.delete_file("d/e/f.txt").unwrap();
    sync();
    let all = everything(&*there);
    let text = |n: &str| all.get(n).map(|d| String::from_utf8(d.clone().unwrap()).unwrap());
    assert_eq!(text("a.txt").as_deref(), Some("one, changed"));
    assert_eq!(text("d/b.txt").as_deref(), Some("two, changed there"));
    assert_eq!(text("d/new.txt").as_deref(), Some("new there"));
    assert_eq!((text("d/e/c.txt"), text("d/e/f.txt")), (None, None));
    assert!(all.contains_key("d/e") && all.contains_key("empty"), "folders that became empty stay");
    // The replaced version is still there.
    let mut kept = vec![];
    let mut todo = vec![storage::SERVICE_DIR.to_string()];
    while let Some(dir) = todo.pop() {
        for e in there.list(&dir).unwrap() {
            let rel = storage::join(&dir, &e.name);
            if e.kind == Kind::Folder { todo.push(rel) } else { kept.push(e.name) }
        }
    }
    kept.sort();
    assert_eq!(kept, ["a.txt", "c.txt"], "versions of what the job has changed there");

    // Reading everything there finds nothing wrong.
    assert!(eng.start(&id, Goal::Check, false).unwrap().join().unwrap());
    let messages = eng.overview(&id).messages.into_iter().map(|m| m.text.to_string()).collect::<Vec<_>>();
    assert_eq!(messages, ["3 files checked, no difference found"]);
    assert_eq!(eng.db.sums(&id).unwrap().len(), 3);
}

#[test]
fn object_storage() {
    for conditions in [Conditions::Heeded, Conditions::Ignored, Conditions::Refused] {
        let server = S3::start(conditions);
        // What does not belong to the folder is never touched.
        let other = servers::s3::Object { data: b"x".to_vec(), tag: "\"t\"".into(), time: None };
        server.state.lock().unwrap().objects.insert("folder2/x".into(), other);
        let st = open(&s3(server.port, "/folder/"));
        keeps_its_promises(&*st);
        returns_what_it_got(&*st, Method::Parts);
        assert!(server.state.lock().unwrap().uploads.is_empty(), "{conditions:?}");
        let s = server.state.lock().unwrap();
        assert_eq!(s.objects.keys().filter(|k| !k.ends_with('/')).collect::<Vec<_>>(), ["folder2/x"]);
    }
    synchronizes(s3(S3::start(Conditions::Heeded).port, "folder"));
    synchronizes(s3(S3::start(Conditions::Refused).port, ""));
}

#[test]
fn web_folder() {
    for kind in [
        webdav::Kind::default(),
        webdav::Kind { ranges: true, times: true, ..Default::default() },
        webdav::Kind { ranges: true, gateway: true, no_tags: true, ..Default::default() },
    ] {
        let server = Webdav::start(kind);
        let st = open(&dav(&server, "/some/folder"));
        if kind.times {
            keeps_its_promises(&*st);
        }
        if !st.root_exists().unwrap() {
            st.create_root().unwrap();
        }
        returns_what_it_got(&*st, Method::Stream);
        assert_eq!(st.free_space(), Some(5000));
    }
    let server = Webdav::start(webdav::Kind { ranges: true, times: true, ..Default::default() });
    synchronizes(dav(&server, "/my files"));
}

#[test]
fn ssh_server() {
    for (posix, replaces) in [(true, false), (true, true), (false, false), (false, true)] {
        let server = Sftp::start(Options { posix, replaces, ..Default::default() });
        let st = open(&sftp(&server, "new/folder"));
        assert!(st.display().ends_with("/home/me/new/folder/"), "{}", st.display());
        keeps_its_promises(&*st);
        // Only OpenSSH is known to take the parts of a file in any order.
        returns_what_it_got(&*st, if posix && !replaces { Method::Parts } else { Method::Stream });
        assert_eq!(st.free_space(), posix.then_some(7000));
        assert_eq!(server.logins.load(Relaxed) <= 4, true, "connections are shared");
    }
    let server = Sftp::start(Options::default());
    synchronizes(sftp(&server, "/home/me"));
}

/// The same with the real OpenSSH, as far as this computer has it.
#[test]
fn openssh_server() {
    let Some(program) = servers::sftp::openssh() else {
        println!("OpenSSH is not there");
        return;
    };
    let server = Sftp::start(Options { program: Some(program), ..Default::default() });
    let st = open(&sftp(&server, "new/folder"));
    keeps_its_promises(&*st);
    returns_what_it_got(&*st, Method::Parts);
    println!("free space: {:?}", st.free_space());
    synchronizes(sftp(&server, "~/other"));
}

/// A folder that OneSync itself offers.
struct Direct {
    dir: tempfile::TempDir,
    server: Server,
    said: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Direct {
    fn start(read_only: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("offered")).unwrap();
        std::fs::create_dir(dir.path().join("private")).unwrap();
        let (server, said) = Self::serve(dir.path(), "127.0.0.1:0".parse().unwrap(), read_only);
        Self { dir, server, said }
    }
    fn serve(dir: &std::path::Path, address: std::net::SocketAddr, read_only: bool) -> (Server, Arc<std::sync::Mutex<Vec<String>>>) {
        let said = Arc::new(std::sync::Mutex::new(vec![]));
        let offer = Offer { folder: dir.join("offered").to_str().unwrap().into(), address, read_only, new_code: false };
        let say = { let said = said.clone(); Arc::new(move |t: onesync_core::Text| said.lock().unwrap().push(t.to_string())) };
        (Server::start(&DataDir(dir.into()), offer, say).unwrap(), said)
    }
    fn at(&self, folder: &str) -> Location {
        Location::Onesync { host: "127.0.0.1".into(), port: self.server.port(), folder: folder.into(), code: self.server.code() }
    }
}

#[test]
fn direct_transfer() {
    let d = Direct::start(false);
    let st = open(&d.at("/new"));
    keeps_its_promises(&*st);
    returns_what_it_got(&*st, Method::Parts);
    assert!(st.free_space().unwrap() > 0);
    synchronizes(d.at("other"));
    assert_eq!(d.said.lock().unwrap()[0], "127.0.0.1 has connected");
}

/// Safety rules: nobody gets in without the access code, and nobody gets out of the folder.
/// The other computer takes over the parts of a large file that have not changed. If the file is
/// damaged there, that must not include the damaged part. Verifying copies would notice it, but
/// that can be switched off.
#[test]
fn damage_on_another_computer_is_found_and_repaired() {
    for verify in [true, false] {
        damage_there(verify);
    }
}

fn damage_there(verify: bool) {
    let d = Direct::start(false);
    let (here, tmp) = (Here::new(), tempfile::tempdir().unwrap());
    let good = data((20 << 20) + 5);
    here.put("large", &good, 1_650_000_000);
    here.put("small", b"small", 1_650_000_000);
    let eng = Engine::open(DataDir::locate(Some(tmp.path().into())).unwrap(), false, Box::new(|_| {})).unwrap();
    let mut job = Job { name: "Test".into(), ..Default::default() };
    let folder = Location::Folder { path: here.dir.path().to_str().unwrap().into(), login: String::new(), password: String::new() };
    job.roots = [folder, d.at("")].map(|location| Root { location, ..Default::default() }).into();
    job.handling.substantial_difference.manual = OnWarning::Ignore;
    job.rules.verify = verify;
    let id = job.id.clone();
    eng.save_job(job).unwrap();
    let run = |goal| eng.start(&id, goal, false).unwrap().join().unwrap();
    assert!(run(Goal::Synchronize) && run(Goal::Check));

    let there = d.dir.path().join("offered").join("large");
    let time = std::fs::metadata(&there).unwrap().modified().unwrap();
    let mut bad = good.clone();
    bad[9 << 20] ^= 1;
    std::fs::write(&there, &bad).unwrap();
    std::fs::File::options().write(true).open(&there).unwrap().set_modified(time).unwrap();
    assert!(!run(Goal::Check));
    let rows = eng.page(&id, &ViewKey { collection: "questionable".into(), ..Default::default() }, 0, 10).rows;
    assert_eq!(rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["large"]);
    let note = rows[0].note.as_ref().unwrap().to_string();
    assert!(note.contains(&open(&d.at("")).display()), "{note}");
    assert!(std::fs::read(&there).unwrap() == bad, "it only reports");

    eng.choose(&id, &[rows[0].index], Action::CopyFrom(0)).unwrap();
    assert!(run(Goal::Synchronize));
    assert!(std::fs::read(&there).unwrap() == good, "repaired, verify: {verify}");
    assert!(run(Goal::Check));
}

#[test]
fn direct_transfer_stays_within_its_limits() {
    let d = Direct::start(false);
    let Location::Onesync { host, port, folder, code } = d.at("") else { unreachable!() };
    let with = |code: String, folder: &str| {
        storage::open(&Location::Onesync { host: host.clone(), port, folder: folder.into(), code }, chrono::Local::now()).map(|(st, _)| st)
    };
    // The secret of this server with the key of another one, and the other way round.
    let other = Direct::start(false).server.code();
    let mix = |a: &str, b: &str| {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as E, Engine as _};
        E.encode([&E.decode(a).unwrap()[..32], &E.decode(b).unwrap()[32..]].concat())
    };
    for wrong in [mix(&other, &code), mix(&code, &other)] {
        assert!(matches!(with(wrong, "").err(), Some(Error::AccessDenied(_))));
    }
    assert!(with("nonsense".into(), "").err().unwrap().to_string().contains("access code"));
    assert_eq!(d.said.lock().unwrap().len(), 1, "only one got as far as the secret");
    let place = d.dir.path().file_name().unwrap().to_str().unwrap();
    for outside in ["..", "../private", "a/../../private"] {
        let e = with(code.clone(), outside).err().unwrap().to_string();
        assert!(!e.contains(place), "tells where the folder is: {e}");
    }
    let e = open(&d.at("")).read("not there", None, &Control::default()).err().unwrap().to_string();
    assert!(e.contains("not there") && !e.contains(place), "{e}");
    let st = with(code.clone(), &folder).unwrap();
    std::fs::write(d.dir.path().join("private/secret"), "x").unwrap();
    assert!(st.list("../private").is_err() && st.read("../private/secret", None, &Control::default()).is_err());
    // A link inside leads out of it. Links to folders need no special rights on Windows.
    let link = d.dir.path().join("offered").join("link");
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(d.dir.path().join("private")).output().unwrap().status.success());
    #[cfg(unix)]
    std::os::unix::fs::symlink(d.dir.path().join("private"), &link).unwrap();
    assert_eq!(st.stat("link").unwrap().unwrap().kind, Kind::Special);
    assert!(st.list("link").is_err() && st.delete_file("link/secret").is_err() && with(code, "link").is_err());
    assert!(st.read("link/secret", None, &Control::default()).is_err());
    assert!(d.dir.path().join("private/secret").exists());

    let d = Direct::start(true);
    std::fs::write(d.dir.path().join("offered/f"), "text").unwrap();
    let (st, here) = (open(&d.at("")), Here::new());
    here.put("new", b"new", 1);
    let f = copy(&*st, "f", &here.st, "f", None).unwrap();
    assert_eq!(here.get("f"), b"text");
    for r in [
        copy(&here.st, "new", &*st, "new", None).map(drop),
        copy(&here.st, "new", &*st, "f", Some(&f)).map(drop),
        st.delete_file("f"),
        st.create_dir("d"),
        st.rename("f", "g"),
    ] {
        assert!(matches!(r, Err(Error::AccessDenied(_))), "{r:?}");
    }
    assert_eq!(everything(&*st), BTreeMap::from([("f".to_string(), Some(b"text".to_vec()))]));
}

/// The server is started again while a job runs.
#[test]
fn direct_transfer_survives_a_restart() {
    let mut d = Direct::start(false);
    let (st, here, back) = (open(&d.at("")), Here::new(), Here::new());
    here.put("a", b"1", 1);
    copy(&here.st, "a", &*st, "a", None).unwrap();
    let code = d.server.code();
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], d.server.port()));
    // Something that nobody finished.
    let temp = d.dir.path().join("offered").join(storage::temp_name("server, complete files"));
    std::fs::write(&temp, "half").unwrap();
    let port = Direct::start(false);
    drop(std::mem::replace(&mut d.server, port.server));
    std::thread::sleep(Duration::from_millis(300));
    let (server, _) = Direct::serve(d.dir.path(), address, false);
    assert_eq!(server.code(), code, "the access code stays");
    copy(&*st, "a", &back.st, "a", None).unwrap();
    copy(&here.st, "a", &*st, "b", None).unwrap();
    assert_eq!(everything(&*st).len(), 2);
    assert!(!temp.exists(), "cleaned up");
}

/// From every kind of server to every kind of server.
#[test]
fn between_servers() {
    let (ssh, plain) = (Sftp::start(Options::default()), Sftp::start(Options { posix: false, ..Default::default() }));
    let (web, objects) = (Webdav::start(webdav::Kind { ranges: true, times: true, ..Default::default() }), S3::start(Conditions::Heeded));
    let direct = Direct::start(false);
    let all = [open(&sftp(&ssh, "a")), open(&sftp(&plain, "b")), open(&dav(&web, "/c")), open(&s3(objects.port, "d")), open(&direct.at("e"))];
    let here = Here::new();
    let sizes = [5, 9 << 20];
    sizes.iter().for_each(|size| here.put(&size.to_string(), &data(*size), 1_650_000_000));
    for st in &all {
        if !st.root_exists().unwrap() {
            st.create_root().unwrap();
        }
        sizes.iter().for_each(|size| drop(copy(&here.st, &size.to_string(), &**st, &size.to_string(), None).unwrap()));
    }
    for (n, from) in all.iter().enumerate() {
        for to in &all {
            for size in sizes {
                let new = format!("{size} from {n}");
                copy(&**from, &size.to_string(), &**to, &new, None).unwrap();
                let back = storage::checksum(&**to, &new, &Control::default()).unwrap();
                assert!(back == blake3::hash(&data(size)), "{size} bytes from {} to {}", from.display(), to.display());
            }
        }
    }
}

/// The same with real servers. ONESYNC_TEST_PLACES names a file with a list of locations, as
/// they stand in an exported job, where the `host_key` of an SSH server may be `ask`.
/// Everything in these folders is deleted!
#[test]
#[ignore = "needs servers"]
fn real_servers() {
    let file = std::env::var("ONESYNC_TEST_PLACES").expect("ONESYNC_TEST_PLACES");
    let places: Vec<Location> = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    for mut location in places {
        if let Location::Sftp { host, port, host_key, .. } = &mut location {
            if host_key == "ask" {
                *host_key = storage::sftp::host_key(host, *port).unwrap();
            }
        }
        let st = open(&location);
        println!("{}  {:?}", st.display(), st.caps());
        keeps_its_promises(&*st);
        println!("  promises kept");
        let parts = st.place().writes_parts;
        returns_what_it_got(&*st, if parts { Method::Parts } else { Method::Stream });
        println!("  files of all sizes return");
        synchronizes(location);
        println!("  jobs work");
        println!("  free space: {:?}", st.free_space());
    }
}

/// Safety rule: a password is only given to the server that the user has accepted.
#[test]
fn ssh_servers_have_to_prove_who_they_are() {
    let server = Sftp::start(Options::default());
    let with = |key: &str| {
        let Location::Sftp { host, port, path, login, password, key_file, .. } = sftp(&server, "") else { unreachable!() };
        Location::Sftp { host, port, path, login, password, key_file, host_key: key.into() }
    };
    let refused = |key: &str| storage::open(&with(key), chrono::Local::now()).err().unwrap().to_string();
    assert_eq!(storage::sftp::host_key("127.0.0.1", server.port).unwrap(), server.key);
    assert!(refused("").contains(&server.key), "it says which key it is");
    let other = servers::sftp::key(9).public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
    assert!(refused(&other).contains(&server.key));
    assert_eq!(server.logins.load(Relaxed), 0, "nobody heard the password");
    open(&with(server.key.trim_start_matches("SHA256:")));
}

#[test]
fn signing_in_to_ssh_servers() {
    let try_with = |options: Options, password: &str, key_file: &str| {
        let server = Sftp::start(options);
        let Location::Sftp { host, port, path, login, host_key, .. } = sftp(&server, "") else { unreachable!() };
        let l = Location::Sftp { host, port, path, login, password: password.into(), key_file: key_file.into(), host_key };
        let result = storage::open(&l, chrono::Local::now()).map(|_| ());
        (result, server.logins.load(Relaxed))
    };
    let asks = Options { asks: true, ..Default::default() };
    assert!(try_with(asks.clone(), "se:cret", "").0.is_ok(), "servers that ask for the password");
    assert!(matches!(try_with(asks, "wrong", "").0, Err(Error::AccessDenied(_))));
    let (result, attempts) = try_with(Options::default(), "wrong", "");
    assert!(matches!(result, Err(Error::AccessDenied(_))));
    assert_eq!(attempts, 1, "a wrong password is not tried again");

    let dir = tempfile::tempdir().unwrap();
    let (key, file) = (servers::sftp::key(5), dir.path().join("id"));
    std::fs::write(&file, key.to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
    let with_key = Options { key: Some(key.public_key().clone()), password: None, ..Default::default() };
    assert!(try_with(with_key.clone(), "", file.to_str().unwrap()).0.is_ok());
    std::fs::write(&file, servers::sftp::key(6).to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
    assert!(matches!(try_with(with_key.clone(), "", file.to_str().unwrap()).0, Err(Error::AccessDenied(_))));
    std::fs::write(&file, "nonsense").unwrap();
    assert!(try_with(with_key, "", file.to_str().unwrap()).0.unwrap_err().to_string().contains("id"));
}

/// Connections break, servers are busy, answers get lost. The result is the same.
#[test]
fn short_interruptions_do_not_matter() {
    let (web, objects, ssh) = (
        Webdav::start(webdav::Kind { ranges: true, ..Default::default() }),
        S3::start(Conditions::Heeded),
        Sftp::start(Options::default()),
    );
    let places = [(dav(&web, ""), &web.trouble), (s3(objects.port, ""), &objects.trouble), (sftp(&ssh, ""), &ssh.trouble)];
    for (location, trouble) in places {
        let (st, here, back) = (open(&location), Here::new(), Here::new());
        for (n, size) in [1000, 20 << 20].into_iter().enumerate() {
            let name = format!("f{n}");
            here.put(&name, &data(size), 1_650_000_000);
            trouble.busy.store(2, Relaxed);
            trouble.lost.store(1, Relaxed);
            // A large file on a web server is sent in one go, and the job repeats it.
            if matches!(location, Location::Webdav { .. }) && n == 1 {
                (trouble.busy.store(0, Relaxed), trouble.lost.store(0, Relaxed));
            }
            copy(&here.st, &name, &*st, &name, None).unwrap_or_else(|e| panic!("{}: {name}: {e}", st.display()));
            trouble.busy.store(2, Relaxed);
            // The one that is read from beginning to end is repeated by the job, too.
            trouble.cut.store(n * 2, Relaxed);
            copy(&*st, &name, &back.st, &name, None).unwrap_or_else(|e| panic!("{}: {name}: {e}", st.display()));
            assert!(back.get(&name) == data(size));
            trouble.cut.store(0, Relaxed);
        }
        assert_eq!(everything(&*st).len(), 2, "{}", st.display());
    }
}

/// An upload that was stopped continues where it was.
#[test]
fn large_uploads_continue() {
    const SIZE: usize = (48 << 20) + 5;
    let (objects, ssh, direct) = (S3::start(Conditions::Heeded), Sftp::start(Options::default()), Direct::start(false));
    for location in [s3(objects.port, "x"), sftp(&ssh, ""), direct.at("")] {
        let (here, st) = (Here::new(), open(&location));
        here.put("big", &data(SIZE), 1_650_000_000);
        let expected = here.st.list("").unwrap().remove(0);
        let db = Db::open(&here.dir.path().join("state.db")).unwrap();
        let go = |stop_after: u64| {
            let limiter = Arc::new(Limiter::default());
            if stop_after < u64::MAX {
                limiter.configure(&SpeedLimit { on: true, kb_per_sec: 40 << 10, hours: None });
            }
            let ctl = Control::limited(limiter);
            let r = route(&here.st, &*st, false);
            let points = Checkpoints::new(&db, "job", vec!["ra".into(), "rb".into()], db.partials("job").unwrap());
            let mover = Mover { src: &here.st, dst: &*st, route: &r, ctl: &ctl, job: "job", permissions: false };
            let order = Order { from: "big", expected: &expected, to: "big", trace: Some(Trace { checkpoints: &points, root: 1, key: "big", source: "ra" }) };
            std::thread::scope(|s| {
                s.spawn(|| {
                    while ctl.bytes.load(Relaxed) < stop_after.min(SIZE as u64) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    if stop_after < u64::MAX {
                        ctl.cancel();
                    }
                });
                mover.stage(&order, &mut Buffers::default()).and_then(|s| mover.publish(s, &order, None))
            })
        };
        assert!(matches!(go(30 << 20), Err(Error::Cancelled)));
        let kept = db.partials("job").unwrap().remove(0);
        let arrived = kept.hashes.iter().flatten().count();
        assert!(arrived >= 1, "{}: {arrived} parts", st.display());
        assert!(st.stat("big").unwrap().is_none(), "nobody sees it yet");
        let sent = || objects.state.lock().unwrap().requests.get("PUT").copied().unwrap_or(0);
        let before = sent();
        go(u64::MAX).unwrap();
        if matches!(location, Location::S3 { .. }) {
            assert_eq!(sent() - before, kept.hashes.len().max((SIZE as u64).div_ceil(kept.part) as usize) - arrived, "no part twice");
        }
        assert!(db.partials("job").unwrap().is_empty());
        assert!(everything(&*st) == BTreeMap::from([("big".to_string(), Some(data(SIZE)))]), "{}", st.display());
    }
    assert!(objects.state.lock().unwrap().uploads.is_empty());
}

/// When a large file has changed, only the parts that are new cross the line.
#[test]
fn unchanged_parts_are_not_sent_again() {
    const SIZE: usize = (40 << 20) + 5;
    let objects = S3::start(Conditions::Heeded);
    let ssh = servers::sftp::openssh().map(|p| Sftp::start(Options { program: Some(p), ..Default::default() }));
    let through_s3 = || objects.state.lock().unwrap().received;
    let through_ssh = || ssh.as_ref().unwrap().received.load(Relaxed);
    let mut places: Vec<(Location, &dyn Fn() -> usize)> = vec![(s3(objects.port, "x"), &through_s3)];
    if let Some(s) = &ssh {
        places.push((sftp(s, ""), &through_ssh));
    }
    for (location, sent) in places {
        let (here, st) = (Here::new(), open(&location));
        let db = Db::open(&here.dir.path().join("state.db")).unwrap();
        // Returns how many bytes went over the line.
        let go = |src: &dyn Storage, dst: &dyn Storage, to: usize, over: Option<&Entry>| {
            let (r, ctl) = (route(src, dst, true), Control::default());
            let points = Checkpoints::new(&db, "job", vec!["ra".into(), "rb".into()], vec![]);
            let mover = Mover { src, dst, route: &r, ctl: &ctl, job: "job", permissions: false };
            let expected = src.stat("big").unwrap().unwrap();
            let trace = Trace { checkpoints: &points, root: to, key: "big", source: ["rb", "ra"][to] };
            let order = Order { from: "big", expected: &expected, to: "big", trace: Some(trace) };
            let before = sent();
            let staged = mover.stage(&order, &mut Buffers::default()).unwrap();
            let e = mover.publish(staged, &order, over).unwrap();
            assert_eq!(ctl.bytes.load(Relaxed), expected.size, "progress");
            (sent() - before, e)
        };
        // The first time through this program, all of it.
        let mut now = data(SIZE);
        here.put("big", &now, 1_650_000_000);
        let (all, there) = go(&here.st, &*st, 1, None);
        assert!(all >= SIZE, "{}: {all}", st.display());
        // One byte in the second part, and more data at the end.
        now[(8 << 20) + 5] ^= 1;
        now.extend(data(1000));
        here.put("big", &now, 1_650_000_001);
        let (some, there) = go(&here.st, &*st, 1, Some(&there));
        // Parts have 4 or 8 MB.
        assert!((4 << 20..18 << 20).contains(&some), "{}: {some} of {all}", st.display());
        assert!(everything(&*st)["big"].as_ref() == Some(&now), "{}", st.display());

        // What came from there is known as well.
        db.save_parts("job", "rb", "big", &onesync_core::transfer::checkpoint::Parts { size: 1, mtime: 0, tag: None, part: 8 << 20, hashes: vec![] }).unwrap();
        here.st.delete_file("big").unwrap();
        go(&*st, &here.st, 0, None);
        now[0] ^= 1;
        here.put("big", &now, 1_650_000_002);
        let (some, there) = go(&here.st, &*st, 1, Some(&there));
        assert!((4 << 20..10 << 20).contains(&some), "{}: {some} of {all}", st.display());

        // If somebody else has changed the file there, nothing of it is taken over.
        now[1] ^= 1;
        here.put("other", &data(SIZE), 1_650_000_003);
        st.delete_file("big").unwrap();
        let other = copy(&here.st, "other", &*st, "big", None).unwrap();
        assert!(!other.same_version(&there));
        here.put("big", &now, 1_650_000_004);
        let (some, _) = go(&here.st, &*st, 1, Some(&other));
        assert!(some >= SIZE, "{}: {some}", st.display());
        assert!(everything(&*st)["big"].as_ref() == Some(&now), "{}", st.display());
    }
}

/// The same for a job, from the first synchronization to the next.
#[test]
fn jobs_send_only_what_has_changed() {
    let objects = S3::start(Conditions::Heeded);
    let received = || objects.state.lock().unwrap().received;
    let (here, tmp) = (Here::new(), tempfile::tempdir().unwrap());
    let eng = Engine::open(DataDir::locate(Some(tmp.path().into())).unwrap(), false, Box::new(|_| {})).unwrap();
    let mut job = Job { name: "Test".into(), ..Default::default() };
    let folder = Location::Folder { path: here.dir.path().to_str().unwrap().into(), login: String::new(), password: String::new() };
    job.roots = [folder, s3(objects.port, "x")].map(|location| Root { location, ..Default::default() }).into();
    let id = job.id.clone();
    eng.save_job(job).unwrap();
    let mut now = data((40 << 20) + 5);
    // Returns how much went over the line.
    let sync = |now: &[u8], time| {
        here.put("big", now, time);
        let before = received();
        assert!(eng.start(&id, Goal::Synchronize, false).unwrap().join().unwrap());
        assert!(everything(&*open(&s3(objects.port, "x")))["big"].as_deref() == Some(now));
        received() - before
    };
    let all = sync(&now, 1_650_000_000);
    assert!(all >= now.len(), "{all}");
    now[(8 << 20) + 5] ^= 1;
    let some = sync(&now, 1_650_000_010);
    assert!((4 << 20..18 << 20).contains(&some), "{some} of {all}");
}

/// Safety rule: a file that changes while it is being read is not taken for a complete one.
#[test]
fn changes_during_a_download_are_noticed() {
    let web = Webdav::start(webdav::Kind::default());
    let ssh = Sftp::start(Options::default());
    let path = format!("{}/f", web.top);
    web.state.lock().unwrap().put(&path, &data(1000), 1_600_000_000);
    std::fs::write(ssh.home.join("f"), data(1000)).unwrap();
    let change_web = || web.state.lock().unwrap().put(&path, &data(1000), 1_600_000_001);
    let change_ssh = || std::fs::write(ssh.home.join("f"), data(1001)).unwrap();
    for (location, change) in [(dav(&web, ""), &change_web as &dyn Fn()), (sftp(&ssh, ""), &change_ssh)] {
        let st = open(&location);
        let version = st.stat("f").unwrap().unwrap();
        // Between the beginning and the end.
        let mut opened = st.read("f", Some(&version), &Control::default()).unwrap();
        change();
        let failed = opened.data.read_to_end(&mut vec![]).map_err(|e| Error::io(e, "f"));
        stale(failed);
        stale(st.read("f", Some(&version), &Control::default()).and_then(|mut o| {
            o.data.read_to_end(&mut vec![]).map_err(|e| Error::io(e, "f"))
        }));
    }
}

#[test]
fn wrong_keys_and_names_are_explained() {
    let server = S3::start(Conditions::Heeded);
    let root = |change: &dyn Fn(&mut Location)| {
        let mut l = s3(server.port, "x");
        change(&mut l);
        open(&l).root_exists().unwrap_err()
    };
    let wrong_key = root(&|l| *l.secrets_mut()[0] = "wrong".into());
    assert!(matches!(&wrong_key, Error::AccessDenied(why) if why.contains("About SignatureDoesNotMatch.")), "{wrong_key}");
    let wrong_bucket = root(&|l| if let Location::S3 { bucket, .. } = l { *bucket = "other".into() });
    assert!(matches!(wrong_bucket, Error::DeviceNotFound(_)), "{wrong_bucket}");

    let web = Webdav::start(webdav::Kind::default());
    let Location::Webdav { url, login, .. } = dav(&web, "") else { unreachable!() };
    let wrong = open(&Location::Webdav { url, login, password: "x".into() }).root_exists();
    assert!(matches!(wrong, Err(Error::AccessDenied(_))));
    let nobody = open(&s3(1, "")).root_exists();
    assert!(matches!(nobody, Err(Error::Network(_))));
}

