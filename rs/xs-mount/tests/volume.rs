//! The volume against a real server, in one process: what each WinFsp callback would be
//! answered, without Windows.

#![cfg(unix)]

use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread;

use xs_fs::proto::{self, frame_type, ServerHello};
use xs_fs::server::{serve, ServeOptions};
use xs_fs::Client;
use xs_mount::info::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY};
use xs_mount::names::{display, wide};
use xs_mount::status::*;
use xs_mount::volume::{FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE};
use xs_mount::{Options, Volume};
use xs_wire::{read_frame, write_frame};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> TempDir {
    let path = std::env::temp_dir().join(format!("xs-mount-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    TempDir(path)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

fn library(root: &Path) {
    fs::create_dir_all(root.join("PS2")).unwrap();
    fs::create_dir_all(root.join("wii")).unwrap();
    fs::write(root.join("PS2/Big Game.iso"), pattern(9 << 20)).unwrap();
    fs::write(root.join("PS2/small.bin"), b"tiny").unwrap();
    fs::write(root.join("wii/Ivy the Kiwi? [RIVEXJ].rvz"), b"kiwi").unwrap();
    fs::write(root.join("wii/game.rvz"), b"lower").unwrap();
    fs::write(root.join("wii/GAME.rvz"), b"upper").unwrap();
    fs::write(root.join(std::ffi::OsStr::from_bytes(b"wii/caf\xe9.bin")), b"latin").unwrap();
    fs::write(root.join(".hidden"), b"").unwrap();
    for n in 0..300 {
        fs::write(root.join(format!("wii/filler{n:03}")), b"").unwrap();
    }
}

fn volume_with(server: ServeOptions, options: Options) -> Volume {
    let (client_read, server_write) = io::pipe().unwrap();
    let (server_read, client_write) = io::pipe().unwrap();
    thread::spawn(move || serve(server_read, server_write, &server));
    let client = Client::connect(client_read, client_write).unwrap();
    Volume::load(client, options).unwrap()
}

fn volume(root: &Path) -> Volume {
    volume_with(ServeOptions::new(root), Options::default())
}

fn path(text: &str) -> Vec<u16> {
    wide(text)
}

#[test]
fn lookups_ignore_case_and_report_what_is_missing() {
    let dir = temp("lookup");
    library(&dir.0);
    let volume = volume(&dir.0);
    assert!(volume.lookup(&path("\\ps2\\big game.ISO")).is_ok());
    assert_eq!(volume.lookup(&path("\\PS2\\nothing")), Err(STATUS_OBJECT_NAME_NOT_FOUND));
    assert_eq!(volume.lookup(&path("\\nothing\\x")), Err(STATUS_OBJECT_PATH_NOT_FOUND));
    let mapped = volume.lookup(&path("\\wii\\Ivy the Kiwi\u{F03F} [RIVEXJ].rvz")).unwrap();
    assert_eq!(volume.tree().node(mapped).server_path, b"wii/Ivy the Kiwi? [RIVEXJ].rvz");
    let latin = volume.lookup(&[&path("\\wii\\caf")[..], &[0xDCE9], &path(".bin")[..]].concat()).unwrap();
    assert_eq!(volume.tree().node(latin).server_path, b"wii/caf\xe9.bin");
}

#[test]
fn opens_check_what_the_caller_expects() {
    let dir = temp("open");
    library(&dir.0);
    let volume = volume(&dir.0);
    assert!(volume.open(&path("\\PS2"), FILE_DIRECTORY_FILE).is_ok());
    assert_eq!(volume.open(&path("\\PS2"), FILE_NON_DIRECTORY_FILE).err(), Some(STATUS_FILE_IS_A_DIRECTORY));
    assert_eq!(volume.open(&path("\\PS2\\small.bin"), FILE_DIRECTORY_FILE).err(), Some(STATUS_NOT_A_DIRECTORY));
    assert_eq!(volume.open(&path("\\PS2\\none"), 0).err(), Some(STATUS_OBJECT_NAME_NOT_FOUND));
    let root = volume.open(&path("\\"), 0).unwrap();
    assert_eq!(volume.info(root.node).attributes, FILE_ATTRIBUTE_DIRECTORY);
}

#[test]
fn reads_span_several_requests_and_stop_at_the_end() {
    let dir = temp("read");
    library(&dir.0);
    let volume = volume(&dir.0);
    let data = pattern(9 << 20);
    let file = volume.open(&path("\\PS2\\Big Game.iso"), 0).unwrap();
    let info = volume.info(file.node);
    assert_eq!(info.file_size, data.len() as u64);
    assert_eq!(info.attributes, FILE_ATTRIBUTE_READONLY);

    // 6 MiB from an odd offset: two requests at the server's 4 MiB limit.
    let mut buf = vec![0u8; 6 << 20];
    assert_eq!(volume.read(&file, 12345, &mut buf), Ok(buf.len()));
    assert_eq!(buf, &data[12345..12345 + (6 << 20)]);
    // Short at the end, then the end itself.
    let mut tail = vec![0u8; 4096];
    let near_end = data.len() as u64 - 100;
    assert_eq!(volume.read(&file, near_end, &mut tail), Ok(100));
    assert_eq!(&tail[..100], &data[data.len() - 100..]);
    assert_eq!(volume.read(&file, data.len() as u64, &mut tail), Err(STATUS_END_OF_FILE));
    let dir_handle = volume.open(&path("\\PS2"), 0).unwrap();
    assert_eq!(volume.read(&dir_handle, 0, &mut tail), Err(STATUS_FILE_IS_A_DIRECTORY));
    volume.close(file);
    volume.close(dir_handle);
}

#[test]
fn opening_for_attributes_costs_no_server_handle() {
    let dir = temp("lazy");
    library(&dir.0);
    // The server allows one open file at a time.
    let volume = volume_with(ServeOptions { max_handles: 1, ..ServeOptions::new(&dir.0) }, Options::default());
    let a = volume.open(&path("\\PS2\\small.bin"), 0).unwrap();
    let b = volume.open(&path("\\wii\\game~2.rvz"), 0).unwrap();
    let mut buf = [0u8; 16];
    assert_eq!(volume.read(&a, 0, &mut buf), Ok(4));
    assert_eq!(volume.read(&b, 0, &mut buf), Err(STATUS_TOO_MANY_OPENED_FILES));
    volume.close(a);
    assert_eq!(volume.read(&b, 0, &mut buf), Ok(5));
    assert_eq!(&buf[..5], b"lower");
}

#[test]
fn listings_page_through_every_entry_once() {
    let dir = temp("list");
    library(&dir.0);
    let volume = volume_with(ServeOptions::new(&dir.0), Options { hide_dot_files: true });
    let root = volume.open(&path("\\"), 0).unwrap();
    let names: Vec<String> = volume.read_dir(&root, None).unwrap().into_iter().map(|(name, _)| display(&name)).collect();
    assert_eq!(names, [".hidden", "PS2", "wii"], "no dot entries in the root");
    let hidden = volume.lookup(&path("\\.hidden")).unwrap();
    assert_ne!(volume.info(hidden).attributes & FILE_ATTRIBUTE_HIDDEN, 0);

    let wii = volume.open(&path("\\WII"), 0).unwrap();
    let all = volume.read_dir(&wii, None).unwrap();
    assert_eq!(display(&all[0].0), ".");
    assert_eq!(display(&all[1].0), "..");
    assert_eq!(all.len(), 2 + 304);
    let names: Vec<String> = all.iter().map(|(name, _)| display(name)).collect();
    assert!(names.contains(&"GAME.rvz".to_string()) && names.contains(&"game~2.rvz".to_string()), "{names:?}");

    // As WinFsp asks when its buffer fills: resume after the last name returned, 50 at a time.
    let mut seen = Vec::new();
    let mut marker: Option<Vec<u16>> = None;
    loop {
        let page: Vec<_> = volume.read_dir(&wii, marker.as_deref()).unwrap().into_iter().take(50).collect();
        if page.is_empty() {
            break;
        }
        marker = Some(page.last().unwrap().0.clone());
        seen.extend(page.into_iter().map(|(name, _)| display(&name)));
    }
    assert_eq!(seen, names, "every entry exactly once, in order");
    let file = volume.open(&path("\\wii\\game.rvz"), 0).unwrap();
    assert_eq!(volume.read_dir(&file, None).err(), Some(STATUS_NOT_A_DIRECTORY));
}

#[test]
fn the_label_and_space_come_from_the_server() {
    let dir = temp("space");
    library(&dir.0);
    let volume = volume_with(ServeOptions { label: Some("roms".into()), ..ServeOptions::new(&dir.0) }, Options::default());
    assert_eq!(volume.label(), wide("roms"));
    let space = volume.space();
    assert!(space.total > 0 && space.avail <= space.total, "{space:?}");
    assert_eq!(volume.space(), space, "cached");
}

#[test]
fn a_lost_connection_fails_reads_at_once() {
    let (client_read, mut server_write) = io::pipe().unwrap();
    let (mut server_read, client_write) = io::pipe().unwrap();
    // A server that answers the hello, the root's stat and the walk, then dies.
    let server = thread::spawn(move || {
        read_frame(&mut server_read).unwrap().unwrap();
        let hello = ServerHello { version: proto::VERSION, features: 0, max_read: 1 << 20, label: "x".into() };
        write_frame(&mut server_write, frame_type::HELLO, &hello.encode()).unwrap();
        let dir = temp("lost");
        fs::write(dir.0.join("f"), b"data").unwrap();
        let root = xs_fs::server::attrs(&fs::metadata(&dir.0).unwrap());
        let file = xs_fs::server::attrs(&fs::metadata(dir.0.join("f")).unwrap());
        for _ in 0..2 {
            let frame = read_frame(&mut server_read).unwrap().unwrap();
            let (id, request) = proto::Request::decode(&frame.payload).unwrap();
            let mut e = proto::reply_header(id, proto::Status::Ok);
            match request {
                proto::Request::Stat { .. } => root.encode(&mut e),
                proto::Request::Walk { .. } => {
                    proto::encode_entries(&mut e, &[proto::Entry { name: b"f".to_vec(), attrs: file.clone() }])
                }
                other => panic!("{other:?}"),
            }
            write_frame(&mut server_write, frame_type::REPLY, &e.bytes).unwrap();
        }
    });
    let volume = Volume::load(Client::connect(client_read, client_write).unwrap(), Options::default()).unwrap();
    server.join().unwrap();
    let file = volume.open(&path("\\f"), 0).unwrap();
    let mut buf = [0u8; 4];
    assert_eq!(volume.read(&file, 0, &mut buf), Err(STATUS_NETWORK_UNREACHABLE));
    // Metadata still answers from the tree.
    assert_eq!(volume.info(file.node).file_size, 4);
}
