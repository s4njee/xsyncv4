//! Which key exchange and cipher ssh agreed on (backlog-crypto K3).
//!
//! ssh says so only in its debug output, so a remote transfer over ssh runs it with
//! `-o LogLevel=DEBUG1` and reads its stderr here: the `kex:` lines are kept, every other debug
//! line is dropped, and everything else (warnings, the remote's own messages) is passed through as
//! it arrives. `LogLevel` rather than `-v`: a ControlPersist master started with `-v` keeps the
//! stderr it was given, which would hold this pipe open after the transfer ends.
//!
//! When the user's own `-e` sets `-v`, `-q` or a LogLevel, ssh is left alone and the transport is
//! not reported.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::time::Duration;

use crate::os::OsStrExt;

/// What ssh agreed on for this run's connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transport {
    /// The key exchange, as ssh names it (`mlkem768x25519-sha256`). Empty on a shared
    /// (ControlMaster) connection, which made no exchange of its own.
    pub kex: String,
    /// The cipher, client to server (and server to client when it differs: `a / b`).
    pub cipher: String,
    /// The host key's algorithm (`ssh-ed25519`).
    pub host_key: String,
    /// The session ran over an existing ControlMaster connection.
    pub shared: bool,
}

impl Transport {
    pub fn post_quantum(&self) -> bool {
        post_quantum(&self.kex)
    }

    /// `ssh, key exchange mlkem768x25519-sha256 (post-quantum), cipher chacha20-poly1305@openssh.com`.
    pub fn describe(&self) -> String {
        if self.kex.is_empty() {
            return "ssh, over a shared connection (its key exchange was made earlier, by the ControlMaster)".to_string();
        }
        format!(
            "ssh, key exchange {} ({}), cipher {}",
            self.kex,
            if self.post_quantum() { "post-quantum" } else { "classical" },
            if self.cipher.is_empty() { "unknown" } else { &self.cipher }
        )
    }

    /// The JSON object `--progress=json` puts in its `complete` record.
    pub fn json(&self) -> String {
        format!(
            "{{\"kind\":\"ssh\",\"kex\":{},\"cipher\":{},\"host_key\":{},\"post_quantum\":{},\"shared\":{}}}",
            json_text(&self.kex),
            json_text(&self.cipher),
            json_text(&self.host_key),
            self.post_quantum(),
            self.shared
        )
    }
}

/// ssh's and TLS's hybrid exchanges: ML-KEM (`mlkem768x25519-sha256`, `X25519MLKEM768`) and
/// Streamlined NTRU Prime (`sntrup761x25519-sha512`).
pub fn post_quantum(kex: &str) -> bool {
    let kex = kex.to_ascii_lowercase();
    kex.contains("mlkem") || kex.contains("sntrup")
}

fn json_text(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

static TRANSPORT: Mutex<Option<Transport>> = Mutex::new(None);
static DONE: Mutex<Vec<Receiver<()>>> = Mutex::new(Vec::new());

/// The transport of this run's (first) ssh connection, once ssh has said.
pub fn current() -> Option<Transport> {
    TRANSPORT.lock().unwrap().clone()
}

/// Whether to ask this remote shell for its debug lines: it is ssh, and the user's words leave
/// its log level alone.
pub fn wanted(words: &[OsString]) -> bool {
    let Some(program) = words.first() else { return false };
    let name = std::path::Path::new(program).file_name().unwrap_or(program.as_os_str());
    if name.as_bytes() != b"ssh" {
        return false;
    }
    let mut previous_o = false;
    for word in &words[1..] {
        let word = word.as_bytes();
        let option = if previous_o { Some(word) } else { word.strip_prefix(b"-o").filter(|rest| !rest.is_empty()) };
        if let Some(option) = option {
            if option.len() >= 8 && option[..8].eq_ignore_ascii_case(b"loglevel") {
                return false;
            }
        }
        previous_o = word == b"-o";
        // -v, -vv, -q, and bundles such as -qT or -Cv. A bundle ends at an option that takes a
        // value (-p, -l, -i, -o ...), so `-oLogLevel` and `-ipath/qv` are not flags.
        if word.len() > 1 && word[0] == b'-' && word[1] != b'-' {
            let flags = word[1..].iter().take_while(|c| b"46AaCfGgKkMNnqsTtVvXxYy".contains(c)).count();
            if word[1..][..flags].iter().any(|&c| c == b'v' || c == b'q') {
                return false;
            }
        }
    }
    true
}

/// What to do with one line of ssh's stderr.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// Pass it on.
    Show,
    /// ssh's own debug or session line: drop it.
    Drop,
}

