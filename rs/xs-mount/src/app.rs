//! Running a mount, for the console and the tray alike: connect, read the tree (or load
//! the saved one with the server away), mount it, then look after it until stopped —
//! reporting the connection going and coming back, refreshing the tree, filling pins and
//! logging what reads cost. The tray keeps trying a mount that cannot start yet (the
//! network may come up after login); the console reports the failure and stops.
//!
//! The mounting itself is passed in as a [`Mounter`], so all of this runs and is tested
//! anywhere; on Windows it is WinFsp's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xs_fs::{Client, Error};

use crate::link::{Connect, Link};
use crate::log;
use crate::settings::{count, MountSpec};
use crate::volume::PinProgress;
use crate::Volume;

/// Mounts a volume, returning what keeps it mounted (dropping it unmounts) and where it
/// is mounted.
pub type Mounter = Arc<dyn Fn(&Arc<Volume>, &MountSpec) -> Result<(Box<dyn Send>, String), String> + Send + Sync>;

/// Connects and reads the tree: [`open_volume`], or a stand-in for tests.
pub type Opener = Arc<dyn Fn(&MountSpec) -> Result<Volume, String> + Send + Sync>;

/// A link that has been down this long counts as offline rather than reconnecting.
const RECONNECTING_FOR: Duration = Duration::from_secs(120);
/// How often reads are summed up in the log, when there were any.
const STATS_EVERY: Duration = Duration::from_secs(60);
/// The longest wait between attempts to start a mount.
const MAX_RETRY: Duration = Duration::from_secs(60);

/// Makes connections: the server command through ssh set up to run unattended, with a
/// watchdog for connections that stall.
pub fn connector(spec: &MountSpec) -> Connect {
    let (rsh, server_cmd, target) = (spec.rsh.clone(), spec.server_cmd.clone(), spec.target.clone());
    let timeout = Duration::from_secs(spec.timeout);
    Box::new(move || {
        let command = xs_fs::target::server_command_with(rsh.as_deref(), &server_cmd, &target, xs_fs::target::UNATTENDED_SSH)
            .map_err(Error::Closed)?;
        let client = Client::spawn(command)?;
        client.watch(timeout, Duration::from_secs(15).min(timeout));
        Ok(client)
    })
}

/// Connect and read the tree. With `allow_saved`, a server that cannot be reached is
/// tried again in the background while the volume starts from the tree saved beside the
/// disk cache, if there is one.
pub fn open_volume(spec: &MountSpec, allow_saved: bool) -> Result<Volume, String> {
    // Fails here if the command cannot even be put together.
    xs_fs::target::server_command(spec.rsh.as_deref(), &spec.server_cmd, &spec.target)?;
    let options = spec.volume_options();
    let grace = Duration::from_secs(spec.timeout);
    let connect = connector(spec);
    let started = Instant::now();
    let link = match connect() {
        Ok(client) => Link::reconnecting(Some(client), connect, grace),
        Err(error) => {
            let saved = allow_saved && options.disk_cache.as_ref().is_some_and(|(dir, _)| dir.join("tree").is_file());
            if !saved {
                return Err(error.to_string());
            }
            log::warn(format!(
                "{}: {error}\nmounting the last tree seen; cached files can be read, and the server is tried again",
                spec.name
            ));
            Link::reconnecting(None, connect, grace)
        }
    };
    let volume = Volume::load(link, options).map_err(|error| format!("reading the tree: {error}"))?;
    let tree = volume.tree();
    let dirs = (1..tree.len()).filter(|&id| tree.node(id).is_dir()).count();
    log::info(format!(
        "{}: {}: {}, {}, {} changed for Windows ({} in {:.1} s)",
        spec.name,
        spec.target,
        count(tree.len() - 1 - dirs, "file"),
        count(dirs, "folder"),
        count(tree.renamed().len(), "name"),
        if volume.from_snapshot() { "the saved tree, read" } else { "read" },
        started.elapsed().as_secs_f64()
    ));
    Ok(volume)
}

/// Where a mount stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Starting,
    /// Could not start; trying again.
    Waiting(String),
    Mounted,
    /// Could not start, and not trying again.
    Failed(String),
    Stopped,
}

