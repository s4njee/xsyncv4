//! `xs-mount --diagnose`: check each thing a mount depends on, in the order a mount meets
//! them, and say what is wrong in words that point at the fix. The server checks also
//! measure the connection: round trip, how long the tree takes, and read throughput.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::app::connector;
use crate::config::Config;
use crate::settings::{count, format_size, MountSpec};
use xs_fs::Client;

use crate::{log, login, Options, Volume};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Warn,
    Fail,
    /// Not checked, or nothing to check.
    Skip,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub outcome: Outcome,
    pub name: &'static str,
    pub detail: String,
}

impl Check {
    fn new(outcome: Outcome, name: &'static str, detail: impl Into<String>) -> Check {
        Check { outcome, name, detail: detail.into() }
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let word = match self.outcome {
            Outcome::Ok => "ok",
            Outcome::Warn => "WARN",
            Outcome::Fail => "FAIL",
            Outcome::Skip => "-",
        };
        let detail = self.detail.replace('\n', &format!("\n{:21}", ""));
        write!(f, "  {word:<5} {:<13} {detail}", self.name)
    }
}

/// How much of the largest file the throughput check reads.
const BENCH_BYTES: u64 = 256 << 20;

fn age(time: SystemTime) -> String {
    let seconds = SystemTime::now().duration_since(time).unwrap_or_default().as_secs();
    match seconds {
        0..120 => format!("{seconds} s ago"),
        120..7200 => format!("{} minutes ago", seconds / 60),
        7200..172_800 => format!("{} hours ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

/// The remote shell's program, as a connection would run it.
fn rsh_program(rsh: Option<&str>) -> String {
    rsh.map(str::to_owned)
        .or_else(|| std::env::var("XSYNC_RSH").ok())
        .or_else(|| std::env::var("RSYNC_RSH").ok())
        .unwrap_or_else(|| "ssh".into())
        .split_whitespace()
        .next()
        .unwrap_or("ssh")
        .to_string()
}

/// Where `program` would be found: itself if it is a path, else on PATH.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let candidates: Vec<String> = if cfg!(windows) && !program.to_ascii_lowercase().ends_with(".exe") {
        vec![format!("{program}.exe"), program.to_string()]
    } else {
        vec![program.to_string()]
    };
    if program.contains('/') || program.contains('\\') {
        return candidates.iter().map(PathBuf::from).find(|path| path.is_file());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).flat_map(|dir| candidates.iter().map(move |name| dir.join(name))).find(|path| path.is_file())
}

fn ssh_keys() -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let Some(home) = home else { return Vec::new() };
    let dir = PathBuf::from(home).join(".ssh");
    ["id_ed25519", "id_ecdsa", "id_rsa", "id_ed25519_sk", "id_ecdsa_sk"]
        .iter()
        .map(|name| dir.join(name))
        .filter(|key| key.is_file())
        .collect()
}

/// The checks that do not depend on a mount.
pub fn system(config_path: Option<&Path>, config: &Result<Option<Config>, String>, each: &mut dyn FnMut(Check)) {
    let exe = std::env::current_exe().map(|exe| exe.display().to_string()).unwrap_or_default();
    each(Check::new(Outcome::Ok, "xs-mount", format!("{} ({exe})", env!("CARGO_PKG_VERSION"))));
    each(match (config_path, config) {
        (_, Err(error)) => Check::new(Outcome::Fail, "settings", error.clone()),
        (_, Ok(Some(config))) if config.mounts.is_empty() => {
            Check::new(Outcome::Warn, "settings", format!("{}: no [[mount]] yet", config.path.display()))
        }
        (_, Ok(Some(config))) => Check::new(
            Outcome::Ok,
            "settings",
            format!(
                "{}: {} mount{} ({})",
                config.path.display(),
                config.mounts.len(),
                if config.mounts.len() == 1 { "" } else { "s" },
                config.names()
            ),
        ),
        (Some(path), Ok(None)) => Check::new(Outcome::Skip, "settings", format!("no file at {}", path.display())),
        (None, Ok(None)) => Check::new(Outcome::Skip, "settings", "no settings folder on this system"),
    });
    each(winfsp());

    let rsh = match config {
        Ok(Some(config)) => config.base.rsh.clone(),
        _ => None,
    };
    let program = rsh_program(rsh.as_deref());
    match find_program(&program) {
        None => {
            let hint = if cfg!(windows) && program == "ssh" {
                "; add the OpenSSH client in Settings > System > Optional features"
            } else {
                ""
            };
            each(Check::new(Outcome::Fail, "ssh", format!("{program} was not found on PATH{hint}")));
        }
        Some(path) => {
            let version = std::process::Command::new(&path)
                .arg("-V")
                .output()
                .ok()
                .map(|out| {
                    String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr }).trim().to_string()
                })
                .filter(|text| !text.is_empty() && xs_fs::client::is_ssh(&program));
            let detail = match version {
                Some(version) => format!("{} ({version})", path.display()),
                None => path.display().to_string(),
            };
            each(Check::new(Outcome::Ok, "ssh", detail));
            if xs_fs::client::is_ssh(&program) && !rsh.as_deref().is_some_and(|rsh| rsh.contains("-i")) {
                let keys = ssh_keys();
                each(if keys.is_empty() {
                    Check::new(
                        Outcome::Warn,
                        "ssh key",
                        "none in ~/.ssh; mounts log in with a key (ssh-keygen, then add the .pub to the host's authorized_keys)",
                    )
                } else {
                    let names: Vec<String> = keys.iter().map(|key| key.display().to_string()).collect();
                    Check::new(Outcome::Ok, "ssh key", names.join(", "))
                });
            }
        }
    }

    if cfg!(windows) {
        each(match login::registered() {
            Some(command) => Check::new(Outcome::Ok, "at login", format!("starts {command}")),
            None => Check::new(Outcome::Skip, "at login", "does not start at login (xs-mount --start-at-login on)"),
        });
    }

    if let Some(path) = log::default_path() {
        let size = std::fs::metadata(&path).map(|m| m.len()).ok();
        let problems = log::recent_problems(&path, 5);
        let mut detail = match size {
            Some(size) => format!("{} ({:.1} MiB)", path.display(), size as f64 / f64::from(1u32 << 20)),
            None => format!("{} (nothing logged yet)", path.display()),
        };
        if !problems.is_empty() {
            detail += &format!("; the last {} problems:\n{}", problems.len(), problems.join("\n"));
        }
        each(Check::new(if problems.is_empty() { Outcome::Ok } else { Outcome::Warn }, "log", detail));
    }
}

