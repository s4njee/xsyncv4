//! `xs-mount`: mount a tree served over ssh as a read-only Windows drive.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use xs_fs::{Client, Error};
use xs_mount::link::{Connect, Link};
use xs_mount::names::display;
use xs_mount::tree::{Rename, ROOT};
use xs_mount::volume::PinProgress;
use xs_mount::{Options, Volume};

const USAGE: &str = "\
usage: xs-mount [options] HOST:ROOT [DRIVE]
       xs-mount --list [options] HOST:ROOT
       xs-mount --fill [options] --pin PATH... HOST:ROOT

Mount ROOT on HOST, read-only, at DRIVE (such as R:), or at the next free drive letter.
The host runs `xs-rs --serve-fs ROOT` through ssh, which must log in without a password
(a key). A lost connection is made again; with the server away the drive still mounts
from the last tree seen, serving what is cached. Ctrl+C unmounts.

modes:
  --list               print the tree as Windows will show it, then exit; names that
                       had to change are listed at the end (works on any system)
  --fill               fetch the pinned folders into the disk cache, then exit
                       (works on any system)

cache:
  --cache-dir DIR      where blocks are kept (default: %LOCALAPPDATA%\\xs-mount\\cache,
                       or ~/.cache/xs-mount, then a folder per HOST:ROOT)
  --cache-size SIZE    disk cache limit, such as 50G (default 20G; 0 for none)
  --memory-cache SIZE  memory cache limit (default 256M)
  --read-ahead MIB     largest read-ahead window in MiB (default 16; 0 for none)
  --pin PATH           keep every file under PATH (relative to ROOT) on disk, fetched
                       ahead and never evicted; may be repeated
  --refresh-seconds N  read the tree again every N seconds (default 300; 0 never)

connection:
  --timeout N          seconds without a reply before the connection counts as lost,
                       and that calls wait for it to come back (default 30)
  -e COMMAND           the remote shell (default: $XSYNC_RSH, $RSYNC_RSH, then ssh)
  --server-cmd CMD     the server program and its first arguments; ROOT is appended
                       (default: xs-rs --serve-fs)

other:
  --hide-dot-files     mark names starting with a dot hidden
  --disk               mount as a local disk instead of a network drive
  --cache-seconds N    how long Windows may cache file information (default 60)
  -h, --help           this text";

#[derive(PartialEq)]
enum Mode {
    Mount,
    List,
    Fill,
}

struct Args {
    mode: Mode,
    rsh: Option<String>,
    server_cmd: String,
    target: String,
    drive: Option<String>,
    options: Options,
    cache_dir: Option<PathBuf>,
    cache_size: u64,
    refresh_seconds: u64,
    timeout: u64,
    disk: bool,
    cache_seconds: u32,
}

