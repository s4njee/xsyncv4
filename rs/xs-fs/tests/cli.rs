//! The `xs-fs` tool end to end: its own `serve` as the server, run directly and through
//! `tests/fakessh.sh`, as ssh would run it on a remote host.

#![cfg(unix)]

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn xs_fs() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_xs-fs"))
}

fn fakessh() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fakessh.sh")
}

fn tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("xs-fs-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("PS2 Games")).unwrap();
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(root.join("PS2 Games/disc.iso"), data).unwrap();
    fs::write(root.join("it's.txt"), b"quoted\n").unwrap();
    root
}

/// Run `xs-fs` against `root`, locally and through fakessh; both must agree.
fn run(root: &Path, args: &[&str]) -> Output {
    let server = format!("{} serve", xs_fs().display());
    let local = Command::new(xs_fs()).arg("--server-cmd").arg(&server).arg(root).args(args).output().unwrap();
    let remote = Command::new(xs_fs())
        .arg("-e")
        .arg(fakessh())
        .arg("--server-cmd")
        .arg(&server)
        .arg(format!("somehost:{}", root.display()))
        .args(args)
        .output()
        .unwrap();
    if !args.contains(&"ping") && !args.contains(&"bench") {
        assert_eq!(local.stdout, remote.stdout, "{args:?}: local and remote differ");
    }
    assert_eq!(local.status.code(), remote.status.code(), "{args:?}: {remote:?}");
    local
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn every_command_works_locally_and_through_ssh() {
    let root = tree("commands");
    let ls = run(&root, &["ls"]);
    assert!(ls.status.success(), "{ls:?}");
    let lines: Vec<_> = stdout(&ls).lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("d0") && lines[0].ends_with(" PS2 Games"), "{lines:?}");
    assert!(lines[1].starts_with("-0") && lines[1].ends_with(" it's.txt"), "{lines:?}");

    let tree_out = stdout(&run(&root, &["tree"]));
    assert!(tree_out.contains(" PS2 Games/disc.iso\n"), "{tree_out}");
    assert!(tree_out.ends_with("2 files, 1 directories, 2.9 MiB\n"), "{tree_out}");

    let cat = run(&root, &["cat", "PS2 Games/disc.iso"]);
    assert_eq!(cat.stdout, fs::read(root.join("PS2 Games/disc.iso")).unwrap());
    let part = run(&root, &["cat", "PS2 Games/disc.iso", "1000", "5000"]);
    assert_eq!(part.stdout, &fs::read(root.join("PS2 Games/disc.iso")).unwrap()[1000..6000]);
    assert_eq!(run(&root, &["cat", "it's.txt"]).stdout, b"quoted\n");

    let stat = stdout(&run(&root, &["stat", "PS2 Games/disc.iso"]));
    assert!(stat.contains("  size: 3000000\n") && stat.contains("  kind: File\n"), "{stat}");
    assert!(stdout(&run(&root, &["df"])).contains(" total, "));
    assert_eq!(stdout(&run(&root, &["ping", "2"])).lines().count(), 2);
    let bench = stdout(&run(&root, &["bench", "PS2 Games/disc.iso", "4", "64K"]));
    assert!(bench.contains("depth 4, chunk 64.0 KiB"), "{bench}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failures_have_messages_and_exit_codes() {
    let root = tree("failures");
    let missing = run(&root, &["stat", "nope"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).starts_with("xs-fs: No such file"), "{missing:?}");
    let escape = run(&root, &["ls", "../.."]);
    assert_eq!(escape.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&escape.stderr).contains("component"), "{escape:?}");

    let usage = Command::new(xs_fs()).arg("onlyone").output().unwrap();
    assert_eq!(usage.status.code(), Some(1));
    let unknown = Command::new(xs_fs()).args([root.to_str().unwrap(), "frobnicate"]).output().unwrap();
    assert_eq!(unknown.status.code(), Some(1));

    let no_root = Command::new(xs_fs())
        .arg("--server-cmd")
        .arg(format!("{} serve", xs_fs().display()))
        .arg(root.join("absent"))
        .arg("ls")
        .output()
        .unwrap();
    assert_eq!(no_root.status.code(), Some(12));
    let said = String::from_utf8_lossy(&no_root.stderr);
    assert_eq!(said.matches("cannot serve").count(), 1, "said once, by the client: {said}");

    let no_server = Command::new(xs_fs()).args(["--server-cmd", "/nonexistent/xs-rs"]).arg(&root).arg("ls").output().unwrap();
    assert_eq!(no_server.status.code(), Some(12));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_closed_stdout_ends_cat_quietly() {
    let root = tree("stdout");
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader);
    let out = Command::new(xs_fs())
        .arg("--server-cmd")
        .arg(format!("{} serve", xs_fs().display()))
        .arg(&root)
        .args(["cat", "PS2 Games/disc.iso"])
        .stdout(Stdio::from(std::os::fd::OwnedFd::from(writer)))
        .output()
        .unwrap();
    assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0));
    fs::remove_dir_all(root).unwrap();
}