fn winfsp() -> Check {
    #[cfg(windows)]
    {
        match crate::winfsp::check() {
            Ok(detail) => Check::new(Outcome::Ok, "WinFsp", detail),
            Err(error) => Check::new(Outcome::Fail, "WinFsp", error),
        }
    }
    #[cfg(not(windows))]
    {
        Check::new(Outcome::Skip, "WinFsp", "not used on this system")
    }
}

/// The checks of one mount: the server, the tree, throughput, the cache and the pins.
pub fn mount(spec: &MountSpec, each: &mut dyn FnMut(Check)) {
    let started = Instant::now();
    let client = match connector(spec)() {
        Ok(client) => {
            each(Check::new(Outcome::Ok, "connect", format!("{:.2} s", started.elapsed().as_secs_f64())));
            Some(client)
        }
        Err(error) => {
            each(Check::new(Outcome::Fail, "connect", error.to_string()));
            None
        }
    };
    if let Some(client) = client {
        server(spec, client, each);
    }
    cache(spec, each);
}

/// The server checks: what it is, the tree, the connection's speed, and the pins.
fn server(spec: &MountSpec, client: Client, each: &mut dyn FnMut(Check)) {
    let hello = client.server().clone();
    each(Check::new(
        Outcome::Ok,
        "server",
        format!("protocol {}, label {:?}, reads up to {} KiB", hello.version, hello.label, hello.max_read >> 10),
    ));
    let started = Instant::now();
    let options = Options { read_ahead: 0, disk_cache: None, ..Options::default() };
    // A link that does not reconnect: diagnostics report what they find.
    let volume = match Volume::load(client, options) {
        Ok(volume) => volume,
        Err(error) => {
            each(Check::new(Outcome::Fail, "tree", error.to_string()));
            return;
        }
    };
    let tree = volume.tree();
    let dirs = (1..tree.len()).filter(|&id| tree.node(id).is_dir()).count();
    let bytes: u64 = (1..tree.len()).map(|id| tree.node(id)).filter(|node| !node.is_dir()).map(|node| node.attrs.size).sum();
    each(Check::new(
        Outcome::Ok,
        "tree",
        format!(
            "{}, {}, {} in {:.1} s; {} changed for Windows (--list shows them)",
            count(tree.len() - 1 - dirs, "file"),
            count(dirs, "folder"),
            format_size(bytes),
            started.elapsed().as_secs_f64(),
            count(tree.renamed().len(), "name")
        ),
    ));
    let Some((client, _)) = volume.link().now() else {
        each(Check::new(Outcome::Fail, "connection", format!("lost: {}", volume.link().why())));
        return;
    };

    let mut times: Vec<Duration> = (0..20).filter_map(|_| client.ping().ok()).collect();
    times.sort();
    each(match times.get(times.len() / 2) {
        Some(median) => {
            Check::new(Outcome::Ok, "round trip", format!("{:.2} ms (median of {})", median.as_secs_f64() * 1000.0, times.len()))
        }
        None => Check::new(Outcome::Fail, "round trip", "the server did not answer pings"),
    });
    each(match client.statfs() {
        Ok(space) => {
            Check::new(Outcome::Ok, "server space", format!("{} free of {}", format_size(space.avail), format_size(space.total)))
        }
        Err(error) => Check::new(Outcome::Warn, "server space", error.to_string()),
    });

    let largest = (1..tree.len()).map(|id| tree.node(id)).filter(|node| !node.is_dir()).max_by_key(|node| node.attrs.size);
    match largest {
        Some(node) if node.attrs.size > 0 => {
            let chunk = hello.max_read.min(1 << 20);
            let path = String::from_utf8_lossy(&node.server_path).to_string();
            each(match xs_fs::bench::read_file(&client, &node.server_path, 8, chunk, BENCH_BYTES) {
                Ok(done) => Check::new(
                    Outcome::Ok,
                    "throughput",
                    format!(
                        "{:.1} MiB/s reading {:.0} MiB of {path}, 8 requests in flight, {:.1} ms each",
                        done.mib_per_second(),
                        done.bytes as f64 / f64::from(1u32 << 20),
                        done.mean_request.as_secs_f64() * 1000.0
                    ),
                ),
                Err(error) => Check::new(Outcome::Fail, "throughput", format!("reading {path}: {error}")),
            });
        }
        _ => each(Check::new(Outcome::Skip, "throughput", "no file to read")),
    }

    for pin in &spec.options.pins {
        let text = String::from_utf8_lossy(pin);
        let inside = |path: &[u8]| {
            pin.is_empty() || path == pin.as_slice() || (path.starts_with(pin) && path.get(pin.len()) == Some(&b'/'))
        };
        let files: Vec<u64> = (1..tree.len())
            .map(|id| tree.node(id))
            .filter(|n| !n.is_dir() && inside(&n.server_path))
            .map(|n| n.attrs.size)
            .collect();
        let total: u64 = files.iter().sum();
        each(if files.is_empty() {
            Check::new(Outcome::Warn, "pin", format!("{text}: nothing on the server here"))
        } else if total > spec.cache_size {
            Check::new(
                Outcome::Warn,
                "pin",
                format!(
                    "{text}: {}, {}: more than the cache's {} limit",
                    count(files.len(), "file"),
                    format_size(total),
                    format_size(spec.cache_size)
                ),
            )
        } else {
            Check::new(Outcome::Ok, "pin", format!("{text}: {}, {}", count(files.len(), "file"), format_size(total)))
        });
    }
    client.shutdown();
}