/// A count with an optional K, M, G or T suffix (powers of 1024).
fn parse_size(text: &str) -> Option<u64> {
    let upper = text.to_ascii_uppercase();
    let (digits, shift) = match upper.chars().last()? {
        'K' => (&upper[..upper.len() - 1], 10),
        'M' => (&upper[..upper.len() - 1], 20),
        'G' => (&upper[..upper.len() - 1], 30),
        'T' => (&upper[..upper.len() - 1], 40),
        _ => (&upper[..], 0),
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

fn parse(args: Vec<String>) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        mode: Mode::Mount,
        rsh: None,
        server_cmd: xs_fs::target::DEFAULT_SERVER.to_string(),
        target: String::new(),
        drive: None,
        options: Options::default(),
        cache_dir: None,
        cache_size: 20 << 30,
        refresh_seconds: 300,
        timeout: 30,
        disk: false,
        cache_seconds: 60,
    };
    let mut positional = Vec::new();
    let mut iter = args.into_iter();
    let value = |name: &str, iter: &mut std::vec::IntoIter<String>| iter.next().ok_or(format!("{name} needs a value"));
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--list" => parsed.mode = Mode::List,
            "--fill" => parsed.mode = Mode::Fill,
            "--hide-dot-files" => parsed.options.hide_dot_files = true,
            "--disk" => parsed.disk = true,
            "-e" | "--rsh" => parsed.rsh = Some(value(&arg, &mut iter)?),
            "--server-cmd" => parsed.server_cmd = value(&arg, &mut iter)?,
            "--cache-dir" => parsed.cache_dir = Some(value(&arg, &mut iter)?.into()),
            "--pin" => parsed.options.pins.push(value(&arg, &mut iter)?.trim_matches('/').replace('\\', "/").into_bytes()),
            "--cache-seconds" | "--refresh-seconds" | "--timeout" | "--read-ahead" | "--cache-size" | "--memory-cache" => {
                let text = value(&arg, &mut iter)?;
                let size = parse_size(&text).ok_or(format!("{arg}: not a number: {text}"))?;
                match arg.as_str() {
                    "--cache-seconds" => {
                        parsed.cache_seconds = u32::try_from(size).map_err(|_| "--cache-seconds is too large")?
                    }
                    "--refresh-seconds" => parsed.refresh_seconds = size,
                    "--timeout" if size == 0 => return Err("--timeout must be at least 1".into()),
                    "--timeout" => parsed.timeout = size,
                    "--read-ahead" => parsed.options.read_ahead = size,
                    "--cache-size" => parsed.cache_size = size,
                    _ => parsed.options.memory_cache = size,
                }
            }
            _ if arg.starts_with('-') && arg.len() > 1 => return Err(format!("unknown option {arg}")),
            _ => positional.push(arg),
        }
    }
    match positional.as_slice() {
        [target] => parsed.target = target.clone(),
        [target, drive] if parsed.mode == Mode::Mount => {
            parsed.target = target.clone();
            parsed.drive = Some(drive.clone());
        }
        _ => return Err("expected HOST:ROOT and an optional DRIVE".into()),
    }
    if parsed.mode == Mode::Fill && parsed.options.pins.is_empty() {
        return Err("--fill needs at least one --pin".into());
    }
    Ok(Some(parsed))
}

/// The default cache folder for a target: one folder per HOST:ROOT.
fn default_cache_dir(target: &str) -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("xs-mount").join("cache")
    } else {
        match std::env::var_os("XDG_CACHE_HOME") {
            Some(dir) => PathBuf::from(dir).join("xs-mount"),
            None => PathBuf::from(std::env::var_os("HOME")?).join(".cache").join("xs-mount"),
        }
    };
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in target.bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    let readable: String = target.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(40).collect();
    Some(base.join(format!("{readable}-{:08x}", hash as u32)))
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1).collect()) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("xs-mount: {message}\n\n{USAGE}");
            return ExitCode::from(1);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xs-mount: {message}");
            ExitCode::from(12)
        }
    }
}

fn run(mut args: Args) -> Result<(), String> {
    if args.cache_size > 0 && args.mode != Mode::List {
        let dir =
            args.cache_dir.clone().or_else(|| default_cache_dir(&args.target)).ok_or("no cache folder: give --cache-dir")?;
        args.options.disk_cache = Some((dir, args.cache_size));
    }
    // Fails here, before anything starts, if the command cannot even be put together.
    xs_fs::target::server_command(args.rsh.as_deref(), &args.server_cmd, &args.target)?;
    let connect = connector(&args);
    let started = Instant::now();
    let first = connect();
    let link = match (args.mode == Mode::Mount, first) {
        (false, Err(error)) => return Err(error.to_string()),
        (_, Ok(client)) => Link::reconnecting(Some(client), connect, Duration::from_secs(args.timeout)),
        (true, Err(error)) => {
            let saved = args.options.disk_cache.as_ref().and_then(|(dir, _)| xs_mount::snapshot::load(dir));
            if saved.is_none() {
                return Err(error.to_string());
            }
            eprintln!("xs-mount: {error}\nmounting the last tree seen; cached files can be read, and the server is tried again");
            Link::reconnecting(None, connect, Duration::from_secs(args.timeout))
        }
    };
    let volume = Volume::load(link, args.options.clone()).map_err(|error| format!("reading the tree: {error}"))?;
    let tree = volume.tree();
    let dirs = (1..tree.len()).filter(|&id| tree.node(id).is_dir()).count();
    eprintln!(
        "{}: {} files, {dirs} directories, {} names changed for Windows ({} in {:.1} s)",
        args.target,
        tree.len() - 1 - dirs,
        tree.renamed().len(),
        if volume.from_snapshot() { "the saved tree, read" } else { "read" },
        started.elapsed().as_secs_f64()
    );
    match args.mode {
        Mode::List => list(&volume),
        Mode::Fill => {
            let done = volume.fill_pins(progress_printer());
            eprintln!();
            if done.failed_blocks > 0 {
                Err(format!("{} blocks could not be fetched", done.failed_blocks))
            } else {
                Ok(())
            }
        }
        Mode::Mount => mount(Arc::new(volume), &args),
    }
}

