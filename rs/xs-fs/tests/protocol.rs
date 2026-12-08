//! The server and client together, in one process over pipes: every operation, the path
//! rules, errors, concurrency, and what happens when the connection ends.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::Path;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use xs_fs::proto::{self, frame_type, ClientHello, Kind, Request, ServerHello, Status};
use xs_fs::server::{serve, ServeOptions};
use xs_fs::{Client, Error};
use xs_wire::{read_frame, write_frame, Decoder};

fn start(options: ServeOptions) -> (Client, JoinHandle<io::Result<()>>) {
    let (client_read, server_write) = io::pipe().unwrap();
    let (server_read, client_write) = io::pipe().unwrap();
    let server = thread::spawn(move || serve(server_read, server_write, &options));
    let client = Client::connect(client_read, client_write).unwrap();
    (client, server)
}

fn connect(root: &Path) -> (Client, JoinHandle<io::Result<()>>) {
    start(ServeOptions::new(root))
}

/// Deterministic bytes that differ at every offset.
fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn remote_status<T: std::fmt::Debug>(result: Result<T, Error>) -> Status {
    match result {
        Err(Error::Remote { status, .. }) => status,
        other => panic!("expected a remote error, got {other:?}"),
    }
}

#[test]
fn attributes_and_listings_match_the_local_filesystem() {
    let dir = tempfile_dir();
    let root = dir.path();
    fs::create_dir(root.join("PS2")).unwrap();
    fs::write(root.join("PS2/Game (USA).iso"), pattern(70_000, 1)).unwrap();
    fs::write(root.join("PS2/b.bin"), b"").unwrap();
    fs::write(root.join("readme"), b"hello").unwrap();
    let (client, server) = connect(root);
    assert_eq!(client.server().label, root.file_name().unwrap().to_string_lossy());
    assert_eq!(client.server().max_read, proto::MAX_READ);

    let attrs = client.stat("PS2/Game (USA).iso").unwrap();
    let local = fs::metadata(root.join("PS2/Game (USA).iso")).unwrap();
    assert_eq!(attrs.kind, Kind::File);
    assert_eq!(attrs.size, 70_000);
    assert_eq!(attrs.mode, local.mode() & 0o7777);
    assert_eq!((attrs.dev, attrs.ino), (local.dev(), local.ino()));
    assert_eq!((attrs.mtime.secs, i64::from(attrs.mtime.nanos)), (local.mtime(), local.mtime_nsec()));
    assert_eq!((attrs.ctime.secs, i64::from(attrs.ctime.nanos)), (local.ctime(), local.ctime_nsec()));
    assert_eq!(client.stat("").unwrap().kind, Kind::Dir);

    let names: Vec<_> = client.read_dir("").unwrap().into_iter().map(|entry| (entry.name, entry.attrs.kind)).collect();
    assert_eq!(names, [(b"PS2".to_vec(), Kind::Dir), (b"readme".to_vec(), Kind::File)]);
    let listed = client.read_dir("PS2").unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].name, b"Game (USA).iso");
    assert_eq!(listed[0].attrs, attrs, "a listing carries the same attributes as stat");
    assert_eq!(listed[1].attrs.size, 0);

    let space = client.statfs().unwrap();
    assert!(space.total > 0 && space.free <= space.total && space.avail <= space.total, "{space:?}");
    assert!(client.ping().unwrap() < Duration::from_secs(5));

    assert_eq!(remote_status(client.stat("missing")), Status::NotFound);
    assert_eq!(remote_status(client.read_dir("readme")), Status::NotDir);
    assert_eq!(remote_status(client.read_dir("readme/x")), Status::NotDir);
    drop(client);
    server.join().unwrap().unwrap();
}

