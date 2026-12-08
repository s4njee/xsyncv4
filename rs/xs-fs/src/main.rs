//! `xs-fs`: talk to a mount server from a shell, and serve one.
//!
//! The client side builds everywhere, Windows included; `xs-fs serve` is Unix only.

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use xs_fs::proto::Kind;
use xs_fs::{Attrs, Client, Error};

const USAGE: &str = "\
usage: xs-fs [options] TARGET COMMAND [ARGS]
       xs-fs serve [--label NAME] [--workers N] ROOT

TARGET is HOST:ROOT, reached through ssh, or a local ROOT, served by a local server.
PATH arguments are relative to ROOT; leave them out for ROOT itself.

commands:
  ping [COUNT]                   round trips, with their times
  df                             the served filesystem's size and free space
  stat PATH                      one entry's attributes
  ls [PATH]                      a directory's entries
  tree [PATH]                    every entry below PATH, then a total
  cat PATH [OFFSET [LENGTH]]     a file's bytes, to standard output
  bench PATH [DEPTH [CHUNK]]     read PATH with DEPTH requests in flight (default 8)
                                 of CHUNK bytes (default 1M), and report the rate

options:
  -e COMMAND           the remote shell (default: $XSYNC_RSH, $RSYNC_RSH, then ssh)
  --server-cmd CMD     the server program and its first arguments; ROOT is appended
                       (default: xs-rs --serve-fs)
  -h, --help           this text";

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = if args.first().is_some_and(|arg| arg == "serve") {
        serve(&args[1..])
    } else {
        match run(args) {
            Ok(code) => code,
            Err(Failure::Usage(message)) => {
                eprintln!("xs-fs: {message}\n\n{USAGE}");
                1
            }
            Err(Failure::Call(error)) => {
                eprintln!("xs-fs: {error}");
                if matches!(error, Error::Remote { .. }) {
                    2
                } else {
                    12
                }
            }
            Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => 0,
            Err(Failure::Output(error)) => {
                eprintln!("xs-fs: {error}");
                12
            }
        }
    };
    std::process::exit(code);
}

enum Failure {
    Usage(String),
    Call(Error),
    Output(io::Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Call(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure::Output(error)
    }
}

fn usage<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Usage(message.into()))
}

fn text(arg: &OsString) -> String {
    arg.to_string_lossy().into_owned()
}

/// `HOST:ROOT` splits at the first colon, unless a slash comes before it (a local path
/// with a colon in it) or, on Windows, the host would be one letter (a drive).
fn split_target(target: &str) -> (Option<&str>, &str) {
    match target.split_once(':') {
        Some((host, root)) if !host.is_empty() && !host.contains('/') && !(cfg!(windows) && host.len() == 1) => {
            (Some(host), root)
        }
        _ => (None, target),
    }
}

/// Quote for a POSIX shell: the remote command passes through the login shell.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn server_command(rsh: Option<String>, server_cmd: &str, target: &str) -> Result<Command, Failure> {
    let words: Vec<&str> = server_cmd.split_whitespace().collect();
    if words.is_empty() {
        return usage("--server-cmd is empty");
    }
    let (host, root) = split_target(target);
    let root = if root.is_empty() { "." } else { root };
    match host {
        Some(host) => {
            let rsh = rsh
                .or_else(|| std::env::var("XSYNC_RSH").ok())
                .or_else(|| std::env::var("RSYNC_RSH").ok())
                .unwrap_or_else(|| "ssh".into());
            let rsh: Vec<&str> = rsh.split_whitespace().collect();
            if rsh.is_empty() {
                return usage("the remote shell command is empty");
            }
            let mut command = Command::new(rsh[0]);
            let remote = words.iter().map(|word| shell_quote(word)).chain([shell_quote(root)]).collect::<Vec<_>>().join(" ");
            command.args(&rsh[1..]).arg(host).arg(remote);
            Ok(command)
        }
        None => {
            let mut command = Command::new(words[0]);
            command.args(&words[1..]).arg(root);
            Ok(command)
        }
    }
}

