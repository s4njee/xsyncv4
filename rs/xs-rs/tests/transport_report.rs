//! K3: a transfer over ssh names the key exchange and cipher ssh agreed on, in `-v`, `--stats`
//! and `--progress=json`, from the debug lines `-o LogLevel=DEBUG1` makes it print. Those lines are
//! not shown; everything else ssh or the remote writes to stderr is.
//!
//! The "ssh" here is a script named ssh: given `-o LogLevel=DEBUG1` it prints the lines a real
//! OpenSSH 10 prints, plus a warning, then hands the rest to tests/fakessh.sh.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn xs_rs() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_xs-rs"))
}

struct Lab {
    root: PathBuf,
}

impl Lab {
    fn new(tag: &str) -> Lab {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("xs-rs-k3-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("src/file"), "contents").unwrap();
        let fakessh = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fakessh.sh");
        let script = format!(
            r#"#!/bin/sh
echo "$@" >> '{log}'
case " $* " in
  *" LogLevel=DEBUG1 "*)
    printf 'debug1: OpenSSH_10.6p2, OpenSSL 4.1.1\r\n' >&2
    printf 'debug1: kex: algorithm: %s\r\n' "${{FAKE_KEX:-mlkem768x25519-sha256}}" >&2
    printf 'debug1: kex: host key algorithm: ssh-ed25519\r\n' >&2
    printf 'debug1: kex: server->client cipher: aes128-gcm@openssh.com MAC: <implicit> compression: none\r\n' >&2
    printf 'debug1: kex: client->server cipher: aes128-gcm@openssh.com MAC: <implicit> compression: none\r\n' >&2
    printf 'Authenticated to fake ([10.0.0.2]:22) using "publickey".\r\n' >&2
    ;;
esac
echo 'Warning: a message from ssh' >&2
exec '{fakessh}' "$@"
"#,
            log = root.join("ssh.log").display(),
            fakessh = fakessh.display()
        );
        let path = root.join("bin/ssh");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        Lab { root }
    }

    fn push(&self, rsh: &str, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(xs_rs());
        command
            .arg("-a")
            .args(extra)
            .arg("-e")
            .arg(format!("{} {rsh}", self.root.join("bin/ssh").display()))
            .arg(format!("--rsync-path={}", xs_rs().display()))
            .arg(format!("{}/", self.root.join("src").display()))
            .arg(format!("fake:{}/", self.root.join("dst").display()))
            .env("XSYNC_CONFIG", "")
            .env_remove("XS_TRANSPORT_REPORT")
            .stdin(Stdio::null());
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn stats_and_verbose_name_the_exchange_and_cipher() {
    let lab = Lab::new("stats");
    let output = lab.push("", &["-v", "--stats"], &[]);
    let (stdout, stderr) = (text(&output.stdout), text(&output.stderr));
    assert!(output.status.success(), "{stderr}");
    let line = "ssh, key exchange mlkem768x25519-sha256 (post-quantum), cipher aes128-gcm@openssh.com";
    assert!(stdout.contains(&format!("Transport: {line}\n")), "{stdout}");
    assert!(stderr.contains(&format!("xs-rs: transport: {line}\n")), "{stderr}");
    // ssh's own lines are dropped; its warning is not.
    assert!(!stderr.contains("debug1:") && !stderr.contains("Authenticated to"), "{stderr}");
    assert!(stderr.contains("Warning: a message from ssh\n"), "{stderr}");
    assert_eq!(fs::read(lab.root.join("dst/file")).unwrap(), b"contents");
}

#[test]
fn json_progress_carries_the_transport() {
    let lab = Lab::new("json");
    let output = lab.push("", &["--progress=json"], &[("FAKE_KEX", "curve25519-sha256")]);
    // The JSON records go to stderr, with ssh's warning between them.
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let complete = stderr.lines().find(|line| line.contains("\"type\":\"complete\"")).expect("a complete record");
    assert!(
        complete.contains(
            "\"transport\":{\"kind\":\"ssh\",\"kex\":\"curve25519-sha256\",\"cipher\":\"aes128-gcm@openssh.com\",\"host_key\":\"ssh-ed25519\",\"post_quantum\":false,\"shared\":false}"
        ),
        "{complete}"
    );
}

#[test]
fn a_log_level_of_the_users_own_is_left_alone() {
    for words in ["-v", "-q", "-o LogLevel=ERROR"] {
        let lab = Lab::new("own");
        let output = lab.push(words, &["--stats"], &[]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(!fs::read_to_string(lab.root.join("ssh.log")).unwrap().contains("LogLevel=DEBUG1"), "{words}");
        assert!(!text(&output.stdout).contains("Transport:"), "{words}");
    }
}

#[test]
fn it_can_be_turned_off() {
    let lab = Lab::new("off");
    let output = lab.push("", &["--stats"], &[("XS_TRANSPORT_REPORT", "0")]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(!fs::read_to_string(lab.root.join("ssh.log")).unwrap().contains("LogLevel"));
    assert!(text(&output.stderr).contains("Warning: a message from ssh\n"));
}
