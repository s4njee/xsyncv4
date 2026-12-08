//! Running mounts (E5): starting, waiting for a server that is not there yet, failing,
//! stopping, and what the tray and console are told. The mounting itself is a stand-in,
//! so this runs anywhere a server can.

#![cfg(unix)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use xs_fs::server::{serve, ServeOptions};
use xs_fs::Client;
use xs_mount::app::{Health, Mounter, Opener, Phase, Running};
use xs_mount::settings::MountSpec;
use xs_mount::{Options, Volume};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> TempDir {
    let path = std::env::temp_dir().join(format!("xs-mount-app-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(path.join("games")).unwrap();
    fs::write(path.join("games/a.bin"), vec![7u8; 3 << 20]).unwrap();
    TempDir(path)
}

fn spec(name: &str) -> MountSpec {
    MountSpec { name: name.into(), target: format!("host:/{name}"), cache_size: 0, ..MountSpec::default() }
}

/// Serves `root` in process from the attempt numbered `from` on; fails before. Counts.
fn opener(root: &Path, from: usize, attempts: Arc<AtomicUsize>) -> Opener {
    let root = root.to_path_buf();
    Arc::new(move |spec: &MountSpec| {
        if attempts.fetch_add(1, Ordering::Relaxed) + 1 < from {
            return Err("the host is down".into());
        }
        let (client_read, server_write) = io::pipe().map_err(|e| e.to_string())?;
        let (server_read, client_write) = io::pipe().map_err(|e| e.to_string())?;
        let options = ServeOptions::new(&root);
        thread::spawn(move || serve(server_read, server_write, &options));
        let client = Client::connect(client_read, client_write).map_err(|e| e.to_string())?;
        Volume::load(client, Options { read_ahead: 0, ..spec.volume_options() }).map_err(|e| e.to_string())
    })
}

/// A guard that records being dropped, as an unmount.
struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Mounts at R: from the attempt numbered `from` on; counts attempts; `unmounted` is set
/// when the guard is dropped.
fn mounter(from: usize, attempts: Arc<AtomicUsize>, unmounted: Arc<AtomicBool>) -> Mounter {
    Arc::new(move |_volume: &Arc<Volume>, _spec: &MountSpec| {
        if attempts.fetch_add(1, Ordering::Relaxed) + 1 < from {
            return Err("R: is in use".into());
        }
        Ok((Box::new(Guard(unmounted.clone())) as Box<dyn Send>, "R:".to_string()))
    })
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_mount_starts_reports_and_unmounts_when_stopped() {
    let dir = temp("start");
    let unmounted = Arc::new(AtomicBool::new(false));
    let opened = Arc::new(AtomicUsize::new(0));
    let running = Running::start_with(
        spec("roms"),
        opener(&dir.0, 1, opened.clone()),
        mounter(1, Arc::new(AtomicUsize::new(0)), unmounted.clone()),
        false,
    );
    assert_eq!(running.wait_started(), Phase::Mounted);
    let report = running.report();
    assert_eq!((report.health, report.title(), report.state()), (Health::Connected, "R:  roms".into(), "connected".into()));
    assert_eq!(report.cache, None, "no disk cache");
    assert!(running.volume().unwrap().stat(&xs_mount::names::wide("\\games\\a.bin")).is_ok());

    // The server going away shows, and so does its return.
    running.volume().unwrap().link().now().unwrap().0.shutdown();
    let report = running.report();
    assert_eq!(report.health, Health::Offline, "a link that cannot reconnect");
    assert!(report.state().starts_with("offline, cached files readable"), "{}", report.state());

    running.stop();
    assert!(unmounted.load(Ordering::Relaxed));
    assert_eq!(running.phase(), Phase::Stopped);
    assert!(running.volume().is_none());
    assert_eq!(opened.load(Ordering::Relaxed), 1);
}

#[test]
fn without_retrying_a_mount_that_cannot_start_fails_and_says_why() {
    let dir = temp("fail");
    let mounts = Arc::new(AtomicUsize::new(0));
    let running = Running::start_with(
        spec("roms"),
        opener(&dir.0, 99, Arc::new(AtomicUsize::new(0))),
        mounter(1, mounts.clone(), Arc::new(AtomicBool::new(false))),
        false,
    );
    assert_eq!(running.wait_started(), Phase::Failed("the host is down".into()));
    assert_eq!(running.report().state(), "failed: the host is down");
    assert_eq!(mounts.load(Ordering::Relaxed), 0, "nothing to mount");
}

#[test]
fn a_tray_mount_waits_for_its_server_and_keeps_a_volume_it_could_not_mount() {
    let dir = temp("retry");
    let opened = Arc::new(AtomicUsize::new(0));
    let mounts = Arc::new(AtomicUsize::new(0));
    let unmounted = Arc::new(AtomicBool::new(false));
    // The server answers at the second try; then the drive letter is free at the second.
    let running =
        Running::start_with(spec("roms"), opener(&dir.0, 2, opened.clone()), mounter(2, mounts.clone(), unmounted.clone()), true);
    assert_eq!(running.wait_started(), Phase::Waiting("the host is down".into()));
    let report = running.report();
    assert_eq!((report.health, report.mount_point.clone()), (Health::Offline, None));
    assert_eq!(report.state(), "not mounted yet, trying again (the host is down)");
    wait_for("the second attempt", Duration::from_secs(10), || running.phase() == Phase::Waiting("R: is in use".into()));
    wait_for("the mount", Duration::from_secs(20), || running.phase() == Phase::Mounted);
    assert_eq!((opened.load(Ordering::Relaxed), mounts.load(Ordering::Relaxed)), (2, 2), "the tree was read once it could be");
    drop(running);
    assert!(unmounted.load(Ordering::Relaxed), "dropping stops it");
}

#[test]
fn stopping_a_mount_that_is_waiting_ends_its_attempts() {
    let dir = temp("stop");
    let opened = Arc::new(AtomicUsize::new(0));
    let running = Running::start_with(
        spec("roms"),
        opener(&dir.0, 99, opened.clone()),
        mounter(1, Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false))),
        true,
    );
    assert!(matches!(running.wait_started(), Phase::Waiting(_)));
    running.stop();
    thread::sleep(Duration::from_secs(6));
    assert_eq!(opened.load(Ordering::Relaxed), 1, "no attempt after the stop");
    assert_eq!(running.phase(), Phase::Stopped);
}
