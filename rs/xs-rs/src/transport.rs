//! Which key exchange and cipher ssh negotiated (backlog-crypto K3).
//!
//! ssh says so only in its debug log: `debug1: kex: algorithm: mlkem768x25519-sha256` and
//! `debug1: kex: client->server cipher: chacha20-poly1305@openssh.com …`. When the user's
//! settings leave ssh at its default log level, the client asks for `LogLevel=DEBUG1` and
//! sends ssh's log (`-E`) to a FIFO of its own. A thread reads it, keeps those lines, and
//! passes everything ssh would have printed at the default level on to stderr: host-key
//! warnings, connection errors. The lines DEBUG1 adds are dropped. When the user already
//! asked ssh for debug output (`-v` in `-e`, `LogLevel DEBUG` in the config), every line
//! is passed on. A user who quietened ssh (`-q`, `LogLevel QUIET`), or who sends its log
//! somewhere with `-E`, is left alone, and the transport is unknown.
//!
//! Only ssh's own log goes through the FIFO. The remote program's stderr, and ssh's
//! prompts (which use the terminal), reach the user as before. A FIFO, not an inherited
//! pipe, because ssh closes every descriptor above stderr when it starts.

use std::ffi::{OsStr, OsString, c_int};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What ssh's log showed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub kex: Option<String>,
    pub cipher: Option<String>,
    /// The session rode an existing ControlMaster connection, so no key exchange was logged.
    pub shared: bool,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
static RELAY: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// The lines DEBUG1 adds that carry no `debug1:` prefix (ssh's VERBOSE level).
const VERBOSE_LINES: [&[u8]; 3] = [b"Authenticated to ", b"Transferred: sent ", b"Bytes per second: "];

/// `ssh -G HOST` with `-e`'s options: the configuration ssh would use for this host, as
/// `keyword value` lines. No connection is made.
pub fn ssh_config(words: &[OsString], host: &[u8]) -> Option<Vec<u8>> {
    let output = Command::new(&words[0])
        .args(&words[1..])
        .arg("-G")
        .arg(OsStr::from_bytes(host))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// The value of `keyword` in `ssh -G`'s output.
pub fn config_value<'a>(config: &'a [u8], keyword: &[u8]) -> Option<&'a [u8]> {
    config.split(|&byte| byte == b'\n').find_map(|line| line.strip_prefix(keyword)?.strip_prefix(b" "))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    /// ssh's default: ask for DEBUG1 and drop what that adds.
    Default,
    /// The user asked for debug output: pass every line on.
    Debug,
}

fn level(words: &[OsString], config: &[u8]) -> Option<Level> {
    if words.iter().skip(1).any(|word| word.as_bytes().starts_with(b"-E")) {
        return None;
    }
    match config_value(config, b"loglevel")? {
        b"INFO" => Some(Level::Default),
        b"DEBUG" | b"DEBUG1" | b"DEBUG2" | b"DEBUG3" => Some(Level::Debug),
        _ => None,
    }
}

/// ssh's log FIFO, between building the command and spawning it.
pub struct Watch {
    reader: Option<File>,
    /// A write end of our own, so that ssh's open never waits and the reader sees no end
    /// of file before ssh has opened the FIFO. Dropped at ssh's first line.
    keeper: Option<File>,
    level: Level,
}

/// The private directory holding the FIFO, until ssh has opened it.
static FIFO_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

fn remove_fifo() {
    if let Some(dir) = FIFO_DIR.lock().unwrap().take() {
        let _ = std::fs::remove_file(dir.join("log"));
        let _ = std::fs::remove_dir(&dir);
    }
}

unsafe extern "C" {
    fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
}
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
#[cfg(target_os = "linux")]
const O_NONBLOCK: c_int = 0o4000;
#[cfg(not(target_os = "linux"))]
const O_NONBLOCK: c_int = 0x0004;

