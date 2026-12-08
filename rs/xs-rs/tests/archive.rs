//! F21: `--pack` and `--unpack`, with xct (tar) and xc (ZIP, 7z) making and reading the archive.
//!
//! The tests that need the real tools look for them in the directory `XS_TEST_XC_DIR` names,
//! then in ~/Projects/xc/target/release, and say they were skipped when there are none. A
//! remote archive is reached through tests/fakessh.sh, which runs the remote command here.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn xs_rs() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_xs-rs"))
}

/// The directory holding xc and xct.
fn tools() -> Option<PathBuf> {
    let named = std::env::var_os("XS_TEST_XC_DIR").map(PathBuf::from);
    let built = std::env::var_os("HOME").map(|home| Path::new(&home).join("Projects/xc/target/release"));
    let found = named.or(built).filter(|dir| dir.join("xc").is_file() && dir.join("xct").is_file());
    if found.is_none() {
        eprintln!("skipped: no xc and xct (set XS_TEST_XC_DIR)");
    }
    found
}

struct Lab {
    root: PathBuf,
}

impl Lab {
    fn new(tag: &str) -> Lab {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("xs-rs-f21-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::create_dir_all(root.join("far away")).unwrap();
        fs::write(root.join("src/a"), "alpha").unwrap();
        fs::write(root.join("src/sub/b"), "beta".repeat(1000)).unwrap();
        std::os::unix::fs::symlink("a", root.join("src/link")).unwrap();
        fs::set_permissions(root.join("src/a"), fs::Permissions::from_mode(0o640)).unwrap();
        // A time with nanoseconds, which a pax archive keeps.
        let when = UNIX_EPOCH + Duration::new(1_767_225_600, 123_456_789);
        fs::File::options().write(true).open(root.join("src/sub/b")).unwrap().set_modified(when).unwrap();
        Lab { root }
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).display().to_string()
    }

    /// xs-rs with `XS_XC` and `XS_XCT` naming `xc` and `xct` in `tools`.
    fn run(&self, tools: &Path, args: &[&str]) -> Output {
        let fakessh = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fakessh.sh");
        Command::new(xs_rs())
            .args(["-e", &fakessh.display().to_string()])
            .args(args)
            .current_dir(&self.root)
            .env("XS_XC", tools.join("xc"))
            .env("XS_XCT", tools.join("xct"))
            .env("XSYNC_CONFIG", "")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The tree as (path, contents or link target, mode) rows, for comparing two trees.
    fn tree(&self, dir: &str) -> Vec<(String, String, u32)> {
        let mut rows = Vec::new();
        let base = self.root.join(dir);
        let mut stack = vec![base.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let name = path.strip_prefix(&base).unwrap().display().to_string();
                let body = if meta.is_symlink() {
                    format!("-> {}", fs::read_link(&path).unwrap().display())
                } else if meta.is_dir() {
                    stack.push(path.clone());
                    "dir".to_string()
                } else {
                    fs::read_to_string(&path).unwrap()
                };
                rows.push((name, body, meta.permissions().mode() & 0o7777));
            }
        }
        rows.sort();
        rows
    }

