//! Archives as endpoints (F21), made and read by the tools of xc (https://github.com/s4njee/xc).
//!
//! `xs-rs --pack SRC... DEST.tar.zst` writes the sources into one archive, and
//! `xs-rs --unpack ARCHIVE DEST/` extracts one. Either archive may be on another host
//! (`host:PATH`). The tree is always on this machine, and so are the tools: the archive is made
//! or read here, and only its bytes cross ssh. The far host needs a shell and `cat`, `mv` and
//! `rm`; it needs neither xs-rs nor xc.
//!
//! Two programs from the xc project do the work. A tar archive (.tar, .tar.gz, .tar.zst ...)
//! goes through `xct`, xc's GNU tar, as a POSIX (pax) archive: it keeps nanosecond times, hard
//! links, holes in sparse files and, with -X and -A, extended attributes and ACLs. ZIP, 7z and
//! RAR go through `xc`, which keeps names, contents, modes and times to the second.
//!
//! Every archive is written under a temporary name beside it and renamed into place only when
//! the tool and the copy both succeeded, so a failed or cut run leaves the old archive as it
//! was. On another host the rename is a second ssh command.
//!
//! What the tools' command lines cannot do yet is refused rather than approximated: filters and
//! `--files-from` (the tools take whole trees), `--delete`, and JSON progress. The stories for
//! xc are in ~/Projects/xc/backlog-xs.md.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

use crate::cli::{self, Cli};
use crate::os::OsStrExt;
use crate::remote;

/// rsync's "error in file I/O", for the tool failing, and "error in rsync protocol data
/// stream", for the copy over ssh failing.
const TOOL_FAILED: i32 = 11;
const COPY_FAILED: i32 = 12;

/// The suffixes that name a format, longest first, with xc's name for it.
const SUFFIXES: &[(&str, &str)] = &[
    (".tar.gz", "tar.gz"),
    (".tgz", "tar.gz"),
    (".tar.bz2", "tar.bz2"),
    (".tbz2", "tar.bz2"),
    (".tar.xz", "tar.xz"),
    (".txz", "tar.xz"),
    (".tar.zst", "tar.zst"),
    (".tzst", "tar.zst"),
    (".tar", "tar"),
    (".zip", "zip"),
    (".7z", "7z"),
    (".rar", "rar"),
];

/// xc's format name for `name`'s suffix.
fn format_of(name: &[u8]) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    SUFFIXES.iter().find(|(suffix, _)| lower.ends_with(suffix.as_bytes())).map(|&(_, format)| format)
}

/// For a tar format, xct's codec option (`None` for plain tar). `None` for formats xc handles.
fn tar_codec(format: &str) -> Option<Option<&'static str>> {
    match format {
        "tar" => Some(None),
        "tar.gz" => Some(Some("--gzip")),
        "tar.bz2" => Some(Some("--bzip2")),
        "tar.xz" => Some(Some("--xz")),
        "tar.zst" => Some(Some("--zstd")),
        _ => None,
    }
}