/// A mount's state in a word, for the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Connected,
    Starting,
    Reconnecting,
    Offline,
    Failed,
}

/// A mount's state for a person: the tray menu, its tooltip and the console.
#[derive(Debug, Clone)]
pub struct Report {
    pub name: String,
    /// Where it is mounted, once it is.
    pub mount_point: Option<String>,
    pub health: Health,
    /// Why it is not connected.
    pub why: String,
    /// Bytes in the disk cache and its limit.
    pub cache: Option<(u64, u64)>,
    pub pins: Option<PinProgress>,
}

fn gib(bytes: u64) -> String {
    let gib = bytes as f64 / f64::from(1u32 << 30);
    if gib < 10.0 {
        format!("{gib:.1}")
    } else {
        format!("{gib:.0}")
    }
}

impl Report {
    /// `R:  roms` once mounted.
    pub fn title(&self) -> String {
        match &self.mount_point {
            Some(point) => format!("{point}  {}", self.name),
            None => self.name.clone(),
        }
    }

    /// `connected`, `reconnecting (why)`...
    pub fn state(&self) -> String {
        match self.health {
            Health::Connected => "connected".into(),
            Health::Starting => "starting".into(),
            Health::Reconnecting => format!("reconnecting ({})", self.why),
            Health::Offline if self.mount_point.is_some() => format!("offline, cached files readable ({})", self.why),
            Health::Offline => format!("not mounted yet, trying again ({})", self.why),
            Health::Failed => format!("failed: {}", self.why),
        }
    }

    /// The cache and the pins, if there is a disk cache.
    pub fn detail(&self) -> Option<String> {
        let (used, limit) = self.cache?;
        let mut text = format!("{} of {} GiB cached", gib(used), gib(limit));
        if let Some(pins) = self.pins.filter(|pins| pins.files > 0) {
            if pins.cached_bytes >= pins.bytes {
                text += &format!(", pinned folders on disk ({} GiB)", gib(pins.bytes));
            } else {
                text += &format!(", pinned {} of {} GiB", gib(pins.cached_bytes), gib(pins.bytes));
            }
        }
        Some(text)
    }
}

struct Shared {
    spec: MountSpec,
    stop: AtomicBool,
    phase: Mutex<Phase>,
    volume: Mutex<Option<Arc<Volume>>>,
    /// What keeps it mounted, and where.
    mounted: Mutex<Option<(Box<dyn Send>, String)>>,
    pins: Mutex<Option<PinProgress>>,
}

/// A mount being started or kept.
pub struct Running {
    shared: Arc<Shared>,
}

impl Running {
    /// Start a mount in the background. With `retry`, a mount that cannot start is tried
    /// again (after 5 s, doubling to a minute); without, it ends as failed.
    pub fn start(spec: MountSpec, mounter: Mounter, retry: bool) -> Running {
        Running::start_with(spec, Arc::new(|spec: &MountSpec| open_volume(spec, true)), mounter, retry)
    }

    pub fn start_with(spec: MountSpec, opener: Opener, mounter: Mounter, retry: bool) -> Running {
        let shared = Arc::new(Shared {
            spec,
            stop: AtomicBool::new(false),
            phase: Mutex::new(Phase::Starting),
            volume: Mutex::new(None),
            mounted: Mutex::new(None),
            pins: Mutex::new(None),
        });
        let thread = shared.clone();
        let name = format!("xs-mount {}", shared.spec.name);
        let started = std::thread::Builder::new().name(name).spawn(move || run(&thread, &opener, &mounter, retry));
        if let Err(error) = started {
            *shared.phase.lock().unwrap_or_else(|e| e.into_inner()) = Phase::Failed(error.to_string());
        }
        Running { shared }
    }

    pub fn spec(&self) -> &MountSpec {
        &self.shared.spec
    }