    fn mtime(&self, path: &str) -> Duration {
        fs::metadata(self.root.join(path)).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn ok(output: &Output) {
    assert!(output.status.success(), "status {:?}\nstderr: {}", output.status, String::from_utf8_lossy(&output.stderr));
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_tree_round_trips_through_a_local_tar() {
    let Some(tools) = tools() else { return };
    let lab = Lab::new("tar");
    fs::hard_link(lab.root.join("src/a"), lab.root.join("src/a2")).unwrap();
    let sparse = fs::File::create(lab.root.join("src/holes")).unwrap();
    sparse.set_len(64 << 20).unwrap();
    drop(sparse);
    ok(&lab.run(&tools, &["--pack", "src/", "backup.tar.zst"]));
    assert!(fs::metadata(lab.root.join("backup.tar.zst")).unwrap().len() < 1 << 20, "the holes are not stored");
    ok(&lab.run(&tools, &["--unpack", "backup.tar.zst", "restored/"]));
    assert_eq!(lab.tree("restored").len(), lab.tree("src").len());
    let without_holes = |rows: Vec<(String, String, u32)>| rows.into_iter().filter(|row| row.0 != "holes").collect::<Vec<_>>();
    assert_eq!(without_holes(lab.tree("restored")), without_holes(lab.tree("src")));
    assert_eq!(lab.mtime("restored/sub/b"), lab.mtime("src/sub/b"), "to the nanosecond");
    let restored = |p: &str| fs::metadata(lab.root.join("restored").join(p)).unwrap();
    assert_eq!(restored("a").ino(), restored("a2").ino(), "hard links stay linked");
    assert_eq!(restored("holes").len(), 64 << 20);
    assert!(restored("holes").blocks() < 1024, "the holes stay holes: {} blocks", restored("holes").blocks());
    assert_eq!(restored("a").mode() & 0o777, 0o640);

    // Without the slash, the directory itself is in the archive.
    ok(&lab.run(&tools, &["--pack", "src", "whole.tar"]));
    ok(&lab.run(&tools, &["--unpack", "whole.tar", "again"]));
    assert_eq!(lab.tree("again/src"), lab.tree("src"));
    let stray: Vec<_> = fs::read_dir(&lab.root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with('.'))
        .collect();
    assert!(stray.is_empty(), "no temporary files left: {stray:?}");
}

#[test]
fn extended_attributes_travel_with_x() {
    let Some(tools) = tools() else { return };
    let lab = Lab::new("xattr");
    let set = Command::new("setfattr").args(["-n", "user.tag", "-v", "hello"]).arg(lab.root.join("src/a")).status();
    if !matches!(set, Ok(status) if status.success()) {
        eprintln!("skipped: this filesystem takes no user xattrs (or setfattr is missing)");
        return;
    }
    ok(&lab.run(&tools, &["--pack", "-X", "src/", "x.tar.gz"]));
    ok(&lab.run(&tools, &["--unpack", "-X", "x.tar.gz", "out"]));
    let got = Command::new("getfattr").args(["--only-values", "-n", "user.tag"]).arg(lab.root.join("out/a")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&got.stdout), "hello");
}

#[test]
fn a_zip_round_trips_through_xc() {
    let Some(tools) = tools() else { return };
    let lab = Lab::new("zip");
    ok(&lab.run(&tools, &["--pack", "src", "whole.zip"]));
    ok(&lab.run(&tools, &["--unpack", "whole.zip", "again"]));
    assert_eq!(lab.tree("again/src"), lab.tree("src"));
    // xc keeps times to the second (story XS-4).
    assert_eq!(lab.mtime("again/src/sub/b").as_secs(), lab.mtime("src/sub/b").as_secs());
}

#[test]
fn an_archive_on_another_host_is_written_and_read_over_ssh() {
    let Some(tools) = tools() else { return };
    let lab = Lab::new("remote");
    let far = format!("fake:{}", lab.path("far away/backup.tar.gz"));
    ok(&lab.run(&tools, &["--pack", "src/", &far]));
    assert!(lab.root.join("far away/backup.tar.gz").is_file());
    let left: Vec<_> = fs::read_dir(lab.root.join("far away")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left.len(), 1, "no temporary file left beside it: {left:?}");

    // A tar is streamed from ssh into xct; a ZIP is fetched first, since xc must seek in it.
    ok(&lab.run(&tools, &["--unpack", &far, "from-tar"]));
    assert_eq!(lab.tree("from-tar"), lab.tree("src"));
    assert_eq!(lab.mtime("from-tar/sub/b"), lab.mtime("src/sub/b"));
    let zip = format!("fake:{}", lab.path("far away/backup.zip"));
    ok(&lab.run(&tools, &["--pack", "src/", &zip]));
    ok(&lab.run(&tools, &["--unpack", &zip, "from-zip"]));
    assert_eq!(lab.tree("from-zip"), lab.tree("src"));
    let stray: Vec<_> = fs::read_dir(&lab.root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".xs-rs"))
        .collect();
    assert!(stray.is_empty(), "the fetched ZIP is removed: {stray:?}");
}

#[test]
fn unpacking_replaces_files_unless_ignore_existing() {
    let Some(tools) = tools() else { return };
    let lab = Lab::new("existing");
    ok(&lab.run(&tools, &["--pack", "src/", "b.tar"]));
    fs::create_dir_all(lab.root.join("out")).unwrap();
    fs::write(lab.root.join("out/a"), "mine").unwrap();
    fs::write(lab.root.join("out/extra"), "kept").unwrap();
    ok(&lab.run(&tools, &["--unpack", "--ignore-existing", "b.tar", "out"]));
    assert_eq!(fs::read_to_string(lab.root.join("out/a")).unwrap(), "mine");
    assert!(lab.root.join("out/sub/b").is_file(), "what is missing is still written");
    ok(&lab.run(&tools, &["--unpack", "b.tar", "out"]));
    assert_eq!(fs::read_to_string(lab.root.join("out/a")).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(lab.root.join("out/extra")).unwrap(), "kept", "nothing is deleted");

    // --ignore-existing on --pack leaves an archive that is there.
    fs::write(lab.root.join("old.tar"), "old").unwrap();
    ok(&lab.run(&tools, &["--pack", "--ignore-existing", "src/", "old.tar"]));
    assert_eq!(fs::read_to_string(lab.root.join("old.tar")).unwrap(), "old");
}

#[test]
fn a_failed_pack_leaves_the_old_archive() {
    let lab = Lab::new("failed");
    // An xct that writes half an archive, then fails.
    let tools = lab.root.join("broken");
    fs::create_dir_all(&tools).unwrap();
    let script = "#!/bin/sh\nfor a; do [ \"$prev\" = --file ] && out=$a; prev=$a; done\n\
                  if [ \"$out\" = - ]; then printf 'half'; else printf 'half' > \"$out\"; fi\n\
                  echo 'xct: disk on fire' >&2\nexit 2\n";
    fs::write(tools.join("xct"), script).unwrap();
    fs::set_permissions(tools.join("xct"), fs::Permissions::from_mode(0o755)).unwrap();
    for (target, shown) in [(lab.root.join("far away/keep.tar"), true), (lab.root.join("keep.tar"), false)] {
        fs::write(&target, "the old archive").unwrap();
        let dest = if shown { format!("fake:{}", target.display()) } else { target.display().to_string() };
        let output = lab.run(&tools, &["--pack", "src/", &dest]);
        assert_eq!(output.status.code(), Some(11), "{}", stderr(&output));
        assert!(stderr(&output).contains("disk on fire"), "xct's own message is shown: {}", stderr(&output));
        assert_eq!(fs::read_to_string(&target).unwrap(), "the old archive");
        let siblings = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(siblings, 0, "the temporary file is removed");
    }
}

#[test]
fn what_the_tools_cannot_do_yet_is_refused() {
    let lab = Lab::new("refused");
    let tools = Path::new("/nonexistent");
    for (args, says) in [
        (&["--pack", "--exclude=a", "src/", "x.tar"][..], "filters"),
        (&["--pack", "--delete", "src/", "x.tar"][..], "--delete"),
        (&["--pack", "src/", "x.bin"][..], "does not say which kind"),
        (&["--pack", "fake:src/", "x.tar"][..], "local sources"),
        (&["--pack", "src/", "s3://bucket/x.tar"][..], "s3://"),
        (&["--unpack", "x.tar", "fake:out"][..], "local directory"),
        (&["--unpack", "--ignore-existing", "x.zip", "out"][..], "--ignore-existing"),
        (&["--pack", "--unpack", "src/", "x.tar"][..], "choose one"),
        (&["--pack", "src/sub/b", "src/a", "x.tar"][..], "one directory"),
    ] {
        let output = lab.run(tools, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", stderr(&output));
        assert!(stderr(&output).contains(says), "{args:?}: {}", stderr(&output));
    }
    let output = lab.run(tools, &["--pack", "src/", "x.tar"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("need xct"), "{}", stderr(&output));
    let output = lab.run(tools, &["--pack", "src/", "x.zip"]);
    assert!(stderr(&output).contains("need xc "), "{}", stderr(&output));
    let output = lab.run(tools, &["--pack", "-n", "src/", "x.tar"]);
    ok(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("would pack 3 entries"));
    assert!(!lab.root.join("x.tar").exists());
}