/// A program of the xc project: named in `$env`, else beside this xs-rs, else beside the xc
/// that `$XS_XC` names, else on PATH.
fn program(name: &str, env: &str) -> PathBuf {
    if let Some(path) = std::env::var_os(env).filter(|value| !value.is_empty()) {
        return PathBuf::from(path);
    }
    let beside = |dir: Option<&Path>| dir.map(|dir| dir.join(name)).filter(|path| path.is_file());
    let exe = std::env::current_exe().ok();
    let xc = std::env::var_os("XS_XC").map(PathBuf::from);
    beside(exe.as_deref().and_then(Path::parent))
        .or_else(|| beside(xc.as_deref().and_then(Path::parent)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The tool for `format` with the options common to both directions.
fn tool(cli: &Cli, format: &str) -> (Command, &'static str) {
    if let Some(codec) = tar_codec(format) {
        let mut command = Command::new(program("xct", "XS_XCT"));
        command.arg("--force-local");
        if let Some(codec) = codec {
            command.arg(codec);
        }
        if cli.options.xattrs > 0 {
            command.arg("--xattrs");
        }
        if cli.options.acls {
            command.arg("--acls");
        }
        (command, "xct")
    } else {
        let mut command = Command::new(program("xc", "XS_XC"));
        let progress = if cli.verbose >= 0 && crate::progress::wanted(cli.progress) { "auto" } else { "never" };
        command.arg("--progress").arg(progress);
        (command, "xc")
    }
}

fn spawn(command: &mut Command, what: &str) -> io::Result<Child> {
    command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound && (what == "xc" || what == "xct") {
            io::Error::new(
                error.kind(),
                format!(
                    "--pack and --unpack need {what} from xc (https://github.com/s4njee/xc): put it on PATH or beside xs-rs, or name it in XS_{}",
                    what.to_ascii_uppercase()
                ),
            )
        } else {
            io::Error::new(error.kind(), format!("cannot start {what}: {error}"))
        }
    })
}

fn say(cli: &Cli, text: &str) {
    if cli.verbose > 0 {
        eprintln!("xs-rs: {text}");
    }
}

fn fail(text: impl AsRef<str>) -> i32 {
    eprintln!("xs-rs: {}", text.as_ref());
    1
}

fn lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

/// What `--pack` and `--unpack` do not support yet, or never will: said instead of ignored.
fn unsupported(cli: &Cli) -> Option<&'static str> {
    let o = &cli.options;
    if !o.filters.empty() || o.cvs_exclude {
        Some(
            "filters (--exclude, --include, --filter, -C) do not work with --pack or --unpack yet: the archive takes whole trees",
        )
    } else if o.files_from_set {
        Some("--files-from does not work with --pack or --unpack yet")
    } else if o.del || o.delete_after || o.delete_excluded {
        Some("--delete does not work with --pack or --unpack: a packed archive is replaced whole, and unpacking only adds")
    } else if o.relative {
        Some("--relative does not work with --pack or --unpack yet")
    } else if o.list_only {
        Some("--list-only does not work with --pack or --unpack: use xc list")
    } else if cli.watch || o.journal {
        Some("--watch and --journal do not work with --pack or --unpack")
    } else if cli.progress_mode == crate::progress::Mode::Json {
        Some("--progress=json does not work with --pack or --unpack yet")
    } else {
        None
    }
}

/// `--pack` and `--unpack`: the whole run.
pub fn run(cli: &mut Cli) -> io::Result<i32> {
    if cli.pack && cli.unpack {
        return Ok(fail("--pack and --unpack go one way each: choose one"));
    }
    if cli.paths.len() < 2 {
        return Ok(fail(if cli.pack { "usage: xs-rs --pack SRC... ARCHIVE" } else { "usage: xs-rs --unpack ARCHIVE DEST" }));
    }
    if let Some(text) = unsupported(cli) {
        return Ok(fail(text));
    }
    if cli.paths.iter().any(|path| cli::object_url(path)) {
        return Ok(fail("--pack and --unpack work with local and ssh paths, not s3://"));
    }
    let specs: Vec<cli::RemoteSpec> = cli.paths.iter().map(|path| cli::parse_remote(path)).collect();
    if specs.iter().any(|spec| spec.iroh) {
        return Ok(fail("--pack and --unpack work with local and ssh paths, not iroh: yet"));
    }
    if cli.options.direct && cli.verbose >= 0 {
        eprintln!("xs-rs: --direct does not apply to an archive; its bytes go over ssh");
    }
    if cli.pack {
        pack(cli, &specs)
    } else {
        unpack(cli, &specs)
    }
}

/// Where the tool runs and what it is given, from rsync's rules for the sources: `dir/` packs
/// what is in `dir`, `dir` packs `dir` itself. All sources must come from one directory, since
/// the archive stores each path as given.
fn pack_names(sources: &[OsString]) -> Result<(PathBuf, Vec<OsString>), String> {
    let mut base: Option<PathBuf> = None;
    let mut names = Vec::new();
    let describe = |path: &Path, error: io::Error| format!("{}: {}", path.display(), crate::errors::describe(&error));
    for source in sources {
        let bytes = source.as_bytes();
        let contents = bytes.ends_with(b"/") || bytes == b"." || bytes.ends_with(b"/.");
        let path = PathBuf::from(source);
        let meta = fs::symlink_metadata(&path).map_err(|error| describe(&path, error))?;
        let (dir, mut these) = if contents && meta.is_dir() {
            let mut children: Vec<OsString> = fs::read_dir(&path)
                .map_err(|error| describe(&path, error))?
                .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
                .collect();
            children.sort();
            (path.clone(), children)
        } else {
            let name = path.file_name().ok_or_else(|| format!("{}: name a file or directory to pack", path.display()))?;
            let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
            (parent.to_path_buf(), vec![name.to_os_string()])
        };
        let dir = fs::canonicalize(&dir).map_err(|error| describe(&dir, error))?;
        match &base {
            Some(base) if *base != dir => {
                return Err(format!(
                    "the sources of one archive must come from one directory ({} and {}); the archive stores each path as given",
                    base.display(),
                    dir.display()
                ))
            }
            Some(_) => {}
            None => base = Some(dir),
        }
        names.append(&mut these);
    }
    if names.is_empty() {
        // An empty directory's contents: an archive with only its own entry.
        names.push(OsString::from("."));
    }
    Ok((base.expect("at least one source"), names))
}