/// Reads one complete line (without `\r\n`) into `info`, and says whether to show it.
fn classify(line: &[u8], info: &mut Transport) -> Line {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches(['\r', '\n']);
    if let Some(rest) = text.strip_prefix("debug1: kex: algorithm: ") {
        info.kex = rest.trim().to_string();
    } else if let Some(rest) = text.strip_prefix("debug1: kex: host key algorithm: ") {
        info.host_key = rest.trim().to_string();
    } else if let Some(rest) = text.strip_prefix("debug1: kex: client->server cipher: ") {
        let cipher = rest.split_whitespace().next().unwrap_or("").to_string();
        if !info.cipher.is_empty() && info.cipher != cipher {
            info.cipher = format!("{cipher} / {}", info.cipher);
        } else {
            info.cipher = cipher;
        }
    } else if let Some(rest) = text.strip_prefix("debug1: kex: server->client cipher: ") {
        // It comes first; client->server, which follows, is the one named first.
        info.cipher = rest.split_whitespace().next().unwrap_or("").to_string();
    } else if text.starts_with("debug1: mux_client_") {
        info.shared = true;
    }
    let ssh_own = text.starts_with("debug1: ")
        || text.starts_with("debug2: ")
        || text.starts_with("debug3: ")
        || text.starts_with("Authenticated to ")
        || text.starts_with("Transferred: sent ")
        || text.starts_with("Bytes per second: sent ");
    if ssh_own {
        Line::Drop
    } else {
        Line::Show
    }
}

/// Could `tail` (an unfinished line) still become a line that is dropped? If not, it is shown at
/// once, so a prompt without a newline is not held back.
fn may_be_dropped(tail: &[u8]) -> bool {
    const PREFIXES: [&[u8]; 6] = [b"debug1: ", b"debug2: ", b"debug3: ", b"Authenticated to ", b"Transferred: sent ", b"Bytes per second: sent "];
    PREFIXES.iter().any(|prefix| prefix.starts_with(&tail[..tail.len().min(prefix.len())]) || tail.starts_with(prefix))
}

/// Relays `stderr` (ssh's) to this process's stderr on a thread, keeping what it says about the
/// connection. With `verbose`, says it once ssh has (`xs-rs: transport: ...`).
pub fn relay(mut stderr: impl Read + Send + 'static, verbose: bool) {
    let (sender, receiver) = mpsc::channel();
    DONE.lock().unwrap().push(receiver);
    std::thread::spawn(move || {
        let mut info = Transport::default();
        let mut said = false;
        let mut pending: Vec<u8> = Vec::new();
        // Bytes of `pending` already shown (the start of a line that could not be dropped).
        let mut shown = 0;
        let mut buffer = [0u8; 8192];
        let out = |bytes: &[u8]| {
            if !bytes.is_empty() {
                crate::progress::ui_write(true, bytes);
            }
        };
        loop {
            let count = match stderr.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            pending.extend_from_slice(&buffer[..count]);
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                if shown > 0 {
                    out(&line[shown..]);
                    shown = 0;
                    continue;
                }
                if classify(&line, &mut info) == Line::Show {
                    out(&line);
                }
                // The client->server cipher is the last of the kex lines.
                let known = !info.kex.is_empty() && line.starts_with(b"debug1: kex: client->server cipher: ");
                if !said && (known || info.shared) {
                    said = true;
                    let mut slot = TRANSPORT.lock().unwrap();
                    if slot.is_none() {
                        *slot = Some(info.clone());
                        if verbose {
                            crate::progress::eprint(&format!("xs-rs: transport: {}", info.describe()));
                        }
                    }
                }
            }
            if !pending.is_empty() && (shown > 0 || !may_be_dropped(&pending)) {
                out(&pending[shown..]);
                shown = pending.len();
            }
        }
        if pending.len() > shown && classify(&pending, &mut info) == Line::Show {
            out(&pending[shown..]);
        }
        let _ = io::stderr().flush();
        let _ = sender.send(());
    });
}

