//! `xs-mount`: mount a tree served over ssh as a read-only Windows drive.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use xs_mount::config::{self, Config, Value};
use xs_mount::diagnose::{self, Outcome};
use xs_mount::names::display;
use xs_mount::settings::{is_drive_letter, name_for, MountSpec};
use xs_mount::tree::{Rename, ROOT};
use xs_mount::volume::PinProgress;
use xs_mount::{app, login, Volume};

const USAGE: &str = "\
usage: xs-mount [options] [NAME | HOST:ROOT] [DRIVE]
       xs-mount --list [options] NAME | HOST:ROOT
       xs-mount --fill [options] NAME | HOST:ROOT
       xs-mount --diagnose [options] [NAME | HOST:ROOT]
       xs-mount --start-at-login on|off

Mount ROOT on HOST, read-only, at DRIVE (such as R:), or at the next free drive letter.
The host runs `xs-rs --serve-fs ROOT` through ssh, which must log in without a password
(a key). A lost connection is made again; with the server away the drive still mounts
from the last tree seen, serving what is cached. Ctrl+C unmounts.

With no HOST:ROOT, every mount in the settings file is made; NAME, or the DRIVE a mount
is given there, picks one. The settings file holds the same settings as the options
below, which override it. xs-mount-tray.exe makes the same mounts from the notification
area.

modes:
  --list               print the tree as Windows will show it, then exit; names that
                       had to change are listed at the end (works on any system)
  --fill               fetch the pinned folders into the disk cache, then exit
                       (works on any system)
  --diagnose           check ssh, WinFsp, the settings, each server and each cache,
                       and measure the connection
  --start-at-login on|off
                       start xs-mount-tray.exe when this user logs in, or stop

settings:
  --config FILE        the settings file (default: %APPDATA%\\xs-mount\\config.toml, or
                       ~/.config/xs-mount/config.toml)
  --log FILE           where a mount logs (default: %LOCALAPPDATA%\\xs-mount\\xs-mount.log,
                       or ~/.local/state/xs-mount/xs-mount.log)

cache:
  --cache-dir DIR      where caches go, a folder per HOST:ROOT (default:
                       %LOCALAPPDATA%\\xs-mount\\cache, or ~/.cache/xs-mount)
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

#[derive(Debug, PartialEq)]
enum Mode {
    Mount,
    List,
    Fill,
    Diagnose,
    StartAtLogin(bool),
}

struct Args {
    mode: Mode,
    config: Option<PathBuf>,
    #[cfg_attr(not(windows), allow(dead_code))]
    log: Option<PathBuf>,
    /// Settings given as options, by their settings-file keys, in order.
    overrides: Vec<(String, Value)>,
    positional: Vec<String>,
}

fn parse(args: Vec<String>) -> Result<Option<Args>, String> {
    let mut parsed = Args { mode: Mode::Mount, config: None, log: None, overrides: Vec::new(), positional: Vec::new() };
    let mut iter = args.into_iter();
    let value = |name: &str, iter: &mut std::vec::IntoIter<String>| iter.next().ok_or(format!("{name} needs a value"));
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--list" => parsed.mode = Mode::List,
            "--fill" => parsed.mode = Mode::Fill,
            "--diagnose" => parsed.mode = Mode::Diagnose,
            "--start-at-login" => {
                parsed.mode = match value(&arg, &mut iter)?.as_str() {
                    "on" => Mode::StartAtLogin(true),
                    "off" => Mode::StartAtLogin(false),
                    other => return Err(format!("--start-at-login takes on or off, not {other}")),
                }
            }
            "--config" => parsed.config = Some(value(&arg, &mut iter)?.into()),
            "--log" => parsed.log = Some(value(&arg, &mut iter)?.into()),
            "--hide-dot-files" | "--disk" => parsed.overrides.push((arg[2..].to_string(), Value::Bool(true))),
            "-e" | "--rsh" => parsed.overrides.push(("rsh".into(), Value::Text(value(&arg, &mut iter)?))),
            "--server-cmd" | "--cache-dir" | "--pin" | "--cache-seconds" | "--refresh-seconds" | "--timeout" | "--read-ahead"
            | "--cache-size" | "--memory-cache" => {
                let text = value(&arg, &mut iter)?;
                parsed.overrides.push((arg[2..].to_string(), Value::Text(text)));
            }
            _ if arg.starts_with('-') && arg.len() > 1 => return Err(format!("unknown option {arg}")),
            _ => parsed.positional.push(arg),
        }
    }
    if parsed.positional.len() > 2 || (parsed.positional.len() == 2 && parsed.mode != Mode::Mount) {
        return Err("too many arguments".into());
    }
    if matches!(parsed.mode, Mode::StartAtLogin(_)) && !parsed.positional.is_empty() {
        return Err("--start-at-login takes no mount".into());
    }
    Ok(Some(parsed))
}