/// A temporary name beside `path` (`dir/` and `name` as bytes): `dir/.name.xs-rs-PID.tmp`.
fn temporary(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut temp = dir.to_vec();
    temp.extend_from_slice(format!(".{}.xs-rs-{}.tmp", lossy(name), std::process::id()).as_bytes());
    temp
}

fn pack(cli: &Cli, specs: &[cli::RemoteSpec]) -> io::Result<i32> {
    let (dest, sources) = specs.split_last().expect("two paths");
    if sources.iter().any(|spec| spec.remote) {
        return Ok(fail("--pack takes local sources (the archive may be on another host)"));
    }
    let (base, names) = match pack_names(&cli.paths[..cli.paths.len() - 1]) {
        Ok(found) => found,
        Err(text) => return Ok(fail(text)),
    };
    let format = match (cli.pack_format.as_deref(), format_of(&dest.path)) {
        (Some(format), _) => format.to_string(),
        (None, Some(format)) => format.to_string(),
        (None, None) => {
            return Ok(fail(format!(
                "{}: the name does not say which kind of archive (.tar.zst, .tar.gz, .tar.xz, .tar, .zip, .7z ...); add the suffix or --pack-format=FMT",
                lossy(&dest.path)
            )))
        }
    };
    let (dir, name) = split_path(&dest.path);
    if name.is_empty() {
        return Ok(fail(format!("{}: name the archive file, not a directory", lossy(&dest.path))));
    }
    let temp = temporary(&dir, &name);
    let target = [dir.as_slice(), &name].concat();
    if !dest.remote && cli.options.ignore_existing && Path::new(&crate::os::os_string(target.clone())).exists() {
        say(cli, &format!("{} exists; --ignore-existing leaves it", lossy(&target)));
        return Ok(0);
    }
    // The tool writes to the temporary name here, or to its standard output for another host.
    let output = if dest.remote { b"-".to_vec() } else { temp.clone() };
    let output = std::path::absolute(crate::os::os_string(output))?;
    let output = if dest.remote { PathBuf::from("-") } else { output };
    let (mut command, what) = tool(cli, &format);
    if what == "xct" {
        command.args(["--create", "--format=posix", "--sparse", "--file"]).arg(&output);
    } else {
        command.args(["create", "--format", &format, "--overwrite"]).arg(&output);
    }
    command.arg("--").args(&names).current_dir(&base).stdin(Stdio::null());
    say(cli, &format!("packing {} entries from {} as {format} with {what}", names.len(), base.display()));
    if cli.options.dry_run {
        println!(
            "would pack {} entries from {} into {} ({format})",
            names.len(),
            base.display(),
            cli.paths[cli.paths.len() - 1].to_string_lossy()
        );
        return Ok(0);
    }

    if !dest.remote {
        let status = spawn(&mut command, what)?.wait()?;
        if !status.success() {
            let _ = fs::remove_file(&output);
            return Ok(tool_failed(what, status));
        }
        let target_path = PathBuf::from(crate::os::os_string(target));
        if let Err(error) = fs::rename(&output, &target_path) {
            let _ = fs::remove_file(&output);
            return Ok(fail(format!("{}: {}", target_path.display(), crate::errors::describe(&error))));
        }
        return Ok(report(cli, "packed", fs::metadata(&target_path).ok().map(|meta| meta.len())));
    }

    // Another host: the stream goes to the temporary name there, then a second command
    // publishes it, or removes it if anything failed.
    let mut tool_child = spawn(command.stdout(Stdio::piped()), what)?;
    let mut writing = remote_shell(cli, &dest.host, &[b"cat > ".as_slice(), &remote::shell_quote(&temp)].concat())?;
    let mut ssh = spawn(writing.stdin(Stdio::piped()).stdout(Stdio::null()), "the remote shell")?;
    let copied = copy(tool_child.stdout.take().unwrap(), ssh.stdin.take().unwrap());
    let tool_status = tool_child.wait()?;
    let ssh_status = ssh.wait()?;
    let finish = if tool_status.success() && ssh_status.success() && copied.is_ok() {
        [b"mv -f ".as_slice(), &remote::shell_quote(&temp), b" ", &remote::shell_quote(&target)].concat()
    } else {
        [b"rm -f ".as_slice(), &remote::shell_quote(&temp)].concat()
    };
    let published = remote_shell(cli, &dest.host, &finish)?.stdin(Stdio::null()).status()?;
    if !tool_status.success() {
        return Ok(tool_failed(what, tool_status));
    }
    match copied {
        Err(error) => {
            Ok(copy_failed(&format!("copying the archive to {}: {}", lossy(&dest.host), crate::errors::describe(&error))))
        }
        Ok(_) if !ssh_status.success() => Ok(copy_failed(&format!("writing the archive on {} failed", lossy(&dest.host)))),
        Ok(_) if !published.success() => Ok(copy_failed(&format!(
            "the archive was copied to {} but could not be moved into place; it is left as {}",
            lossy(&dest.host),
            lossy(&temp)
        ))),
        Ok(bytes) => Ok(report(cli, "packed", Some(bytes))),
    }
}

