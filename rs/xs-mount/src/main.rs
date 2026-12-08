//! `xs-mount`: mount a tree served over ssh as a read-only Windows drive.

use std::process::ExitCode;

use xs_fs::Client;
use xs_mount::names::display;
use xs_mount::tree::{Rename, ROOT};
use xs_mount::{Options, Volume};

const USAGE: &str = "\
usage: xs-mount [options] HOST:ROOT [DRIVE]
       xs-mount --list [options] HOST:ROOT

Mount ROOT on HOST, read-only, at DRIVE (such as R:), or at the next free drive letter.
The host runs `xs-rs --serve-fs ROOT` through ssh. Ctrl+C unmounts.

options:
  --list               print the tree as Windows will show it, then exit; names that
                       had to change are listed at the end (works on any system)
  -e COMMAND           the remote shell (default: $XSYNC_RSH, $RSYNC_RSH, then ssh)
  --server-cmd CMD     the server program and its first arguments; ROOT is appended
                       (default: xs-rs --serve-fs)
  --hide-dot-files     mark names starting with a dot hidden
  --disk               mount as a local disk instead of a network drive
  --cache-seconds N    how long Windows may cache file information (default 60)
  -h, --help           this text";

struct Args {
    list: bool,
    rsh: Option<String>,
    server_cmd: String,
    target: String,
    drive: Option<String>,
    options: Options,
    disk: bool,
    cache_seconds: u32,
}

fn parse(args: Vec<String>) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        list: false,
        rsh: None,
        server_cmd: xs_fs::target::DEFAULT_SERVER.to_string(),
        target: String::new(),
        drive: None,
        options: Options::default(),
        disk: false,
        cache_seconds: 60,
    };
    let mut positional = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--list" => parsed.list = true,
            "--hide-dot-files" => parsed.options.hide_dot_files = true,
            "--disk" => parsed.disk = true,
            "-e" | "--rsh" => parsed.rsh = Some(iter.next().ok_or(format!("{arg} needs a command"))?),
            "--server-cmd" => parsed.server_cmd = iter.next().ok_or("--server-cmd needs a command")?,
            "--cache-seconds" => {
                parsed.cache_seconds = iter.next().and_then(|n| n.parse().ok()).ok_or("--cache-seconds needs a number")?
            }
            _ if arg.starts_with('-') && arg.len() > 1 => return Err(format!("unknown option {arg}")),
            _ => positional.push(arg),
        }
    }
    match positional.as_slice() {
        [target] => parsed.target = target.clone(),
        [target, drive] if !parsed.list => {
            parsed.target = target.clone();
            parsed.drive = Some(drive.clone());
        }
        _ => return Err("expected HOST:ROOT and an optional DRIVE".into()),
    }
    Ok(Some(parsed))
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

fn run(args: Args) -> Result<(), String> {
    let command = xs_fs::target::server_command(args.rsh.as_deref(), &args.server_cmd, &args.target)?;
    let client = Client::spawn(command).map_err(|error| error.to_string())?;
    let volume = Volume::load(client, args.options.clone()).map_err(|error| format!("reading the tree: {error}"))?;
    let tree = volume.tree();
    let (mut files, mut dirs) = (0usize, 0usize);
    for id in 1..tree.len() {
        if tree.node(id).is_dir() {
            dirs += 1;
        } else {
            files += 1;
        }
    }
    eprintln!("{}: {files} files, {dirs} directories, {} names changed for Windows", args.target, tree.renamed().len());
    if args.list {
        return list(&volume);
    }
    mount(volume, &args)
}

fn list(volume: &Volume) -> Result<(), String> {
    use std::io::Write;
    let tree = volume.tree();
    let mut out = std::io::stdout().lock();
    let mut stack = vec![ROOT];
    let result = (|| -> std::io::Result<()> {
        while let Some(dir) = stack.pop() {
            for &id in tree.children(dir) {
                let info = volume.info(id);
                writeln!(out, "{:>14} {}", info.file_size, tree.windows_path(id))?;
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
fn mount(volume: Volume, args: &Args) -> Result<(), String> {
    use xs_mount::winfsp::{wait_for_stop, MountOptions, Mounted};
    let label: String = volume
        .client()
        .server()
        .label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let options = MountOptions {
        mount_point: args.drive.clone(),
        prefix: (!args.disk).then(|| format!("\\xs\\{label}")),
        metadata_seconds: args.cache_seconds,
    };
    let mounted = Mounted::mount(volume, &options)?;
    eprintln!("mounted at {}; Ctrl+C unmounts", args.drive.as_deref().unwrap_or("the next free drive letter"));
    wait_for_stop();
    drop(mounted);
    Ok(())
}

#[cfg(not(windows))]
fn mount(_volume: Volume, _args: &Args) -> Result<(), String> {
    Err("mounting needs Windows and WinFsp; --list shows what the drive would contain".into())
}