/// Makes connections: the server command through ssh set up to run unattended, with a
/// watchdog for connections that stall.
fn connector(args: &Args) -> Connect {
    let (rsh, server_cmd, target) = (args.rsh.clone(), args.server_cmd.clone(), args.target.clone());
    let timeout = Duration::from_secs(args.timeout);
    Box::new(move || {
        let command = xs_fs::target::server_command_with(rsh.as_deref(), &server_cmd, &target, xs_fs::target::UNATTENDED_SSH)
            .map_err(Error::Closed)?;
        let client = Client::spawn(command)?;
        client.watch(timeout, Duration::from_secs(15).min(timeout));
        Ok(client)
    })
}

/// Prints pin progress on one line, at most a few times a second.
fn progress_printer() -> impl FnMut(PinProgress) {
    let mut last = Instant::now() - Duration::from_secs(1);
    move |state: PinProgress| {
        if last.elapsed() < Duration::from_millis(250) && state.cached_bytes < state.bytes {
            return;
        }
        last = Instant::now();
        let gib = |bytes: u64| bytes as f64 / f64::from(1u32 << 30);
        eprint!(
            "\rpinned: {} files, {:.2} of {:.2} GiB on disk{}   ",
            state.files,
            gib(state.cached_bytes),
            gib(state.bytes),
            if state.failed_blocks > 0 { format!(", {} blocks failed", state.failed_blocks) } else { String::new() }
        );
    }
}

fn list(volume: &Volume) -> Result<(), String> {
    use std::io::Write;
    let tree = volume.tree();
    let mut out = std::io::stdout().lock();
    let mut stack = vec![ROOT];
    let result = (|| -> std::io::Result<()> {
        while let Some(dir) = stack.pop() {
            for &id in tree.children(dir) {
                let size = if tree.node(id).is_dir() { 0 } else { tree.node(id).attrs.size };
                writeln!(out, "{size:>14} {}", tree.windows_path(id))?;
            }
            stack.extend(tree.children(dir).iter().rev().filter(|&&id| tree.node(id).is_dir()));
        }
        for &(id, why) in tree.renamed() {
            let node = tree.node(id);
            let why = match why {
                Rename::Mapped => "characters Windows refuses",
                Rename::CaseCollision => "differs only by case from another name",
            };
            writeln!(out, "renamed: {} <- {} ({why})", display(&node.name), String::from_utf8_lossy(&node.server_path))?;
        }
        Ok(())
    })();
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(|error| error.to_string()),
    }
}