    pub fn phase(&self) -> Phase {
        self.shared.phase.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Wait until the mount has started, or failed to (or is waiting to try again).
    pub fn wait_started(&self) -> Phase {
        loop {
            match self.phase() {
                Phase::Starting => std::thread::sleep(Duration::from_millis(50)),
                phase => return phase,
            }
        }
    }

    pub fn volume(&self) -> Option<Arc<Volume>> {
        self.shared.volume.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn mount_point(&self) -> Option<String> {
        self.shared.mounted.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, point)| point.clone())
    }

    /// Unmount, and stop looking after the mount (or trying to start it).
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let mounted = self.shared.mounted.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((guard, point)) = mounted {
            drop(guard);
            log::info(format!("{}: unmounted {point}", self.shared.spec.name));
        }
        self.shared.volume.lock().unwrap_or_else(|e| e.into_inner()).take();
        *self.shared.phase.lock().unwrap_or_else(|e| e.into_inner()) = Phase::Stopped;
    }

    pub fn report(&self) -> Report {
        let shared = &self.shared;
        let mut report = Report {
            name: shared.spec.name.clone(),
            mount_point: self.mount_point(),
            health: Health::Starting,
            why: String::new(),
            cache: None,
            pins: *shared.pins.lock().unwrap_or_else(|e| e.into_inner()),
        };
        match self.phase() {
            Phase::Starting => {}
            Phase::Waiting(why) => (report.health, report.why) = (Health::Offline, why),
            Phase::Failed(why) => (report.health, report.why) = (Health::Failed, why),
            Phase::Stopped => (report.health, report.why) = (Health::Offline, "stopped".into()),
            Phase::Mounted => {
                if let Some(volume) = self.volume() {
                    let link = volume.link();
                    report.health = match link.down_for() {
                        None => Health::Connected,
                        Some(down) if down < RECONNECTING_FOR && link.connected_once() && link.reconnects() => {
                            Health::Reconnecting
                        }
                        Some(_) => Health::Offline,
                    };
                    if report.health != Health::Connected {
                        report.why = link.why();
                    }
                    report.cache = volume.fetcher().store().disk.as_ref().map(|disk| (disk.bytes(), disk.limit()));
                }
            }
        }
        report
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Sleep, waking early if the mount is stopped; false if it was.
fn pause(shared: &Shared, time: Duration) -> bool {
    let until = Instant::now() + time;
    while Instant::now() < until {
        if shared.stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(until.saturating_duration_since(Instant::now())));
    }
    !shared.stop.load(Ordering::Relaxed)
}

fn set_phase(shared: &Shared, phase: Phase) {
    let mut current = shared.phase.lock().unwrap_or_else(|e| e.into_inner());
    // A stop wins over whatever the mount thread was about to say.
    if *current != Phase::Stopped {
        *current = phase;
    }
}

fn run(shared: &Arc<Shared>, opener: &Opener, mounter: &Mounter, retry: bool) {
    let name = &shared.spec.name;
    let mut volume: Option<Arc<Volume>> = None;
    let mut backoff = Duration::from_secs(5);
    let mut last_error = String::new();
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let attempt = match &volume {
            Some(volume) => Ok(volume.clone()),
            None => opener(&shared.spec).map(Arc::new),
        }
        .and_then(|opened| {
            volume = Some(opened.clone());
            mounter(&opened, &shared.spec).map(|mounted| (opened, mounted))
        });
        match attempt {
            Ok((opened, (guard, point))) => {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                log::info(format!("{name}: mounted at {point}"));
                *shared.volume.lock().unwrap_or_else(|e| e.into_inner()) = Some(opened.clone());
                *shared.mounted.lock().unwrap_or_else(|e| e.into_inner()) = Some((guard, point));
                set_phase(shared, Phase::Mounted);
                look_after(shared, &opened);
                return;
            }
            Err(error) if !retry => {
                log::error(format!("{name}: {error}"));
                set_phase(shared, Phase::Failed(error));
                return;
            }
            Err(error) => {
                if error != last_error {
                    log::warn(format!("{name}: {error}; trying again"));
                    last_error = error.clone();
                }
                set_phase(shared, Phase::Waiting(error));
                if !pause(shared, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(MAX_RETRY);
            }
        }
    }
}

