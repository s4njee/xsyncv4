# xs-rs on Windows

xs-rs builds for 64-bit Windows from this source tree. A Windows PC can copy its own folders,
push to and pull from a Linux or macOS machine over ssh, and be the far end of a copy that a
Linux or macOS machine starts.

**How far it has been tested.** The Windows build compiles and passes the linter, and the name
mapping below is tested on Linux. The Windows tests (`rs/xs-rs/tests/windows.rs`) run in the
`xs-rs-windows` CI job on Windows Server 2025. Until that job has run and passed, and until
someone has used it on a real Windows PC, treat Windows support as untested.

## Contents

- [Getting xs-rs.exe](#getting-xs-rsexe)
- [Copying on one Windows PC](#copying-on-one-windows-pc)
- [Between Windows and Linux or macOS](#between-windows-and-linux-or-macos)
- [What is kept](#what-is-kept)
- [Names Windows cannot hold](#names-windows-cannot-hold)
- [Not on Windows yet](#not-on-windows-yet)
- [For developers](#for-developers)

## Getting xs-rs.exe

Releases do not include a Windows binary yet. Two ways to get one:

- **From CI.** Each run of the `xs-rs-windows` workflow keeps `xs-rs.exe` as an artifact named
  `xs-rs-windows-x64`. Download it from the run's page on GitHub.
- **Build it on Linux.** With [zig](https://ziglang.org) and `cargo install cargo-zigbuild`:

  ```bash
  rustup target add x86_64-pc-windows-gnu
  bash rs/scripts/build-release.sh x86_64-pc-windows-gnu xs-rs.exe
  ```

Put `xs-rs.exe` in a folder on the `PATH`, for example `C:\Tools`, so both you and a remote ssh
login can run it as `xs-rs`.

## Copying on one Windows PC

Paths are ordinary Windows paths. As on Linux, a trailing `\` means "the contents of this
folder", and no trailing `\` means "this folder itself":

```bat
xs-rs -a C:\Games\ D:\Backup\Games\
xs-rs -a --delete C:\Games\ D:\Backup\Games\
```

The first command copies what is inside `C:\Games` into `D:\Backup\Games`. The second also
removes from the backup what is no longer in `C:\Games`. Forward slashes work too
(`C:/Games/`). A drive letter is never mistaken for a host name: `C:\Games` is a local path.

A second run copies only what changed, as on Linux.

## Between Windows and Linux or macOS

**From Windows to a Linux machine.** Windows 10 and 11 come with an ssh client, which xs-rs
uses, so this works as it does from Linux once `ssh nas` works from a Command Prompt:

```bat
xs-rs -a C:\Games\ nas:/srv/games/
xs-rs -a nas:/srv/games/ C:\Games\
```

The Linux machine needs xs-rs installed as usual (`xs-rs --install nas`).

**From a Linux machine to a Windows PC.** The Windows PC needs:

1. OpenSSH Server, from Settings > System > Optional features > OpenSSH Server, started and set
   to start automatically.
2. `xs-rs.exe` on its `PATH`, as above.

Then, on the Linux machine, add `--rsync-path=xs-rs` and write the Windows path after the host
name, with forward slashes:

```bash
xs-rs -a --rsync-path=xs-rs /srv/games/ winpc:C:/Games/
xs-rs -a --rsync-path=xs-rs winpc:C:/Games/ /srv/games/
```

`--rsync-path=xs-rs` is needed because, without it, xs-rs looks for its program on the far
machine with a Unix shell command, which the Windows command prompt cannot run.

## What is kept

Windows and Unix describe files differently, so some things cannot cross. The table is for a
copy in either direction between Windows and Linux or macOS. A copy between two Windows folders
keeps the Windows column on both sides.

| What | Kept? | Notes |
|---|---|---|
| Contents | Yes | |
| Modification time | Yes, to 1/10,000,000 of a second | Windows keeps times in steps of 100 ns, so the last two digits of a Linux time's nanoseconds are dropped. Later runs allow for that, so files are not copied again because of it |
| Read-only | Yes | A Unix file without write permission arrives read-only, and a read-only Windows file arrives without write permission. Read-only files are replaced and deleted as needed |
| Other permission bits (execute, group, others) | No | Files from Windows arrive as `rw-r--r--` (or `r--r--r--` when read-only), folders as `rwxr-xr-x` |
| Owner and group (`-o`, `-g`) | No | Windows identifies owners by SID, not by number or Unix name |
| ACLs (`-A`) and extended attributes (`-X`) | No | Neither Unix ACLs nor Windows ACLs are copied; nothing is read or set on the Windows side |
| Symlinks (`-l`) | Yes, where Windows allows | Windows lets only administrators, or anyone with Developer Mode on, create a symlink. Otherwise that one link fails with an error and the rest of the copy goes on |
| Hard links (`-H`) | Received, not sent | Hard links from Linux are made as hard links on NTFS. A Windows source's hard links are sent as separate files |
| Devices, FIFOs and sockets | No | Windows has none. Devices are skipped, as they are for a non-root user on Linux; FIFOs and sockets (`--specials`) fail with an error each |
| Sparse files (`-S`) | Written in full | The contents are right; the holes are not kept |

## Names Windows cannot hold

Linux allows some names that Windows refuses. When one arrives on Windows, xs-rs stores it the
way Cygwin and WSL do, so the name looks the same as it would there, and it goes back to Linux
unchanged:

| On Linux | On Windows | Example |
|---|---|---|
| `"` `*` `:` `<` `>` `?` `\` `|` | a look-alike character from Unicode's private-use area (U+F000 plus the character's code) | `Zelda: Link's Awakening?` shows as `Zelda Link's Awakening` with two look-alike characters |
| Control characters (tab, newline...) | the same private-use area | |
| A trailing dot or space | a private-use dot or space | Windows would strip a real one |
| Bytes that are not UTF-8 | kept, as Python's "surrogateescape" keeps them | an old Latin-1 name such as `caf\xe9` |

Two things are not handled yet:

- **Names that differ only in case.** Linux can have `Game.iso` and `game.iso` in one folder;
  Windows treats them as one name. Copied to Windows, the second replaces the first, and later
  runs keep doing so. Rename one of them on Linux first.
- **Reserved names.** Windows refuses `CON`, `PRN`, `AUX`, `NUL`, `COM1` to `COM9` and `LPT1`
  to `LPT9`, with or without an extension, so such a file cannot be created there. xs-rs
  reports an error for it and goes on with the rest.

A file on Windows whose name really contains one of those private-use characters is sent as the
character it stands for (a private-use colon is sent as `:`).

## Not on Windows yet

- `--watch` (it uses Linux's inotify) and `--journal` (the USN journal is planned). `--journal`
  falls back to listing everything, as on any filesystem without a journal.
- `--install` to a Windows PC: copy `xs-rs.exe` there yourself.
- iroh addresses (`iroh:...`), which need `xs-helper`, and `XS_DATA_STREAMS`.
- Falling back to rsync when the far end has no xs-rs.
- Windows on ARM.

## For developers

- **The platform layer.** `rs/xs-rs/src/os.rs` gives the engine one way to read metadata, write
  at an offset, set read-only and turn names into bytes, on Unix and on Windows. The system calls
  are in `rs/xs-rs/src/ffi/unix.rs` and `rs/xs-rs/src/ffi/windows.rs`, behind the same function
  names. A call with no Windows equivalent (device nodes, owners by number, directory-relative
  files) returns `Unsupported`, and the engine does without it.
- **Names.** `os::name` and `os::rel` turn a name or path from the wire into a local one;
  `os::name_bytes` does the reverse; `os::text` is for paths and arguments the user typed,
  which are decoded but never mapped. `windows_name` and `unix_name` are the mapping, tested on
  every platform.
- **Building.** On Windows, CI builds zstd and xxHash from `third_party/` with CMake and MSVC,
  points `XS_RS_STATIC_LIB_DIR` at them and runs `cargo test`. From Linux, `build-release.sh
  x86_64-pc-windows-gnu` does the same with zig. To lint the Windows code from Linux:

  ```bash
  D=$(dirname $(ls ~/.cache/cargo-zigbuild/*/wrappers/*/zigcc-x86_64-pc-windows-gnu-*.sh | head -1))
  CC_x86_64_pc_windows_gnu=$(ls $D/zigcc-x86_64-pc-windows-gnu-*.sh) AR_x86_64_pc_windows_gnu=$D/ar \
    cargo clippy --target x86_64-pc-windows-gnu -p xs-rs --all-targets -- -D warnings
  ```

  (The wrappers appear after the first `cargo zigbuild --target x86_64-pc-windows-gnu`.)
- **Tests.** The integration tests in `rs/xs-rs/tests/` are Unix only (`#![cfg(unix)]`), except
  `windows.rs`, which is Windows only. It copies a tree locally and through a Windows server
  reached by `cmd /c`, standing in for ssh.
