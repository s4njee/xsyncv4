//! F13: Windows as either end. Run on Windows only (CI's Windows job): local copies with
//! drive-letter paths written with `\`, read-only files, times kept to 100 ns, names that
//! Unix allows and Windows does not, and xs-rs as a server on Windows, reached through
//! `cmd /c` standing in for ssh.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn xs_rs() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_xs-rs"))
}

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("xs-rs-windows-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn run(args: &[&str]) -> Output {
    let output = Command::new(xs_rs()).env("XSYNC_CONFIG", "").env("XSYNC_FALLBACK", "0").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "xs-rs {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// A path as a Windows user types it: `C:\...`, with a trailing `\` for "the contents of".
fn arg(path: &Path, contents: bool) -> String {
    let text = path.display().to_string();
    if contents {
        format!("{text}\\")
    } else {
        text
    }
}

/// 1 s + 123,456,700 ns past a round time: a fraction Windows can hold (100 ns steps).
const MTIME: Duration = Duration::new(1_700_000_001, 123_456_700);

fn set_readonly(path: &Path, readonly: bool) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(readonly);
    fs::set_permissions(path, permissions).unwrap();
}

/// A private-use character: what a Unix name's `:` becomes on Windows (Cygwin and WSL do
/// the same), so this file is `a:b.txt` on the wire.
const MAPPED: &str = "a\u{F03A}b.txt";

fn fixture(root: &Path) -> PathBuf {
    let src = root.join("src");
    fs::create_dir_all(src.join("dir/sub")).unwrap();
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::write(src.join("dir/sub/deep.txt"), b"deep").unwrap();
    fs::write(src.join("top.bin"), vec![7u8; 300_000]).unwrap();
    fs::write(src.join(MAPPED), b"mapped").unwrap();
    fs::write(src.join("ro.txt"), b"read only").unwrap();
    let timed = fs::File::options().write(true).open(src.join("top.bin")).unwrap();
    timed.set_modified(UNIX_EPOCH + MTIME).unwrap();
    drop(timed);
    set_readonly(&src.join("ro.txt"), true);
    src
}

/// Every file under `root`: its contents and whether it is read-only.
fn tree(root: &Path) -> BTreeMap<String, (Vec<u8>, bool)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if entry.file_type().unwrap().is_dir() {
                out.insert(format!("{rel}/"), (Vec::new(), false));
                stack.push(path);
            } else {
                let readonly = entry.metadata().unwrap().permissions().readonly();
                out.insert(rel, (fs::read(&path).unwrap(), readonly));
            }
        }
    }
    out
}

fn mtime(path: &Path) -> Duration {
    fs::metadata(path).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap()
}

#[test]
fn a_local_copy_keeps_contents_times_read_only_and_names() {
    let root = scratch("local");
    let src = fixture(&root);
    let dst = root.join("dst");
    run(&["-a", &arg(&src, true), &arg(&dst, false)]);
    assert_eq!(tree(&src), tree(&dst));
    assert!(tree(&dst)["ro.txt"].1, "the read-only attribute came across");
    assert_eq!(mtime(&dst.join("top.bin")), MTIME, "to the 100 ns");
    assert!(dst.join(MAPPED).is_file());

    // Nothing changed, so nothing is itemized: times compare at Windows' precision.
    let again = run(&["-ai", &arg(&src, true), &arg(&dst, false)]);
    assert_eq!(String::from_utf8_lossy(&again.stdout), "");

    // A changed read-only file replaces the read-only copy; --delete removes a read-only
    // file the source does not have.
    set_readonly(&src.join("ro.txt"), false);
    fs::write(src.join("ro.txt"), b"read only, changed").unwrap();
    set_readonly(&src.join("ro.txt"), true);
    fs::write(dst.join("extra.txt"), b"extra").unwrap();
    set_readonly(&dst.join("extra.txt"), true);
    fs::remove_file(src.join("dir/sub/deep.txt")).unwrap();
    run(&["-a", "--delete", &arg(&src, true), &arg(&dst, false)]);
    assert_eq!(tree(&src), tree(&dst));
    assert_eq!(fs::read(dst.join("ro.txt")).unwrap(), b"read only, changed");
}

#[test]
fn names_go_on_the_wire_as_unix_has_them() {
    let root = scratch("names");
    let src = fixture(&root);
    let listing = run(&["--list-only", "-r", &arg(&src, true)]);
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("a:b.txt"), "{text}");
    assert!(text.contains("dir/sub/deep.txt"), "{text}");
    assert!(!text.contains('\u{F03A}'), "{text}");
}

#[test]
fn a_windows_server_pushes_and_pulls() {
    let root = scratch("server");
    let src = fixture(&root);
    let (remote, back) = (root.join("remote"), root.join("back"));
    // `cmd /c call PROGRAM --server`: `call` stands where ssh's host would.
    let rsh = ["-e", "cmd /c"];
    let program = format!("--rsync-path={}", xs_rs().display());
    let remote_arg = format!("call:{}", remote.display().to_string().replace('\\', "/"));
    run(&[rsh[0], rsh[1], &program, "-a", &arg(&src, true), &format!("{remote_arg}/")]);
    assert_eq!(tree(&src), tree(&remote));
    run(&[rsh[0], rsh[1], &program, "-a", &format!("{remote_arg}/"), &arg(&back, false)]);
    assert_eq!(tree(&src), tree(&back));
    assert_eq!(mtime(&back.join("top.bin")), MTIME);
    let again = run(&[rsh[0], rsh[1], &program, "-ai", &arg(&src, true), &format!("{remote_arg}/")]);
    assert_eq!(String::from_utf8_lossy(&again.stdout), "");
}

#[test]
fn a_drive_letter_is_a_path_not_a_host() {
    let root = scratch("drive");
    let src = fixture(&root);
    // `C:/...` with forward slashes works as well as `C:\...`.
    let dst = root.join("dst");
    run(&["-a", &format!("{}/", src.display().to_string().replace('\\', "/")), &dst.display().to_string()]);
    assert_eq!(tree(&src), tree(&dst));
}