fn run(args: Vec<OsString>) -> Result<i32, Failure> {
    let mut rsh = None;
    let mut server_cmd = "xs-rs --serve-fs".to_string();
    let mut rest = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let arg_text = text(arg);
        match arg_text.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            "-e" | "--rsh" => match iter.next() {
                Some(value) => rsh = Some(text(value)),
                None => return usage(format!("{arg_text} needs a command")),
            },
            "--server-cmd" => match iter.next() {
                Some(value) => server_cmd = text(value),
                None => return usage("--server-cmd needs a command"),
            },
            _ if arg_text.starts_with("--rsh=") => rsh = Some(arg_text["--rsh=".len()..].to_string()),
            _ if arg_text.starts_with("--server-cmd=") => server_cmd = arg_text["--server-cmd=".len()..].to_string(),
            _ if arg_text.starts_with('-') && rest.is_empty() => return usage(format!("unknown option {arg_text}")),
            _ => rest.push(arg.clone()),
        }
    }
    let [target, command, operands @ ..] = rest.as_slice() else {
        return usage("a target and a command are required");
    };
    let command_name = text(command);
    if !["ping", "df", "stat", "ls", "tree", "cat", "bench"].contains(&command_name.as_str()) {
        return usage(format!("unknown command {command_name}"));
    }
    let client = Client::spawn(server_command(rsh, &server_cmd, &text(target))?)?;
    let operand = |n: usize| operands.get(n).map(path_bytes);
    let number = |n: usize, default: u64| -> Result<u64, Failure> {
        match operands.get(n) {
            None => Ok(default),
            Some(arg) => parse_size(&text(arg)).ok_or_else(|| Failure::Usage(format!("not a number: {}", text(arg)))),
        }
    };
    let out = &mut io::stdout().lock();
    match command_name.as_str() {
        "ping" => {
            for _ in 0..number(0, 4)? {
                let took = client.ping()?;
                writeln!(out, "{:.3} ms", took.as_secs_f64() * 1000.0)?;
            }
        }
        "df" => {
            let space = client.statfs()?;
            let label = &client.server().label;
            writeln!(out, "{label}: {} total, {} free, {} available", size(space.total), size(space.free), size(space.avail))?;
        }
        "stat" => {
            let path = operand(0).unwrap_or_default();
            let attrs = client.stat(&path)?;
            write_stat(out, &path, &attrs)?;
        }
        "ls" => {
            for entry in client.read_dir(operand(0).unwrap_or_default())? {
                write_line(out, &entry.attrs, &entry.name)?;
            }
        }
        "tree" => {
            let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
            let mut result = Ok(());
            client.walk(operand(0).unwrap_or_default(), |page| {
                for entry in page {
                    match entry.attrs.kind {
                        Kind::File => files += 1,
                        Kind::Dir => dirs += 1,
                        Kind::Other => {}
                    }
                    bytes += entry.attrs.size;
                    if result.is_ok() {
                        result = write_line(out, &entry.attrs, &entry.name);
                    }
                }
            })?;
            result?;
            writeln!(out, "{files} files, {dirs} directories, {}", size(bytes))?;
        }
        "cat" => {
            let Some(path) = operand(0) else { return usage("cat needs a PATH") };
            let (handle, attrs) = client.open(&path)?;
            let mut offset = number(1, 0)?;
            let end = attrs.size.min(offset.saturating_add(number(2, u64::MAX)?));
            let chunk = client.server().max_read.min(1 << 20);
            while offset < end {
                let len = (end - offset).min(u64::from(chunk)) as u32;
                let data = client.read(handle, offset, len)?;
                if data.is_empty() {
                    break;
                }
                out.write_all(&data)?;
                offset += data.len() as u64;
            }
            out.flush()?;
            client.close(handle)?;
        }
        "bench" => {
            let Some(path) = operand(0) else { return usage("bench needs a PATH") };
            let depth = number(1, 8)?.clamp(1, 256) as usize;
            let chunk = number(2, 1 << 20)?.clamp(4096, u64::from(client.server().max_read)) as u32;
            let (bytes, took, latency) = bench(Arc::new(client), &path, depth, chunk)?;
            writeln!(
                out,
                "{:.1} MiB/s: {} in {:.2} s, depth {depth}, chunk {}, mean request {:.2} ms",
                bytes as f64 / 1048576.0 / took.as_secs_f64().max(1e-9),
                size(bytes),
                took.as_secs_f64(),
                size(u64::from(chunk)),
                latency.as_secs_f64() * 1000.0
            )?;
        }
        _ => unreachable!(),
    }
    Ok(0)
}