fn unpack(cli: &Cli, specs: &[cli::RemoteSpec]) -> io::Result<i32> {
    if specs.len() != 2 {
        return Ok(fail("--unpack takes one archive and one destination: xs-rs --unpack ARCHIVE DEST"));
    }
    let (source, dest) = (&specs[0], &specs[1]);
    if dest.remote {
        return Ok(fail("--unpack extracts into a local directory (the archive may be on another host)"));
    }
    // Without a suffix xc reads the archive and decides; xct needs to be told the codec.
    let format = cli.pack_format.as_deref().or(format_of(&source.path)).unwrap_or("");
    let (mut command, what) = tool(cli, format);
    if what == "xc" && cli.options.ignore_existing {
        // xc without --overwrite stops at the first file that exists instead of passing it by.
        return Ok(fail("--ignore-existing does not work with --unpack of a ZIP, 7z or RAR yet: xc stops at a file that exists"));
    }
    let destination = PathBuf::from(&cli.paths[1]);
    let input: OsString = if source.remote { OsString::from("-") } else { cli.paths[0].clone() };
    if what == "xct" {
        command.args(["--extract", "--file"]).arg(&input);
        if cli.options.ignore_existing {
            command.arg("--skip-old-files");
        }
        command.arg("--directory").arg(&destination);
    } else {
        // As a copy does: what the archive has replaces what is there.
        command.args(["extract", "--overwrite", "--directory"]).arg(&destination);
    }
    say(cli, &format!("unpacking {} into {} with {what}", cli.paths[0].to_string_lossy(), destination.display()));
    if cli.options.dry_run {
        println!("would unpack {} into {}", cli.paths[0].to_string_lossy(), destination.display());
        return Ok(0);
    }
    if let Err(error) = fs::create_dir_all(&destination) {
        return Ok(fail(format!("{}: {}", destination.display(), crate::errors::describe(&error))));
    }
    if !source.remote {
        if what == "xc" {
            command.arg(&input);
        }
        let status = spawn(command.stdin(Stdio::null()), what)?.wait()?;
        return Ok(if status.success() { report(cli, "unpacked", None) } else { tool_failed(what, status) });
    }

    let mut reading = remote_shell(cli, &source.host, &[b"cat ".as_slice(), &remote::shell_quote(&source.path)].concat())?;
    let seeks = matches!(format, "zip" | "7z" | "rar");
    if !seeks {
        // A stream: straight from ssh into the tool. A cut stream fails the tool's read.
        if what == "xc" {
            command.arg("-");
        }
        let mut ssh = spawn(reading.stdin(Stdio::null()).stdout(Stdio::piped()), "the remote shell")?;
        let mut tool_child = spawn(command.stdin(Stdio::piped()), what)?;
        let copied = copy(ssh.stdout.take().unwrap(), tool_child.stdin.take().unwrap());
        let ssh_status = ssh.wait()?;
        let tool_status = tool_child.wait()?;
        if !ssh_status.success() {
            return Ok(copy_failed(&format!("reading {} on {} failed", lossy(&source.path), lossy(&source.host))));
        }
        if !tool_status.success() {
            return Ok(tool_failed(what, tool_status));
        }
        return Ok(report(cli, "unpacked", copied.ok()));
    }
    // ZIP, 7z, RAR: xc needs to seek, so the archive is fetched beside the destination first.
    let parent = std::path::absolute(&destination)?.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let temp = parent.join(format!(".xs-rs-unpack-{}.{format}", std::process::id()));
    let result = (|| -> io::Result<i32> {
        let file = fs::File::create(&temp)?;
        let status = spawn(reading.stdin(Stdio::null()).stdout(file), "the remote shell")?.wait()?;
        if !status.success() {
            return Ok(copy_failed(&format!("reading {} on {} failed", lossy(&source.path), lossy(&source.host))));
        }
        let status = spawn(command.arg(&temp).stdin(Stdio::null()), what)?.wait()?;
        Ok(if status.success() {
            report(cli, "unpacked", fs::metadata(&temp).ok().map(|meta| meta.len()))
        } else {
            tool_failed(what, status)
        })
    })();
    let _ = fs::remove_file(&temp);
    result
}

