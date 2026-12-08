//! Losing the server and getting it back (E4): the client's watchdog, the reconnecting
//! link, mounting from the saved tree, and what a failed start says.

#![cfg(unix)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use xs_fs::proto::{self, frame_type, ServerHello};
use xs_fs::server::{serve, ServeOptions};
use xs_fs::{Client, Error};
use xs_mount::link::{Connect, Link};
use xs_mount::names::wide;
use xs_mount::status::*;
use xs_mount::{Options, Volume};
use xs_wire::{read_frame, write_frame};

const MIB: usize = 1 << 20;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> TempDir {
    let path = std::env::temp_dir().join(format!("xs-mount-conn-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    TempDir(path)
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

fn library(root: &Path) {
    fs::create_dir_all(root.join("games")).unwrap();
    fs::write(root.join("games/big.iso"), pattern(4 * MIB)).unwrap();
    fs::write(root.join("games/small.bin"), b"tiny").unwrap();
}

/// A connection to an in-process server.
fn serve_in_process(root: &Path) -> Result<Client, Error> {
    let (client_read, server_write) = io::pipe()?;
    let (server_read, client_write) = io::pipe()?;
    let options = ServeOptions::new(root);
    thread::spawn(move || serve(server_read, server_write, &options));
    Client::connect(client_read, client_write)
}

/// Connects while `up` is set; counts attempts.
fn switchable(root: &Path, up: Arc<AtomicBool>, attempts: Arc<AtomicUsize>) -> Connect {
    let root = root.to_path_buf();
    Box::new(move || {
        attempts.fetch_add(1, Ordering::Relaxed);
        if up.load(Ordering::Relaxed) {
            serve_in_process(&root)
        } else {
            Err(Error::Closed("the host is down".into()))
        }
    })
}

fn read(volume: &Volume, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, NtStatus> {
    let file = volume.open(&wide(path), 0)?;
    let mut buf = vec![0u8; len];
    let result = volume.read(&file, offset, &mut buf);
    volume.close(file);
    buf.truncate(result?);
    Ok(buf)
}

fn drop_connection(volume: &Volume) {
    volume.link().now().expect("connected").0.shutdown();
}

/// A server that says hello and then reads requests without ever answering.
fn silent_server() -> Client {
    let (client_read, mut server_write) = io::pipe().unwrap();
    let (mut server_read, client_write) = io::pipe().unwrap();
    thread::spawn(move || {
        read_frame(&mut server_read).unwrap().unwrap();
        let hello = ServerHello { version: proto::VERSION, features: 0, max_read: 1 << 20, label: "x".into() };
        write_frame(&mut server_write, frame_type::HELLO, &hello.encode()).unwrap();
        while let Ok(Some(_)) = read_frame(&mut server_read) {}
        drop(server_write);
    });
    Client::connect(client_read, client_write).unwrap()
}

#[test]
fn a_stalled_connection_is_ended_and_its_calls_fail() {
    let client = silent_server();
    client.watch(Duration::from_millis(300), Duration::from_secs(60));
    let started = Instant::now();
    let error = client.ping().unwrap_err();
    assert!(matches!(&error, Error::Closed(why) if why.contains("no reply")), "{error}");
    assert!(started.elapsed() >= Duration::from_millis(300) && started.elapsed() < Duration::from_secs(5));
    assert!(client.ping().is_err(), "it stays closed");
}

#[test]
fn an_idle_connection_is_probed() {
    // A silent server is found out with no call made...
    let silent = silent_server();
    silent.watch(Duration::from_millis(200), Duration::from_millis(50));
    let started = Instant::now();
    while silent.closed().is_none() {
        assert!(started.elapsed() < Duration::from_secs(5), "never noticed");
        thread::sleep(Duration::from_millis(10));
    }
    // ...while a live one answers the probes and stays up.
    let dir = temp("idle");
    let live = serve_in_process(&dir.0).unwrap();
    live.watch(Duration::from_millis(200), Duration::from_millis(50));
    thread::sleep(Duration::from_millis(600));
    assert_eq!(live.closed(), None);
    assert!(live.ping().is_ok());
}

#[test]
fn a_dropped_connection_is_made_again_and_reads_carry_on() {
    let dir = temp("reconnect");
    library(&dir.0);
    let (up, attempts) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
    let connect = switchable(&dir.0, up, attempts.clone());
    let link = Link::reconnecting(Some(connect().unwrap()), connect, Duration::from_secs(10));
    let volume = Volume::load(link, Options { read_ahead: 0, ..Options::default() }).unwrap();
    let data = pattern(4 * MIB);

    // A file open across the loss: its server handle is from the old connection.
    let file = volume.open(&wide("\\games\\big.iso"), 0).unwrap();
    let mut buf = vec![0u8; 4096];
    assert_eq!(volume.read(&file, 0, &mut buf), Ok(4096));
    assert_eq!(volume.link().generation(), 1);
    drop_connection(&volume);
    assert_eq!(volume.read(&file, 3 * MIB as u64, &mut buf), Ok(4096), "reopened on the new connection");
    assert_eq!(buf, data[3 * MIB..3 * MIB + 4096]);
    assert_eq!(volume.link().generation(), 2);
    volume.close(file);
    assert_eq!(attempts.load(Ordering::Relaxed), 2);
    assert!(volume.refresh().is_ok());
}

#[test]
fn a_server_that_stays_away_costs_one_wait_then_fails_fast() {
    let dir = temp("away");
    library(&dir.0);
    let (up, attempts) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicUsize::new(0)));
    let connect = switchable(&dir.0, up.clone(), attempts);
    let grace = Duration::from_millis(500);
    let link = Link::reconnecting(Some(connect().unwrap()), connect, grace);
    let volume = Volume::load(link, Options { read_ahead: 0, ..Options::default() }).unwrap();
    assert_eq!(read(&volume, "\\games\\big.iso", 0, 10).unwrap(), pattern(10));

    up.store(false, Ordering::Relaxed);
    drop_connection(&volume);
    let started = Instant::now();
    assert_eq!(read(&volume, "\\games\\big.iso", 2 * MIB as u64, 10), Err(STATUS_NETWORK_UNREACHABLE));
    assert!(started.elapsed() >= grace, "waited for a reconnect");
    let started = Instant::now();
    assert_eq!(read(&volume, "\\games\\small.bin", 0, 10), Err(STATUS_NETWORK_UNREACHABLE));
    assert!(started.elapsed() < Duration::from_millis(200), "no second wait");
    assert_eq!(read(&volume, "\\games\\big.iso", 0, 10).unwrap(), pattern(10), "cached blocks still read");
    assert!(volume.stat(&wide("\\games\\small.bin")).is_ok(), "listings still answer");
    assert!(volume.refresh().is_err());

    up.store(true, Ordering::Relaxed);
    let started = Instant::now();
    while !volume.link().is_up() {
        assert!(started.elapsed() < Duration::from_secs(10), "never came back");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(read(&volume, "\\games\\small.bin", 0, 10).unwrap(), b"tiny");
}

#[test]
fn with_the_server_away_the_volume_loads_from_the_saved_tree() {
    let dir = temp("offline");
    let cache = temp("offline-cache");
    library(&dir.0);
    let options = Options { read_ahead: 0, disk_cache: Some((cache.0.clone(), 1 << 30)), ..Options::default() };
    {
        let volume = Volume::load(serve_in_process(&dir.0).unwrap(), options.clone()).unwrap();
        assert!(!volume.from_snapshot());
        read(&volume, "\\games\\big.iso", 0, MIB).unwrap();
    }

    let (up, attempts) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let link = Link::reconnecting(None, switchable(&dir.0, up.clone(), attempts), Duration::from_secs(10));
    let started = Instant::now();
    let volume = Volume::load(link, options).unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "no wait for a server known to be away");
    assert!(volume.from_snapshot() && volume.is_stale());
    assert_eq!(volume.stat(&wide("\\GAMES\\BIG.ISO")).unwrap().file_size, 4 * MIB as u64);
    assert_eq!(read(&volume, "\\games\\big.iso", 0, MIB).unwrap(), pattern(MIB), "from the disk cache");
    assert_eq!(read(&volume, "\\games\\small.bin", 0, 10), Err(STATUS_NETWORK_UNREACHABLE));

    // The server returns, with a new file.
    fs::write(dir.0.join("games/new.bin"), b"new").unwrap();
    up.store(true, Ordering::Relaxed);
    let started = Instant::now();
    while !volume.link().is_up() {
        assert!(started.elapsed() < Duration::from_secs(10), "never connected");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(volume.refresh().unwrap().added, 1);
    assert_eq!(read(&volume, "\\games\\new.bin", 0, 10).unwrap(), b"new");
}

#[test]
fn without_a_saved_tree_an_unreachable_server_is_an_error() {
    let dir = temp("nothing");
    let link = Link::reconnecting(
        None,
        switchable(&dir.0, Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0))),
        Duration::from_secs(10),
    );
    let options = Options { disk_cache: Some((dir.0.join("cache"), 1 << 30)), ..Options::default() };
    assert!(Volume::load(link, options).is_err());
}

#[test]
fn failed_starts_say_why() {
    let dir = temp("spawn");
    let message = |command: Command| Client::spawn(command).err().expect("fails").to_string();

    let missing = message(Command::new(dir.0.join("no-such-program")));
    assert!(missing.contains("was not found"), "{missing}");

    let mut absent = Command::new("sh");
    absent.args(["-c", "exit 127"]);
    assert!(message(absent).contains("not found on the host"));

    // An ssh that refuses the login, as BatchMode does when only a password would work.
    let ssh = dir.0.join("ssh");
    fs::write(&ssh, "#!/bin/sh\necho 'Permission denied (publickey).' >&2\nexit 255\n").unwrap();
    fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let refused = message(Command::new(&ssh));
    assert!(refused.contains("could not connect or log in"), "{refused}");

    // Any other program exiting 255 is not taken for ssh.
    let mut other = Command::new("sh");
    other.args(["-c", "exit 255"]);
    assert!(!message(other).contains("log in"));
}