/// A FIFO in a new directory only this user can enter, opened for reading (without
/// waiting) and with a keeper write end.
fn fifo() -> Option<(PathBuf, File, File)> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.subsec_nanos();
    let dir = std::env::temp_dir().join(format!("xs-rs-ssh-log.{}.{nanos}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    *FIFO_DIR.lock().unwrap() = Some(dir.clone());
    let path = dir.join("log");
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `name` is a NUL-terminated path that outlives the call.
    if unsafe { mkfifo(name.as_ptr(), 0o600) } != 0 {
        remove_fifo();
        return None;
    }
    let opened = (|| {
        let reader = std::fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(&path).ok()?;
        let keeper = std::fs::OpenOptions::new().write(true).open(&path).ok()?;
        let fd = reader.as_raw_fd();
        // SAFETY: F_GETFL and F_SETFL on a descriptor this function owns.
        let blocking = unsafe {
            let flags = fcntl(fd, F_GETFL);
            flags != -1 && fcntl(fd, F_SETFL, flags & !O_NONBLOCK) != -1
        };
        blocking.then_some((reader, keeper))
    })();
    match opened {
        Some((reader, keeper)) => Some((path, reader, keeper)),
        None => {
            remove_fifo();
            None
        }
    }
}

/// Add ssh's log arguments to `command` (before the host) when the user's settings allow.
pub fn watch(command: &mut Command, words: &[OsString], config: Option<&[u8]>) -> Option<Watch> {
    let level = level(words, config?)?;
    let (path, reader, keeper) = fifo()?;
    if level == Level::Default {
        command.arg("-o").arg("LogLevel=DEBUG1");
    }
    command.arg("-E").arg(&path);
    Some(Watch { reader: Some(reader), keeper: Some(keeper), level })
}

impl Watch {
    /// After ssh has started: read its log.
    pub fn start(mut self) {
        let (Some(reader), keeper, level) = (self.reader.take(), self.keeper.take(), self.level) else { return };
        *SEEN.lock().unwrap() = Some(Seen::default());
        let thread = std::thread::Builder::new().name("ssh-log".into()).spawn(move || relay(reader, keeper, level));
        if let Ok(thread) = thread {
            *RELAY.lock().unwrap() = Some(thread);
        }
    }
}

impl Drop for Watch {
    /// ssh did not start: nothing will open the FIFO.
    fn drop(&mut self) {
        if self.reader.is_some() {
            remove_fifo();
        }
    }
}

fn relay(reader: File, mut keeper: Option<File>, level: Level) {
    for line in BufReader::new(reader).split(b'\n') {
        // ssh has the FIFO open: the end of file is now ssh's.
        if keeper.take().is_some() {
            remove_fifo();
        }
        let Ok(line) = line else { break };
        let pass = {
            let mut seen = SEEN.lock().unwrap();
            take(&line, level, seen.get_or_insert_with(Seen::default))
        };
        if pass {
            let mut text = line;
            text.push(b'\n');
            crate::progress::ui_write(true, &text);
        }
    }
}

/// Note what `line` says about the transport; whether to pass it on to the user.
fn take(line: &[u8], level: Level, seen: &mut Seen) -> bool {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    if let Some(rest) = line.strip_prefix(b"debug1: ") {
        if let Some(kex) = rest.strip_prefix(b"kex: algorithm: ") {
            seen.kex = Some(text(kex.trim_ascii()));
        } else if let Some(cipher) = rest.strip_prefix(b"kex: client->server cipher: ") {
            seen.cipher = cipher.split(|&byte| byte == b' ').next().map(text);
        } else if rest.starts_with(b"mux_client_request_session: master session id") {
            seen.shared = true;
        }
        return level == Level::Debug;
    }
    level == Level::Debug || !VERBOSE_LINES.iter().any(|prefix| line.starts_with(prefix))
}

/// Wait a little for ssh's last log lines (an error it exited with) to reach the user. A
/// ControlPersist master can keep the pipe open, so the wait is bounded.
pub fn finish() {
    let thread = RELAY.lock().unwrap().take();
    let Some(thread) = thread else {
        remove_fifo();
        return;
    };
    let deadline = Instant::now() + Duration::from_millis(300);
    while !thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if thread.is_finished() {
        let _ = thread.join();
    }
    // An ssh that exited before opening its log leaves the FIFO behind.
    remove_fifo();
}

/// Whether a key exchange resists a quantum computer: the ML-KEM and sntrup hybrids.
pub fn post_quantum(kex: &str) -> bool {
    kex.starts_with("mlkem") || kex.starts_with("sntrup")
}

/// What this run's ssh negotiated, if it was watched.
pub fn seen() -> Option<Seen> {
    SEEN.lock().unwrap().clone()
}

/// One line for `-v` and `--stats`: `ssh mlkem768x25519-sha256 (post-quantum), cipher aes128-gcm`.
pub fn describe() -> Option<String> {
    describe_seen(&seen()?)
}

fn describe_seen(seen: &Seen) -> Option<String> {
    match (&seen.kex, &seen.cipher) {
        (Some(kex), Some(cipher)) => Some(format!(
            "ssh {kex}{}, cipher {}",
            if post_quantum(kex) { " (post-quantum)" } else { " (classical)" },
            cipher.strip_suffix("@openssh.com").unwrap_or(cipher)
        )),
        _ if seen.shared => Some("ssh, over an existing ControlMaster connection".to_string()),
        _ => None,
    }
}

/// The `transport` member of `--progress=json`'s complete record: an object, or `null`
/// when the transport was not ssh or ssh's log was not watched.
pub fn json() -> String {
    let Some(seen) = seen() else { return "null".to_string() };
    let quote = |value: &Option<String>| match value {
        Some(value) => format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
        None => "null".to_string(),
    };
    let pq = match &seen.kex {
        Some(kex) => post_quantum(kex).to_string(),
        None => "null".to_string(),
    };
    format!(
        "{{\"kind\":\"ssh\",\"kex\":{},\"cipher\":{},\"post_quantum\":{pq},\"shared\":{}}}",
        quote(&seen.kex),
        quote(&seen.cipher),
        seen.shared
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<OsString> {
        text.split(' ').map(OsString::from).collect()
    }

    #[test]
    fn the_log_level_decides_what_is_watched() {
        let config = |level: &str| format!("user me\nloglevel {level}\nciphers x\n").into_bytes();
        assert_eq!(level(&words("ssh"), &config("INFO")), Some(Level::Default));
        assert_eq!(level(&words("ssh -v"), &config("DEBUG1")), Some(Level::Debug));
        assert_eq!(level(&words("ssh"), &config("DEBUG3")), Some(Level::Debug));
        assert_eq!(level(&words("ssh -q"), &config("QUIET")), None);
        assert_eq!(level(&words("ssh"), &config("ERROR")), None);
        assert_eq!(level(&words("ssh -E /tmp/log"), &config("INFO")), None);
        assert_eq!(level(&words("ssh"), b"user me\n"), None);
    }

    #[test]
    fn the_kex_lines_are_kept_and_hidden() {
        let mut seen = Seen::default();
        let lines: [&[u8]; 8] = [
            b"debug1: Reading configuration data /etc/ssh/ssh_config",
            b"debug1: kex: algorithm: mlkem768x25519-sha256",
            b"debug1: kex: host key algorithm: ssh-ed25519",
            b"debug1: kex: server->client cipher: chacha20-poly1305@openssh.com MAC: <implicit> compression: none",
            b"debug1: kex: client->server cipher: aes128-gcm@openssh.com MAC: <implicit> compression: none",
            b"Authenticated to neo.local ([192.168.1.22]:22) using \"publickey\".",
            b"Transferred: sent 3704, received 3692 bytes, in 0.0 seconds",
            b"Bytes per second: sent 658660.7, received 656526.8",
        ];
        assert!(lines.iter().all(|line| !take(line, Level::Default, &mut seen)));
        assert_eq!(seen.kex.as_deref(), Some("mlkem768x25519-sha256"));
        assert_eq!(seen.cipher.as_deref(), Some("aes128-gcm@openssh.com"));
        assert_eq!(describe_seen(&seen).as_deref(), Some("ssh mlkem768x25519-sha256 (post-quantum), cipher aes128-gcm"));
        assert!(lines.iter().all(|line| take(line, Level::Debug, &mut seen)));
    }

    #[test]
    fn what_ssh_prints_by_default_still_reaches_the_user() {
        let mut seen = Seen::default();
        for line in [
            &b"Warning: Permanently added 'neo.local' (ED25519) to the list of known hosts."[..],
            b"ssh: connect to host neo.local port 22: Connection refused",
            b"ssh: Could not resolve hostname neo.local: Temporary failure in name resolution",
            b"sanjee@neo.local: Permission denied (publickey,password).",
            b"** WARNING: connection is not using a post-quantum key exchange algorithm.",
        ] {
            assert!(take(line, Level::Default, &mut seen), "{}", String::from_utf8_lossy(line));
        }
        assert_eq!(seen, Seen::default());
    }

    #[test]
    fn a_shared_connection_and_a_classical_exchange_are_named() {
        let mut seen = Seen::default();
        take(b"debug1: mux_client_request_session: master session id: 2", Level::Default, &mut seen);
        assert_eq!(describe_seen(&seen).as_deref(), Some("ssh, over an existing ControlMaster connection"));
        let seen =
            Seen { kex: Some("curve25519-sha256".into()), cipher: Some("chacha20-poly1305@openssh.com".into()), shared: false };
        assert_eq!(describe_seen(&seen).as_deref(), Some("ssh curve25519-sha256 (classical), cipher chacha20-poly1305"));
        assert!(post_quantum("sntrup761x25519-sha512@openssh.com"));
        assert!(post_quantum("mlkem768nistp256-sha256"));
        assert!(!post_quantum("ecdh-sha2-nistp256"));
        assert_eq!(describe_seen(&Seen::default()), None);
    }

    #[test]
    fn config_values_are_read_by_keyword() {
        let config = b"ciphers a,b\nciphersuite no\nloglevel INFO\n";
        assert_eq!(config_value(config, b"ciphers"), Some(&b"a,b"[..]));
        assert_eq!(config_value(config, b"loglevel"), Some(&b"INFO"[..]));
        assert_eq!(config_value(config, b"user"), None);
    }
}