/// Until stopped: report the connection going and coming back; refresh the tree on
/// schedule, when a read found a file changed, and after each reconnect; fill the pins
/// whenever connected and something may be missing; sum up reads in the log.
fn look_after(shared: &Shared, volume: &Arc<Volume>) {
    let name = &shared.spec.name;
    let refresh_every = shared.spec.refresh_seconds;
    let link = volume.link();
    let stats = volume.fetcher().stats();
    let mut was_up = link.is_up();
    let mut generation = link.generation();
    let mut last_refresh = Instant::now();
    let mut last_stats = (Instant::now(), stats.counters());
    let mut pins_due = true;
    let mut pins_failed = false;
    let mut failing = false;
    while pause(shared, Duration::from_secs(1)) {
        if last_stats.0.elapsed() >= STATS_EVERY {
            let now = stats.counters();
            if let Some(summary) = now.since(&last_stats.1).summary() {
                log::info(format!("{name}: last minute: {summary}"));
            }
            let (problems, more) = stats.take_problems();
            for problem in problems {
                log::warn(format!("{name}: read failed: {problem}"));
            }
            if more > 0 {
                log::warn(format!("{name}: {more} more reads failed"));
            }
            last_stats = (Instant::now(), now);
        }
        let up = link.is_up();
        if up != was_up {
            if up {
                log::info(format!("{name}: connected to the server again"));
            } else {
                log::warn(format!("{name}: lost the server ({}); reconnecting, cached files stay readable", link.why()));
            }
            was_up = up;
        }
        if !up {
            continue;
        }
        let reconnected = link.generation() != generation;
        let due = refresh_every > 0 && last_refresh.elapsed() >= Duration::from_secs(refresh_every);
        if reconnected || due || volume.is_stale() {
            generation = link.generation();
            last_refresh = Instant::now();
            match volume.refresh() {
                Ok(found) => {
                    failing = false;
                    if found.added + found.changed + found.removed > 0 {
                        log::info(format!(
                            "{name}: refreshed: {} added, {} changed, {} removed",
                            found.added, found.changed, found.removed
                        ));
                        pins_due = true;
                    }
                }
                // Said once per run of failures; the stale mark brings the next try.
                Err(error) if !failing => {
                    failing = true;
                    log::warn(format!("{name}: refresh failed: {error}"));
                }
                Err(_) => {}
            }
            pins_due |= reconnected || pins_failed;
        }
        if pins_due && volume.fetcher().store().disk.is_some() {
            pins_due = false;
            let done = volume.fill_pins(|progress| {
                *shared.pins.lock().unwrap_or_else(|e| e.into_inner()) = Some(progress);
            });
            if done.failed_blocks > 0 {
                if !pins_failed {
                    log::warn(format!(
                        "{name}: {} blocks of pinned files could not be fetched; trying again at the next refresh",
                        done.failed_blocks
                    ));
                }
            } else if done.files > 0 && done.cached_bytes > 0 {
                log::info(format!("{name}: pinned folders are on disk ({} files, {} GiB)", done.files, gib(done.bytes)));
            }
            pins_failed = done.failed_blocks > 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_read_as_sentences() {
        let mut report = Report {
            name: "roms".into(),
            mount_point: Some("R:".into()),
            health: Health::Connected,
            why: String::new(),
            cache: Some((12 << 30, 50 << 30)),
            pins: Some(PinProgress { files: 3, bytes: 9 << 30, cached_bytes: 4 << 30, failed_blocks: 0 }),
        };
        assert_eq!(report.title(), "R:  roms");
        assert_eq!(report.state(), "connected");
        assert_eq!(report.detail().unwrap(), "12 of 50 GiB cached, pinned 4.0 of 9.0 GiB");
        report.pins.as_mut().unwrap().cached_bytes = 9 << 30;
        assert_eq!(report.detail().unwrap(), "12 of 50 GiB cached, pinned folders on disk (9.0 GiB)");
        report.health = Health::Offline;
        report.why = "host unreachable".into();
        assert_eq!(report.state(), "offline, cached files readable (host unreachable)");
        report.mount_point = None;
        assert_eq!(report.state(), "not mounted yet, trying again (host unreachable)");
        report.cache = None;
        assert_eq!(report.detail(), None);
    }
}