fn cache(spec: &MountSpec, each: &mut dyn FnMut(Check)) {
    let Some(dir) = spec.cache_dir() else {
        each(Check::new(Outcome::Skip, "cache", "no disk cache (cache-size is 0)"));
        return;
    };
    let mut used = 0u64;
    if let Ok(files) = std::fs::read_dir(&dir) {
        for file in
            files.flatten().filter(|file| file.file_type().is_ok_and(|kind| kind.is_dir()) && file.file_name().len() == 16)
        {
            for block in std::fs::read_dir(file.path()).into_iter().flatten().flatten() {
                used += block.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    let probe = dir.join(format!("diagnose-{}.tmp", std::process::id()));
    let writable = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&probe, b"xs-mount"))
        .and_then(|()| std::fs::read(&probe))
        .and_then(|data| if data == b"xs-mount" { Ok(()) } else { Err(std::io::Error::other("read back wrong")) });
    let _ = std::fs::remove_file(&probe);
    let mut detail = format!("{}: {} of {} used", dir.display(), format_size(used), format_size(spec.cache_size));
    let mut outcome = Outcome::Ok;
    if let Err(error) = writable {
        detail += &format!("; cannot write there: {error}");
        outcome = Outcome::Fail;
    }
    #[cfg(windows)]
    if let Some((available, _)) = crate::win::disk_space(&dir) {
        detail += &format!("; {} free on its drive", format_size(available));
        if outcome == Outcome::Ok && available < spec.cache_size.saturating_sub(used) {
            detail += ", less than the cache may grow to";
            outcome = Outcome::Warn;
        }
    }
    each(Check::new(outcome, "cache", detail));

    let saved = dir.join("tree");
    each(match std::fs::metadata(&saved) {
        Ok(meta) => Check::new(
            Outcome::Ok,
            "saved tree",
            format!(
                "{:.1} MB, from {}; the drive can mount from it with the server away",
                meta.len() as f64 / 1e6,
                meta.modified().map(age).unwrap_or_else(|_| "an unknown time".into())
            ),
        ),
        Err(_) => Check::new(Outcome::Skip, "saved tree", "none yet; each mount saves one, to start from with the server away"),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_line_up() {
        let check = Check::new(Outcome::Fail, "connect", "ssh could not log in\nPermission denied");
        assert_eq!(check.to_string(), format!("  FAIL  connect       ssh could not log in\n{:21}Permission denied", ""));
        assert_eq!(Check::new(Outcome::Skip, "pin", "x").to_string(), "  -     pin           x");
    }

    #[test]
    fn programs_are_found_on_the_path() {
        assert!(find_program("sh").is_some() || cfg!(windows));
        assert!(find_program("no-such-program-xs").is_none());
        assert_eq!(rsh_program(Some("ssh -p 2222")), "ssh");
    }
}
