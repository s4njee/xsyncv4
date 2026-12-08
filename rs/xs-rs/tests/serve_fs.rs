//! `xs-rs --serve-fs`: the mount server as installed hosts run it, directly and through
//! `tests/fakessh.sh`, with the `xs-fs` client library.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use xs_fs::{Client, Error, Kind, Status};

fn xs_rs() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_xs-rs"))
}

fn fakessh() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fakessh.sh")
}

fn tree(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("xs-rs-serve-fs-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("wii")).unwrap();
    fs::write(root.join("wii/game.rvz"), vec![7u8; 5 << 20]).unwrap();
    root
}

fn check(client: &Client) {
    assert_eq!(client.server().label, "roms");
    let entries = client.read_dir("wii").unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].name.as_slice(), entries[0].attrs.kind), (&b"game.rvz"[..], Kind::File));
    let (handle, attrs) = client.open("wii/game.rvz").unwrap();
    assert_eq!(attrs.size, 5 << 20);
    let data = client.read(handle, (5 << 20) - 10, 100).unwrap();
    assert_eq!(data, [7u8; 10]);
    client.close(handle).unwrap();
    match client.stat("wii/missing") {
        Err(Error::Remote { status: Status::NotFound, .. }) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn xs_rs_serves_a_tree_directly_and_through_ssh() {
    let root = tree("direct");
    let mut direct = Command::new(xs_rs());
    direct.args(["--serve-fs", "--label", "roms"]).arg(&root);
    check(&Client::spawn(direct).unwrap());

    let mut ssh = Command::new(fakessh());
    ssh.arg("raid").arg(format!("{} --serve-fs --workers 2 --label roms '{}'", xs_rs().display(), root.display()));
    check(&Client::spawn(ssh).unwrap());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn xs_rs_reports_a_root_it_cannot_serve_and_bad_arguments() {
    let root = tree("bad");
    let mut command = Command::new(xs_rs());
    command.arg("--serve-fs").arg(root.join("absent")).stderr(Stdio::null());
    match Client::spawn(command) {
        Err(Error::Closed(why)) => assert!(why.contains("cannot serve"), "{why}"),
        other => panic!("{:?}", other.map(|_| ())),
    }
    for args in [&["--serve-fs"][..], &["--serve-fs", "a", "b"], &["--serve-fs", "--workers", "x", "a"]] {
        let out = Command::new(xs_rs()).args(args).stdin(Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("xs-rs: "), "{out:?}");
    }
    // A client that closes at once is a clean end.
    let out = Command::new(xs_rs()).arg("--serve-fs").arg(&root).stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    fs::remove_dir_all(root).unwrap();
}