/// Read a whole file with `depth` threads, each taking the next chunk in turn. Returns
/// the bytes read, the time taken and the mean request time.
fn bench(client: Arc<Client>, path: &[u8], depth: usize, chunk: u32) -> Result<(u64, Duration, Duration), Failure> {
    let (handle, attrs) = client.open(path)?;
    let next = Arc::new(AtomicU64::new(0));
    let start = Instant::now();
    let workers: Vec<_> = (0..depth)
        .map(|_| {
            let client = client.clone();
            let next = next.clone();
            std::thread::spawn(move || -> Result<(u64, Duration, u64), Error> {
                let (mut bytes, mut waited, mut requests) = (0u64, Duration::ZERO, 0u64);
                loop {
                    let offset = next.fetch_add(u64::from(chunk), Ordering::Relaxed);
                    if offset >= attrs.size {
                        return Ok((bytes, waited, requests));
                    }
                    let asked = Instant::now();
                    bytes += client.read(handle, offset, chunk)?.len() as u64;
                    waited += asked.elapsed();
                    requests += 1;
                }
            })
        })
        .collect();
    let (mut bytes, mut waited, mut requests) = (0u64, Duration::ZERO, 0u64);
    for worker in workers {
        let (b, w, r) = worker.join().map_err(|_| Failure::Output(io::Error::other("a reader thread panicked")))??;
        bytes += b;
        waited += w;
        requests += r;
    }
    let took = start.elapsed();
    client.close(handle)?;
    if bytes != attrs.size {
        return Err(Failure::Output(io::Error::other(format!("read {bytes} bytes of {}", attrs.size))));
    }
    Ok((bytes, took, waited / requests.max(1) as u32))
}

fn path_bytes(arg: &OsString) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        arg.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        arg.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