/// Before exiting: let the relays pass on what ssh said last. A relay whose pipe something else
/// still holds open is not waited for long.
pub fn finish() {
    for receiver in DONE.lock().unwrap().drain(..) {
        let _ = receiver.recv_timeout(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<OsString> {
        text.split_whitespace().map(OsString::from).collect()
    }

    #[test]
    fn only_ssh_with_its_log_level_untouched_is_asked() {
        assert!(wanted(&words("ssh")));
        assert!(wanted(&words("/usr/bin/ssh -p 2222 -c aes128-gcm@openssh.com")));
        assert!(wanted(&words("ssh -i /home/v/key -T")));
        assert!(wanted(&words("ssh -o Compression=no")));
        assert!(!wanted(&words("ssh -v")));
        assert!(!wanted(&words("ssh -vvv")));
        assert!(!wanted(&words("ssh -qT")));
        assert!(!wanted(&words("ssh -o LogLevel=ERROR")));
        assert!(!wanted(&words("ssh -oLogLevel=QUIET")));
        assert!(!wanted(&words("ssh -o loglevel=debug3")));
        assert!(!wanted(&words("xs-helper connect")));
        assert!(!wanted(&words("rsh")));
    }

    #[test]
    fn the_exchange_and_cipher_are_kept_and_debug_lines_dropped() {
        let mut info = Transport::default();
        let lines: &[(&str, Line)] = &[
            ("debug1: OpenSSH_10.6p2, OpenSSL 4.1.1 1 Dec 2026\r\n", Line::Drop),
            ("debug1: kex: algorithm: mlkem768x25519-sha256\r\n", Line::Drop),
            ("debug1: kex: host key algorithm: ssh-ed25519\r\n", Line::Drop),
            ("debug1: kex: server->client cipher: chacha20-poly1305@openssh.com MAC: <implicit> compression: none\r\n", Line::Drop),
            ("debug1: kex: client->server cipher: chacha20-poly1305@openssh.com MAC: <implicit> compression: none\r\n", Line::Drop),
            ("Warning: Permanently added 'h' (ED25519) to the list of known hosts.\r\n", Line::Show),
            ("Authenticated to h ([10.0.0.2]:22) using \"publickey\".\r\n", Line::Drop),
            ("xs-rs: cannot open \"x\": Permission denied\n", Line::Show),
            ("Transferred: sent 3724, received 4036 bytes, in 0.1 seconds\r\n", Line::Drop),
            ("Bytes per second: sent 76423.3, received 82826.1\r\n", Line::Drop),
        ];
        for (line, expected) in lines {
            assert_eq!(classify(line.as_bytes(), &mut info), *expected, "{line}");
        }
        assert_eq!(info.kex, "mlkem768x25519-sha256");
        assert_eq!(info.cipher, "chacha20-poly1305@openssh.com");
        assert_eq!(info.host_key, "ssh-ed25519");
        assert!(info.post_quantum());
        assert_eq!(
            info.describe(),
            "ssh, key exchange mlkem768x25519-sha256 (post-quantum), cipher chacha20-poly1305@openssh.com"
        );
        assert_eq!(
            info.json(),
            "{\"kind\":\"ssh\",\"kex\":\"mlkem768x25519-sha256\",\"cipher\":\"chacha20-poly1305@openssh.com\",\"host_key\":\"ssh-ed25519\",\"post_quantum\":true,\"shared\":false}"
        );
    }

    #[test]
    fn different_ciphers_each_way_are_both_named() {
        let mut info = Transport::default();
        classify(b"debug1: kex: server->client cipher: aes256-gcm@openssh.com MAC: <implicit> compression: none\r\n", &mut info);
        classify(b"debug1: kex: client->server cipher: aes128-gcm@openssh.com MAC: <implicit> compression: none\r\n", &mut info);
        assert_eq!(info.cipher, "aes128-gcm@openssh.com / aes256-gcm@openssh.com");
    }

    #[test]
    fn classical_and_hybrid_exchanges_are_told_apart() {
        assert!(post_quantum("mlkem768x25519-sha256"));
        assert!(post_quantum("sntrup761x25519-sha512@openssh.com"));
        assert!(post_quantum("X25519MLKEM768"));
        assert!(!post_quantum("curve25519-sha256"));
        assert!(!post_quantum("ecdh-sha2-nistp256"));
        assert!(!post_quantum(""));
    }

    #[test]
    fn an_unfinished_line_is_held_only_while_it_could_be_ssh_own() {
        assert!(may_be_dropped(b"deb"));
        assert!(may_be_dropped(b"debug1: kex"));
        assert!(may_be_dropped(b"Transferred"));
        assert!(!may_be_dropped(b"Password: "));
        assert!(!may_be_dropped(b"xs-rs: "));
        assert!(!may_be_dropped(b"debugging"));
    }
}