fn is_target(word: &str) -> bool {
    word.contains(':') && !is_drive_letter(word)
}

/// The settings file's path, and the file if there is one.
fn load_config(args: &Args) -> Result<(Option<PathBuf>, Option<Config>), String> {
    let path = args.config.clone().or_else(config::default_path);
    let config = match &path {
        Some(path) => Config::load(path)?,
        None => None,
    };
    if args.config.is_some() && config.is_none() {
        return Err(format!("no settings file at {}", path.unwrap_or_default().display()));
    }
    Ok((path, config))
}

/// The mounts the arguments ask for, with the options applied over the file's settings.
fn choose(args: &Args, path: Option<&Path>, config: Option<&Config>) -> Result<Vec<MountSpec>, String> {
    let (word, drive) = match args.positional.as_slice() {
        [] => (None, None),
        [one] => (Some(one.as_str()), None),
        [a, b] if is_drive_letter(a) && !is_drive_letter(b) => (Some(b.as_str()), Some(a.clone())),
        [a, b] => (Some(a.as_str()), Some(b.clone())),
        _ => unreachable!("checked by parse"),
    };
    let file = match path {
        Some(path) => path.display().to_string(),
        None => "the settings file".into(),
    };
    let mut specs = match (word, config) {
        (Some(target), _) if is_target(target) => {
            let mut spec = config.map(|config| config.base.clone()).unwrap_or_default();
            spec.target = target.to_string();
            spec.name = name_for(target);
            vec![spec]
        }
        (Some(word), Some(config)) => match config.find(word) {
            Some(spec) => vec![spec.clone()],
            None if config.mounts.is_empty() => return Err(format!("no mount named {word}: {file} has none")),
            None => return Err(format!("no mount named {word} in {file} (it has: {})", config.names())),
        },
        (Some(word), None) => return Err(format!("{word} is not HOST:ROOT, and there is no settings file at {file}")),
        (None, Some(config)) if !config.mounts.is_empty() => config.mounts.clone(),
        (None, _) if args.mode == Mode::Diagnose => Vec::new(),
        (None, _) => return Err(format!("give HOST:ROOT, or add a [[mount]] to {file}")),
    };
    for spec in &mut specs {
        for (key, value) in &args.overrides {
            spec.apply(key, value).map_err(|error| format!("--{error}"))?;
        }
    }
    if let Some(drive) = drive {
        match specs.as_mut_slice() {
            [spec] => spec.apply("drive", &Value::Text(drive))?,
            _ => return Err("a DRIVE goes with one mount".into()),
        }
    }
    if matches!(args.mode, Mode::List | Mode::Fill) && specs.len() > 1 {
        let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        return Err(format!("name one mount: {}", names.join(", ")));
    }
    if args.mode == Mode::Fill && specs.iter().any(|spec| spec.options.pins.is_empty()) {
        return Err("--fill needs pins: --pin PATH, or pins = [...] in the settings file".into());
    }
    Ok(specs)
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
    let result = match args.mode {
        Mode::StartAtLogin(on) => start_at_login(on),
        Mode::Diagnose => return diagnose_all(&args),
        _ => load_config(&args)
            .and_then(|(path, config)| choose(&args, path.as_deref(), config.as_ref()))
            .and_then(|specs| run(&args, specs)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xs-mount: {message}");
            ExitCode::from(12)
        }
    }
}