/// In the background: report the connection going and coming back; refresh the tree on
/// schedule, when a read found a file changed, and after each reconnect; fill the pins
/// whenever connected and something may be missing.
#[cfg_attr(not(windows), allow(dead_code))]
fn keep_fresh(volume: Arc<Volume>, refresh_seconds: u64) {
    std::thread::spawn(move || {
        let link = volume.link();
        let mut was_up = link.is_up();
        let mut generation = link.generation();
        let mut last = Instant::now();
        let mut pins_due = true;
        let mut pins_failed = false;
        let mut failing = false;
        loop {
            let up = link.is_up();
            if up != was_up {
                if up {
                    eprintln!("connected to the server again");
                } else {
                    eprintln!("lost the server ({}); reconnecting, cached files stay readable", link.why());
                }
                was_up = up;
            }
            if up {
                let reconnected = link.generation() != generation;
                let due = refresh_seconds > 0 && last.elapsed() >= Duration::from_secs(refresh_seconds);
                if reconnected || due || volume.is_stale() {
                    generation = link.generation();
                    last = Instant::now();
                    match volume.refresh() {
                        Ok(found) => {
                            failing = false;
                            if found.added + found.changed + found.removed > 0 {
                                eprintln!(
                                    "refreshed: {} added, {} changed, {} removed",
                                    found.added, found.changed, found.removed
                                );
                                pins_due = true;
                            }
                        }
                        // Said once per run of failures; the stale mark brings the next try.
                        Err(error) if !failing => {
                            failing = true;
                            eprintln!("refresh failed: {error}");
                        }
                        Err(_) => {}
                    }
                    pins_due |= reconnected || pins_failed;
                }
                if pins_due && volume.fetcher().store().disk.is_some() {
                    pins_due = false;
                    let done = volume.fill_pins(|_| {});
                    if done.failed_blocks > 0 {
                        if !pins_failed {
                            eprintln!(
                                "{} blocks of pinned files could not be fetched; trying again at the next refresh",
                                done.failed_blocks
                            );
                        }
                    } else if done.files > 0 {
                        eprintln!("pinned folders are on disk ({} files)", done.files);
                    }
                    pins_failed = done.failed_blocks > 0;
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

#[cfg(windows)]
fn mount(volume: Arc<Volume>, args: &Args) -> Result<(), String> {
    use xs_mount::winfsp::{wait_for_stop, MountOptions, Mounted};
    let label: String = volume
        .label_text()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let options = MountOptions {
        mount_point: args.drive.clone(),
        prefix: (!args.disk).then(|| format!("\\xs\\{label}")),
        metadata_seconds: args.cache_seconds,
    };
    let mounted = Mounted::mount(volume.clone(), &options)?;
    eprintln!("mounted at {}; Ctrl+C unmounts", args.drive.as_deref().unwrap_or("the next free drive letter"));
    keep_fresh(volume, args.refresh_seconds);
    wait_for_stop();
    drop(mounted);
    Ok(())
}

#[cfg(not(windows))]
fn mount(_volume: Arc<Volume>, _args: &Args) -> Result<(), String> {
    Err("mounting needs Windows and WinFsp; --list shows what the drive would contain".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Result<Option<Args>, String> {
        parse(words.iter().map(|word| word.to_string()).collect())
    }

    #[test]
    fn options_parse() {
        let parsed =
            args(&["--cache-size", "50G", "--pin", "/PS2/", "--pin", "wii\\Games", "--read-ahead", "32", "raid:/r", "R:"])
                .unwrap()
                .unwrap();
        assert_eq!(parsed.cache_size, 50 << 30);
        assert_eq!(parsed.options.pins, [b"PS2".to_vec(), b"wii/Games".to_vec()]);
        assert_eq!(parsed.options.read_ahead, 32);
        assert_eq!((parsed.target.as_str(), parsed.drive.as_deref()), ("raid:/r", Some("R:")));
        assert!(args(&["--fill", "raid:/r"]).is_err(), "--fill without a pin");
        assert!(args(&["--list", "raid:/r", "R:"]).is_err(), "no drive when listing");
        assert!(args(&["--cache-size", "lots", "raid:/r"]).is_err());
        assert!(args(&["--help"]).unwrap().is_none());
    }

    #[test]
    fn sizes_and_cache_folders() {
        assert_eq!(parse_size("256m"), Some(256 << 20));
        assert_eq!(parse_size("2T"), Some(2 << 40));
        assert_eq!(parse_size("0"), Some(0));
        let a = default_cache_dir("raid:/mnt/raid6/roms");
        let b = default_cache_dir("raid:/mnt/raid6/other");
        assert_ne!(a, b);
        if let Some(a) = a {
            assert!(a.file_name().unwrap().to_string_lossy().starts_with("raid__mnt_raid6_roms-"), "{a:?}");
        }
    }
}