/// The remote shell with `script` as the command it runs on `host`.
fn remote_shell(cli: &Cli, host: &[u8], script: &[u8]) -> io::Result<Command> {
    let (mut command, _) = remote::shell_command(cli, host, false)?;
    command.arg(crate::os::os_string(script.to_vec()));
    Ok(command)
}

/// `dir/` (or nothing) and the name of a path.
fn split_path(path: &[u8]) -> (Vec<u8>, Vec<u8>) {
    match path.iter().rposition(|&b| b == b'/') {
        Some(slash) => (path[..=slash].to_vec(), path[slash + 1..].to_vec()),
        None => (Vec::new(), path.to_vec()),
    }
}

fn copy(mut from: impl Read, mut to: impl Write) -> io::Result<u64> {
    let copied = io::copy(&mut from, &mut to)?;
    to.flush()?;
    Ok(copied)
}

fn report(cli: &Cli, what: &str, bytes: Option<u64>) -> i32 {
    if cli.stats || cli.verbose > 0 {
        match bytes {
            Some(bytes) => println!("{what}: {} bytes of archive", crate::output::fmt_num(bytes)),
            None => println!("{what}"),
        }
    }
    0
}

fn tool_failed(what: &str, status: ExitStatus) -> i32 {
    eprintln!("xs-rs: {what} failed ({status}); see its message above");
    TOOL_FAILED
}

fn copy_failed(text: &str) -> i32 {
    eprintln!("xs-rs: {text}");
    COPY_FAILED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suffix_names_the_format_and_the_tool() {
        assert_eq!(format_of(b"backup.tar.zst"), Some("tar.zst"));
        assert_eq!(format_of(b"dir/B.TGZ"), Some("tar.gz"));
        assert_eq!(format_of(b"x.tar"), Some("tar"));
        assert_eq!(format_of(b"x.zip"), Some("zip"));
        assert_eq!(format_of(b"x.zst"), None, "a bare .zst is not an archive");
        assert_eq!(format_of(b"notes.txt"), None);
        assert_eq!(tar_codec("tar.zst"), Some(Some("--zstd")));
        assert_eq!(tar_codec("tar"), Some(None));
        assert_eq!(tar_codec("zip"), None);
        assert_eq!(tar_codec(""), None, "an unknown format goes to xc, which reads the archive to decide");
    }

    #[test]
    fn paths_split_into_folder_and_name() {
        assert_eq!(split_path(b"backups/a.tar.zst"), (b"backups/".to_vec(), b"a.tar.zst".to_vec()));
        assert_eq!(split_path(b"a.tar"), (Vec::new(), b"a.tar".to_vec()));
        assert_eq!(split_path(b"/srv/x/a.tar"), (b"/srv/x/".to_vec(), b"a.tar".to_vec()));
        assert_eq!(temporary(b"/srv/", b"a.tar"), format!("/srv/.a.tar.xs-rs-{}.tmp", std::process::id()).into_bytes());
    }

    #[test]
    fn sources_follow_rsyncs_trailing_slash() {
        let root = std::env::temp_dir().join(format!("xs-rs-pack-names-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/b")).unwrap();
        fs::write(root.join("src/a"), "a").unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        let canonical = |p: &Path| fs::canonicalize(p).unwrap();
        let os = |p: PathBuf| p.into_os_string();
        let with_slash = |p: PathBuf| {
            let mut s = p.into_os_string();
            s.push("/");
            s
        };

        let (base, names) = pack_names(&[with_slash(root.join("src"))]).unwrap();
        assert_eq!((base, names), (canonical(&root.join("src")), vec![OsString::from("a"), OsString::from("b")]));
        let (base, names) = pack_names(&[os(root.join("src"))]).unwrap();
        assert_eq!((base, names), (canonical(&root), vec![OsString::from("src")]));
        let (_, names) = pack_names(&[os(root.join("src")), os(root.join("other"))]).unwrap();
        assert_eq!(names, vec![OsString::from("src"), OsString::from("other")]);
        let (_, names) = pack_names(&[with_slash(root.join("empty"))]).unwrap();
        assert_eq!(names, vec![OsString::from(".")]);
        assert!(pack_names(&[os(root.join("src/a")), os(root.join("other"))]).is_err(), "two directories");
        assert!(pack_names(&[os(root.join("missing"))]).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