#[test]
fn a_walk_lists_every_entry_in_pages_and_in_name_order() {
    let dir = tempfile_dir();
    let root = dir.path();
    let mut expected = BTreeMap::new();
    for d in 0..5 {
        let sub = format!("dir{d}");
        fs::create_dir(root.join(&sub)).unwrap();
        expected.insert(sub.clone(), Kind::Dir);
        for f in 0..500 {
            let name = format!("{sub}/file{f:04}");
            fs::write(root.join(&name), [d as u8]).unwrap();
            expected.insert(name, Kind::File);
        }
    }
    fs::create_dir_all(root.join("dir0/deep/er")).unwrap();
    expected.insert("dir0/deep".into(), Kind::Dir);
    expected.insert("dir0/deep/er".into(), Kind::Dir);
    let (client, _server) = connect(root);
    let mut pages = 0;
    let mut walked = Vec::new();
    client
        .walk("", |page| {
            pages += 1;
            assert!(page.len() <= proto::WALK_PAGE);
            walked.extend(page.into_iter().map(|entry| (String::from_utf8(entry.name).unwrap(), entry.attrs.kind)));
        })
        .unwrap();
    assert!(pages >= 3, "{pages} pages");
    let as_map: BTreeMap<_, _> = walked.iter().cloned().collect();
    assert_eq!(as_map, expected);
    assert_eq!(walked.len(), expected.len(), "no entry twice");
    // Depth first, each directory's entries in name order, then its subdirectories in order.
    let position = |name: &str| walked.iter().position(|(n, _)| n == name).unwrap();
    assert!(position("dir0") < position("dir1"));
    assert!(position("dir0/deep") < position("dir0/deep/er"));
    assert!(position("dir0/file0000") < position("dir0/file0001"));

    let mut sub = Vec::new();
    client.walk("dir0/deep", |page| sub.extend(page.into_iter().map(|e| e.name))).unwrap();
    assert_eq!(sub, [b"er".to_vec()], "names are relative to the walked directory");
    assert_eq!(remote_status(client.walk("dir0/file0000", |_| {})), Status::NotDir);
}