/// A count with an optional K, M or G suffix (powers of 1024).
fn parse_size(text: &str) -> Option<u64> {
    let (digits, shift) = match text.chars().last()?.to_ascii_uppercase() {
        'K' => (&text[..text.len() - 1], 10),
        'M' => (&text[..text.len() - 1], 20),
        'G' => (&text[..text.len() - 1], 30),
        _ => (text, 0),
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A Unix time as `YYYY-MM-DD HH:MM:SS` UTC (Howard Hinnant's civil-from-days).
fn date(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn kind_char(kind: Kind) -> char {
    match kind {
        Kind::File => '-',
        Kind::Dir => 'd',
        Kind::Other => '?',
    }
}

fn write_line(out: &mut impl Write, attrs: &Attrs, name: &[u8]) -> io::Result<()> {
    writeln!(
        out,
        "{}{:04o} {:>14} {} {}",
        kind_char(attrs.kind),
        attrs.mode,
        attrs.size,
        date(attrs.mtime.secs),
        String::from_utf8_lossy(name)
    )
}

fn write_stat(out: &mut impl Write, path: &[u8], attrs: &Attrs) -> io::Result<()> {
    let shown = if path.is_empty() { ".".into() } else { String::from_utf8_lossy(path) };
    writeln!(out, "  path: {shown}")?;
    writeln!(out, "  kind: {:?}", attrs.kind)?;
    writeln!(out, "  size: {}", attrs.size)?;
    writeln!(out, "  mode: {:04o}", attrs.mode)?;
    writeln!(out, "    id: {}:{}", attrs.dev, attrs.ino)?;
    writeln!(out, "modify: {}.{:09}", date(attrs.mtime.secs), attrs.mtime.nanos)?;
    writeln!(out, "access: {}.{:09}", date(attrs.atime.secs), attrs.atime.nanos)?;
    writeln!(out, "change: {}.{:09}", date(attrs.ctime.secs), attrs.ctime.nanos)?;
    match attrs.btime {
        Some(btime) => writeln!(out, " birth: {}.{:09}", date(btime.secs), btime.nanos),
        None => writeln!(out, " birth: -"),
    }
}

#[cfg(unix)]
fn serve(args: &[OsString]) -> i32 {
    use std::io::{BufReader, BufWriter};
    use std::os::fd::AsFd;

    let mut options = xs_fs::server::ServeOptions::new("");
    let mut root = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match text(arg).as_str() {
            "--label" => options.label = iter.next().map(text),
            "--workers" => match iter.next().map(text).and_then(|n| n.parse().ok()) {
                Some(n) => options.workers = n,
                None => {
                    eprintln!("xs-fs: --workers needs a number");
                    return 1;
                }
            },
            _ if root.is_none() => root = Some(arg.clone()),
            other => {
                eprintln!("xs-fs: unexpected argument {other}");
                return 1;
            }
        }
    }
    let Some(root) = root else {
        eprintln!("xs-fs: serve needs a ROOT\n\n{USAGE}");
        return 1;
    };
    options.root = root.into();
    // Plain files over fds 0 and 1: std's stdout is line buffered, and frames are binary.
    let streams = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .and_then(|input| Ok((std::fs::File::from(input), std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?))));
    let result = streams.and_then(|(input, output)| {
        xs_fs::server::serve(BufReader::with_capacity(256 << 10, input), BufWriter::with_capacity(256 << 10, output), &options)
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            if !xs_fs::server::was_reported(&error) {
                eprintln!("xs-fs: {error}");
            }
            if error.kind() == io::ErrorKind::InvalidData {
                2
            } else {
                12
            }
        }
    }
}

#[cfg(not(unix))]
fn serve(_args: &[OsString]) -> i32 {
    eprintln!("xs-fs: serving is only supported on Unix");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_split_at_the_host() {
        assert_eq!(split_target("raid:/mnt/raid6/roms"), (Some("raid"), "/mnt/raid6/roms"));
        assert_eq!(split_target("user@raid:roms"), (Some("user@raid"), "roms"));
        assert_eq!(split_target("/srv/a:b"), (None, "/srv/a:b"));
        assert_eq!(split_target("roms"), (None, "roms"));
        assert_eq!(split_target(":x"), (None, ":x"));
    }

    #[test]
    fn remote_words_are_quoted_for_the_shell() {
        assert_eq!(shell_quote("it's here"), r"'it'\''s here'");
        let command = server_command(Some("ssh -p 2222".into()), "xs-rs --serve-fs", "raid:/a b").ok().unwrap();
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(command.get_program(), "ssh");
        assert_eq!(args, ["-p", "2222", "raid", "'xs-rs' '--serve-fs' '/a b'"]);
    }

    #[test]
    fn sizes_and_dates_read_and_print() {
        assert_eq!(parse_size("4"), Some(4));
        assert_eq!(parse_size("64k"), Some(64 << 10));
        assert_eq!(parse_size("1M"), Some(1 << 20));
        assert_eq!(parse_size("x"), None);
        assert_eq!(size(512), "512 B");
        assert_eq!(size(5 << 40), "5.0 TiB");
        assert_eq!(date(0), "1970-01-01 00:00:00");
        assert_eq!(date(1_765_065_600), "2025-12-07 00:00:00");
        assert_eq!(date(-1), "1969-12-31 23:59:59");
    }
}