fn start_at_login(on: bool) -> Result<(), String> {
    login::set(on)?;
    match login::registered() {
        Some(command) => println!("starts at login: {command}"),
        None => println!("does not start at login"),
    }
    Ok(())
}

fn diagnose_all(args: &Args) -> ExitCode {
    let mut failed = false;
    let mut print = |check: diagnose::Check| {
        failed |= check.outcome == Outcome::Fail;
        println!("{check}");
    };
    let path = args.config.clone().or_else(config::default_path);
    let loaded = match &path {
        Some(path) => Config::load(path),
        None => Ok(None),
    };
    diagnose::system(path.as_deref(), &loaded, &mut print);
    // A broken settings file is reported above; the mounts named on the command line are
    // still checked.
    let config = loaded.as_ref().ok().and_then(Option::as_ref);
    match choose(args, path.as_deref(), config) {
        Ok(specs) => {
            for spec in specs {
                let drive = spec.drive.as_deref().map(|drive| format!(" at {drive}")).unwrap_or_default();
                println!("\n{}: {}{drive}", spec.name, spec.target);
                diagnose::mount(&spec, &mut print);
            }
        }
        Err(_) if loaded.is_err() => {}
        Err(error) => print(diagnose::Check { outcome: Outcome::Fail, name: "mount", detail: error }),
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn run(args: &Args, specs: Vec<MountSpec>) -> Result<(), String> {
    match args.mode {
        Mode::List => {
            let mut spec = specs.into_iter().next().expect("one mount");
            spec.cache_size = 0;
            list(&app::open_volume(&spec, false)?)
        }
        Mode::Fill => {
            let spec = specs.into_iter().next().expect("one mount");
            let volume = app::open_volume(&spec, false)?;
            let done = volume.fill_pins(progress_printer());
            eprintln!();
            if done.failed_blocks > 0 {
                Err(format!("{} blocks could not be fetched", done.failed_blocks))
            } else {
                Ok(())
            }
        }
        Mode::Mount => mount(args, specs),
        Mode::Diagnose | Mode::StartAtLogin(_) => unreachable!("handled in main"),
    }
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

#[cfg(windows)]
fn mount(args: &Args, specs: Vec<MountSpec>) -> Result<(), String> {
    use xs_mount::log;
    let log_path = args.log.clone().or_else(log::default_path);
    if let Err(error) = log::init(log_path.clone(), true) {
        eprintln!("xs-mount: cannot log to {}: {error}", log_path.unwrap_or_default().display());
        let _ = log::init(None, true);
    }
    let mounter = xs_mount::winfsp::mounter();
    let running: Vec<app::Running> = specs.into_iter().map(|spec| app::Running::start(spec, mounter.clone(), false)).collect();
    let started = running.iter().filter(|mount| mount.wait_started() == app::Phase::Mounted).count();
    if started == 0 {
        return Err("nothing was mounted".into());
    }
    eprintln!("Ctrl+C unmounts");
    xs_mount::winfsp::wait_for_stop();
    for mount in &running {
        mount.stop();
    }
    Ok(())
}

#[cfg(not(windows))]
fn mount(_args: &Args, _specs: Vec<MountSpec>) -> Result<(), String> {
    Err("mounting needs Windows and WinFsp; --list shows what the drive would contain".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Result<Option<Args>, String> {
        parse(words.iter().map(|word| word.to_string()).collect())
    }

    /// The mounts asked for, with this settings file or none.
    fn specs_with(config: Option<&Config>, words: &[&str]) -> Result<Vec<MountSpec>, String> {
        choose(&args(words)?.unwrap(), Some(Path::new("config.toml")), config)
    }

    #[test]
    fn options_parse() {
        let one = |words: &[&str]| specs_with(None, words).map(|specs| specs.into_iter().next().unwrap());
        let spec = one(&["--cache-size", "50G", "--pin", "/PS2/", "--pin", "wii\\Games", "--read-ahead", "32", "raid:/r", "R:"])
            .unwrap();
        assert_eq!(spec.cache_size, 50 << 30);
        assert_eq!(spec.options.pins, [b"PS2".to_vec(), b"wii/Games".to_vec()]);
        assert_eq!(spec.options.read_ahead, 32);
        assert_eq!((spec.target.as_str(), spec.drive.as_deref(), spec.name.as_str()), ("raid:/r", Some("R:"), "r"));
        assert_eq!(one(&["r:", "raid:/r"]).unwrap().drive.as_deref(), Some("R:"), "the drive may come first");
        assert!(one(&["--fill", "raid:/r"]).is_err(), "--fill without a pin");
        assert!(args(&["--list", "raid:/r", "R:"]).is_err(), "no drive when listing");
        assert!(one(&["--cache-size", "lots", "raid:/r"]).is_err());
        assert!(one(&["roms"]).unwrap_err().contains("no settings file"));
        assert!(one(&[]).unwrap_err().contains("give HOST:ROOT"));
        assert!(specs_with(None, &["--diagnose"]).unwrap().is_empty());
        assert!(args(&["--start-at-login", "maybe"]).is_err());
        assert!(args(&["--help"]).unwrap().is_none());
        let missing = args(&["--config", "/nonexistent/xs-mount.toml", "raid:/r"]).unwrap().unwrap();
        assert!(load_config(&missing).is_err(), "a settings file named must exist");
    }

    #[test]
    fn mounts_come_from_the_settings_file() {
        let config = Config::parse(
            "cache-size = \"5G\"\nrsh = \"ssh -p 2222\"\n[[mount]]\ntarget = \"raid:/mnt/raid6/roms\"\ndrive = \"R:\"\npins = [\"PS2\"]\n\
             [[mount]]\nname = \"music\"\ntarget = \"nas:/srv/music\"\n",
            Path::new("config.toml"),
        )
        .unwrap();
        let specs = |words: &[&str]| specs_with(Some(&config), words);
        let all = specs(&[]).unwrap();
        assert_eq!(all.iter().map(|spec| spec.name.as_str()).collect::<Vec<_>>(), ["roms", "music"]);
        let roms = &specs(&["--cache-size", "9G", "R:"]).unwrap()[0];
        assert_eq!((roms.name.as_str(), roms.cache_size, roms.rsh.as_deref()), ("roms", 9 << 30, Some("ssh -p 2222")));
        assert_eq!(specs(&["music", "M:"]).unwrap()[0].drive.as_deref(), Some("M:"));
        let other = &specs(&["other:/x"]).unwrap()[0];
        assert_eq!((other.cache_size, other.rsh.as_deref()), (5 << 30, Some("ssh -p 2222")), "the file's settings apply");
        assert!(specs(&["games"]).unwrap_err().contains("it has: roms, music"));
        assert!(specs(&["--list"]).unwrap_err().contains("name one mount"));
        assert!(specs(&["--fill", "music"]).unwrap_err().contains("--fill needs pins"));
        assert_eq!(specs(&["--fill", "roms"]).unwrap()[0].options.pins, [b"PS2".to_vec()]);
        assert!(specs(&["S:"]).is_err(), "no mount uses S:");
        assert!(specs(&["--cache-size", "lots"]).unwrap_err().starts_with("--cache-size"));
    }
}