#[test]
fn reads_return_the_bytes_at_any_offset_from_many_threads() {
    let dir = tempfile_dir();
    let data = pattern(9 << 20, 7);
    fs::write(dir.path().join("disc.iso"), &data).unwrap();
    let (client, _server) = connect(dir.path());
    let (handle, attrs) = client.open("disc.iso").unwrap();
    assert_eq!(attrs.size, data.len() as u64);

    assert_eq!(client.read(handle, 0, 10).unwrap(), &data[..10]);
    assert_eq!(client.read(handle, 12345, 4096).unwrap(), &data[12345..12345 + 4096]);
    let tail = data.len() as u64 - 100;
    assert_eq!(client.read(handle, tail, 4096).unwrap(), &data[data.len() - 100..], "short at the end");
    assert!(client.read(handle, data.len() as u64 + 5, 10).unwrap().is_empty(), "empty past the end");
    let big = client.read(handle, 0, u32::MAX).unwrap();
    assert_eq!(big.len(), proto::MAX_READ as usize, "capped at the server's limit");
    assert_eq!(big, &data[..big.len()]);
    let mut buf = vec![0u8; 1000];
    assert_eq!(client.read_into(handle, 77, &mut buf).unwrap(), 1000);
    assert_eq!(buf, &data[77..1077]);

    let client = Arc::new(client);
    let data = Arc::new(data);
    let threads: Vec<_> = (0..16u64)
        .map(|t| {
            let client = client.clone();
            let data = data.clone();
            thread::spawn(move || {
                for i in 0..40u64 {
                    let offset = (t * 7_919_993 + i * 1_048_573) % data.len() as u64;
                    let len = 1 + ((t * 31 + i * 17) % 300_000) as u32;
                    let got = client.read(handle, offset, len).unwrap();
                    let end = (offset as usize + len as usize).min(data.len());
                    assert_eq!(got, &data[offset as usize..end], "thread {t} read {i}");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    client.close(handle).unwrap();
}

#[test]
fn handles_are_checked_and_limited() {
    let dir = tempfile_dir();
    let root = dir.path();
    for name in ["a", "b", "c"] {
        fs::write(root.join(name), name).unwrap();
    }
    fs::create_dir(root.join("d")).unwrap();
    let (client, _server) = start(ServeOptions { max_handles: 2, ..ServeOptions::new(root) });
    let (a, _) = client.open("a").unwrap();
    let (b, _) = client.open("b").unwrap();
    assert_ne!(a, b);
    assert_eq!(remote_status(client.open("c")), Status::TooMany);
    client.close(a).unwrap();
    let (c, _) = client.open("c").unwrap();
    assert_eq!(client.read(c, 0, 10).unwrap(), b"c");
    assert_eq!(remote_status(client.read(a, 0, 1)), Status::BadHandle, "a closed handle");
    assert_eq!(remote_status(client.close(a)), Status::BadHandle, "closed twice");
    assert_eq!(remote_status(client.read(xs_fs::Handle(999), 0, 1)), Status::BadHandle);
    assert_eq!(remote_status(client.open("d")), Status::IsDir);
    assert_eq!(remote_status(client.open("")), Status::IsDir);
    assert_eq!(remote_status(client.open("missing")), Status::NotFound);
}

#[test]
fn paths_stay_inside_the_served_tree() {
    let outside = tempfile_dir();
    fs::write(outside.path().join("secret"), b"no").unwrap();
    let dir = tempfile_dir();
    let root = dir.path().join("root");
    fs::create_dir_all(root.join("games")).unwrap();
    fs::write(root.join("games/real.bin"), b"real").unwrap();
    symlink("games/real.bin", root.join("inside")).unwrap();
    symlink(outside.path().join("secret"), root.join("outside")).unwrap();
    symlink("nowhere", root.join("dangling")).unwrap();
    symlink(".", root.join("games/loop")).unwrap();
    symlink("..", root.join("games/up")).unwrap();
    let odd = std::ffi::OsStr::from_bytes(b"caf\xe9 \xff.bin");
    fs::write(root.join(odd), b"latin-1").unwrap();
    let (client, _server) = connect(&root);

    for bad in [&b"../root/games"[..], b"/etc/passwd", b"games/../games", b"games//real.bin", b"games/", b"./games", b"a\0b"] {
        assert_eq!(remote_status(client.stat(bad)), Status::Invalid, "{:?}", String::from_utf8_lossy(bad));
    }
    assert_eq!(remote_status(client.stat("outside")), Status::Access);
    assert_eq!(remote_status(client.open("outside")), Status::Access);
    assert_eq!(remote_status(client.stat("dangling")), Status::NotFound);

    let (handle, attrs) = client.open("inside").unwrap();
    assert_eq!(attrs.kind, Kind::File);
    assert_eq!(client.read(handle, 0, 100).unwrap(), b"real");

    let names: Vec<_> = client.read_dir("").unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(
        names,
        [b"caf\xe9 \xff.bin".to_vec(), b"games".to_vec(), b"inside".to_vec()],
        "links out and dangling links are left out"
    );
    let (odd_handle, _) = client.open(b"caf\xe9 \xff.bin").unwrap();
    assert_eq!(client.read(odd_handle, 0, 100).unwrap(), b"latin-1");

    // `games/loop` is the directory itself and `games/up` the root: both listed, neither
    // entered again, so the walk ends.
    let mut walked = Vec::new();
    client.walk("", |page| walked.extend(page.into_iter().map(|e| String::from_utf8_lossy(&e.name).into_owned()))).unwrap();
    walked.sort();
    assert_eq!(walked, ["caf\u{fffd} \u{fffd}.bin", "games", "games/loop", "games/real.bin", "games/up", "inside"]);
}

#[test]
fn a_replaced_file_has_a_new_identity() {
    let dir = tempfile_dir();
    let path = dir.path().join("game.iso");
    fs::write(&path, b"version one").unwrap();
    let (client, _server) = connect(dir.path());
    let (handle, before) = client.open("game.iso").unwrap();
    fs::write(dir.path().join("new"), b"version two!").unwrap();
    fs::rename(dir.path().join("new"), &path).unwrap();
    let after = client.stat("game.iso").unwrap();
    assert!(!before.same_version(&after));
    assert!(after.same_version(&client.stat("game.iso").unwrap()));
    assert_eq!(client.read(handle, 0, 100).unwrap(), b"version one", "an open handle keeps the file it opened");
}

/// A raw connection, for what the client library never sends.
struct Raw {
    input: io::PipeReader,
    output: io::PipeWriter,
    server: JoinHandle<io::Result<()>>,
}

fn raw(root: &Path) -> Raw {
    let (input, server_write) = io::pipe().unwrap();
    let (server_read, output) = io::pipe().unwrap();
    let options = ServeOptions::new(root);
    let server = thread::spawn(move || serve(server_read, server_write, &options));
    Raw { input, output, server }
}

impl Raw {
    fn send(&mut self, kind: u8, payload: &[u8]) {
        write_frame(&mut self.output, kind, payload).unwrap();
        self.output.flush().unwrap();
    }

    fn receive(&mut self) -> Option<xs_wire::Frame> {
        read_frame(&mut self.input).unwrap()
    }

    fn hello(&mut self) -> ServerHello {
        self.send(frame_type::HELLO, &ClientHello { version: proto::VERSION, features: 0 }.encode());
        let frame = self.receive().unwrap();
        assert_eq!(frame.kind, frame_type::HELLO);
        ServerHello::decode(&frame.payload).unwrap()
    }
}

fn fatal_text(frame: &xs_wire::Frame) -> String {
    assert_eq!(frame.kind, frame_type::FATAL);
    Decoder::new(&frame.payload).text().unwrap()
}

#[test]
fn unknown_operations_and_bad_requests_get_answers() {
    let dir = tempfile_dir();
    let mut raw = raw(dir.path());
    raw.hello();
    raw.send(frame_type::REQUEST, &[42, 99]);
    let reply = raw.receive().unwrap();
    let (id, status, start) = proto::decode_reply_header(&reply.payload).unwrap();
    assert_eq!((id, status), (42, Status::Unsupported));
    assert_eq!(Decoder::new(&reply.payload[start..]).text().unwrap(), "unknown operation 99");
    let mut trailing = Request::Ping.encode(43);
    trailing.push(1);
    raw.send(frame_type::REQUEST, &trailing);
    let reply = raw.receive().unwrap();
    assert_eq!(proto::decode_reply_header(&reply.payload).unwrap().1, Status::Invalid);
    // Still serving.
    raw.send(frame_type::REQUEST, &Request::Ping.encode(44));
    assert_eq!(proto::decode_reply_header(&raw.receive().unwrap().payload).unwrap().1, Status::Ok);
    // A frame that is not a request ends the connection, with a reason.
    raw.send(frame_type::REPLY, &[]);
    assert!(fatal_text(&raw.receive().unwrap()).contains("unexpected frame 3"));
    drop(raw.output);
    assert!(raw.server.join().unwrap().is_err());
}

#[test]
fn a_mismatched_hello_gets_a_reason() {
    let dir = tempfile_dir();
    let mut raw = raw(dir.path());
    raw.send(frame_type::HELLO, &ClientHello { version: 9, features: 0 }.encode());
    assert_eq!(fatal_text(&raw.receive().unwrap()), "mount protocol version mismatch: client 9, server 1");
    assert!(raw.server.join().unwrap().is_err());

    let mut raw = self::raw(dir.path());
    let mut xs = b"XSYNC\x01".to_vec();
    xs.extend([4, 0]);
    raw.send(frame_type::HELLO, &xs);
    assert!(fatal_text(&raw.receive().unwrap()).contains("not an xs mount hello"));

    // A client that leaves before saying anything is not an error.
    let raw = self::raw(dir.path());
    drop(raw.output);
    raw.server.join().unwrap().unwrap();
}

#[test]
fn a_root_that_cannot_be_served_is_reported_to_the_client() {
    let dir = tempfile_dir();
    fs::write(dir.path().join("file"), b"").unwrap();
    for root in [dir.path().join("missing"), dir.path().join("file")] {
        let (client_read, server_write) = io::pipe().unwrap();
        let (server_read, client_write) = io::pipe().unwrap();
        let options = ServeOptions::new(&root);
        let server = thread::spawn(move || serve(server_read, server_write, &options));
        match Client::connect(client_read, client_write) {
            Err(Error::Closed(why)) => assert!(why.starts_with(&format!("cannot serve {}", root.display())), "{why}"),
            other => panic!("expected a refusal, got {:?}", other.map(|_| ())),
        }
        assert!(server.join().unwrap().is_err());
    }
}

#[test]
fn a_lost_connection_fails_waiting_and_later_calls() {
    let (client_read, mut server_write) = io::pipe().unwrap();
    let (mut server_read, client_write) = io::pipe().unwrap();
    // A server that answers the hello, takes one request, and dies without replying.
    let server = thread::spawn(move || {
        read_frame(&mut server_read).unwrap().unwrap();
        let hello = ServerHello { version: proto::VERSION, features: 0, max_read: 1 << 20, label: "x".into() };
        write_frame(&mut server_write, frame_type::HELLO, &hello.encode()).unwrap();
        read_frame(&mut server_read).unwrap().unwrap();
    });
    let client = Client::connect(client_read, client_write).unwrap();
    match client.stat("anything") {
        Err(Error::Closed(why)) => assert_eq!(why, "the server closed the connection"),
        other => panic!("expected a closed connection, got {other:?}"),
    }
    server.join().unwrap();
    assert!(matches!(client.ping(), Err(Error::Closed(_))));
}

#[test]
fn the_client_reads_a_server_that_talks_back_out_of_order() {
    // Replies to three requests arrive last-first; each call gets its own.
    let (client_read, mut server_write) = io::pipe().unwrap();
    let (mut server_read, client_write) = io::pipe().unwrap();
    let server = thread::spawn(move || {
        read_frame(&mut server_read).unwrap().unwrap();
        let hello = ServerHello { version: proto::VERSION, features: 0, max_read: 1 << 20, label: "x".into() };
        write_frame(&mut server_write, frame_type::HELLO, &hello.encode()).unwrap();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let frame = read_frame(&mut server_read).unwrap().unwrap();
            let (id, request) = Request::decode(&frame.payload).unwrap();
            let Request::Read { offset, .. } = request else { panic!("{request:?}") };
            ids.push((id, offset));
        }
        for (id, offset) in ids.into_iter().rev() {
            let mut e = proto::reply_header(id, Status::Ok);
            e.raw(offset.to_string().as_bytes());
            write_frame(&mut server_write, frame_type::REPLY, &e.bytes).unwrap();
        }
        let mut rest = Vec::new();
        server_read.read_to_end(&mut rest).unwrap();
    });
    let client = Arc::new(Client::connect(client_read, client_write).unwrap());
    let calls: Vec<_> = (1..=3u64)
        .map(|offset| {
            let client = client.clone();
            thread::spawn(move || client.read(xs_fs::Handle(1), offset, 10).unwrap())
        })
        .collect();
    let answers: Vec<_> = calls.into_iter().map(|call| call.join().unwrap()).collect();
    assert_eq!(answers, [b"1".to_vec(), b"2".to_vec(), b"3".to_vec()]);
    drop(client);
    server.join().unwrap();
}

/// A temporary directory removed on drop (the workspace has no tempfile crate).
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tempfile_dir() -> TempDir {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!("xs-fs-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    TempDir(path)
}
