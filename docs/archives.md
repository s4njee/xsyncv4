# Archives: packing a tree into one file, and back

xs-rs can write a directory tree into a single archive file, here or on another host, and
extract one back into a directory:

```bash
xs-rs --pack /srv/photos/ backup.tar.zst                # pack, here
xs-rs --pack /srv/photos/ nas:/backups/photos.tar.zst   # pack, straight onto another host
xs-rs --unpack nas:/backups/photos.tar.zst /restore/    # unpack from another host
xs-rs --unpack backup.zip /restore/                     # unpack, here
```

This is useful when:

- the far side is a filesystem that copes badly with millions of small files (a USB disk, a
  cloud drive, a tape staging area);
- you want one file to keep, checksum or hand to someone;
- the far host has no xs-rs. It needs only ssh, a shell, and `cat`, `mv` and `rm`.

The archive is always made or read **on your machine**. Only the archive's bytes go over ssh.

## Contents

- [Setting up](#setting-up)
- [Which files go in](#which-files-go-in)
- [Formats and what each keeps](#formats-and-what-each-keeps)
- [Safety: the old archive survives a failed run](#safety-the-old-archive-survives-a-failed-run)
- [Options that work](#options-that-work)
- [Limits](#limits)
- [Exit codes](#exit-codes)
- [For developers](#for-developers)

## Setting up

The packing and unpacking are done by two programs from the
[xc project](https://github.com/s4njee/xc):

| Program | Used for |
|---|---|
| `xct` | tar archives: `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`, `.tar.xz`, `.tar.zst` |
| `xc` | `.zip`, `.7z`, `.rar` |

Build xc (`cargo build --release` in its checkout) and put `xc` and `xct` where xs-rs finds them.
xs-rs looks, in order:

1. at the path in `XS_XC` (for xc) or `XS_XCT` (for xct);
2. beside the xs-rs program itself;
3. beside the `xc` that `XS_XC` names;
4. on your `PATH`.

If one is missing, xs-rs says which, and where it looked.

Nothing needs installing on the far host.

## Which files go in

The sources follow rsync's trailing-slash rule, as every xs-rs copy does:

| Command | The archive holds |
|---|---|
| `xs-rs --pack photos/ p.tar.zst` | what is *in* `photos`: `2024/…`, `2025/…` |
| `xs-rs --pack photos p.tar.zst` | `photos` itself: `photos/2024/…` |
| `xs-rs --pack photos music p.tar.zst` | `photos/…` and `music/…` |

Several sources must sit in the same directory (`photos` and `music` above both live in the
current directory). xs-rs refuses `--pack /a/x /b/y out.tar`, because the archive stores each
path as it is given and the two would need different starting points.

Unpacking puts the archive's paths under the destination directory, creating it if needed.
Files the archive has replace files of the same name; nothing else in the destination is touched
or deleted.

## Formats and what each keeps

The format comes from the archive's name. For a name without a known suffix, add
`--pack-format=FMT` (`tar`, `tar.gz`, `tar.bz2`, `tar.xz`, `tar.zst`, `zip`, `7z`, `rar`).

| | tar formats (via xct) | ZIP, 7z (via xc) |
|---|---|---|
| Contents, directories, symlinks | yes | yes |
| Permissions | yes | yes |
| Modification times | to the nanosecond (POSIX/pax tar) | to the second |
| Hard links | kept as links | stored as separate copies |
| Sparse files | holes stay holes, and take no room in the archive | stored in full |
| Extended attributes | with `-X` | no |
| ACLs | with `-A` | no |
| Owners | stored; restored only when you unpack as root, as with GNU tar | no |
| Streams over ssh both ways | yes | packing yes; unpacking first copies the archive beside the destination, because ZIP and 7z must be read out of order |

For backups of Linux trees, use a tar format. `.tar.zst` is the usual choice: fast, and small.

## Safety: the old archive survives a failed run

xs-rs never writes an archive in place. It writes to a hidden temporary file beside it
(`.NAME.xs-rs-PID.tmp`) and renames it over the old one only when everything worked: the packing,
the copy over ssh, and the write on the far host. If any step fails, or the connection drops,
the temporary file is removed and the old archive is left as it was.

If the rename on the far host itself fails, xs-rs says so and names the temporary file it left.

## Options that work

| Option | With `--pack` | With `--unpack` |
|---|---|---|
| `-v` | says which program runs and the archive's size | the same |
| `-q` | hides xc's progress bar | the same |
| `--stats` | prints the archive's size | the same |
| `-n` | says what it would pack; writes nothing | says what it would unpack |
| `--ignore-existing` | leaves an archive that is already there | keeps files that are already there (tar formats only) |
| `-X`, `-A` | stores extended attributes and ACLs (tar formats) | restores them |
| `-e`, `--rsh` | the ssh command, as for any copy | the same |

`-a` and the other metadata options are accepted and have no further effect: what each format
keeps is listed above.

## Limits

These are refused with a message rather than ignored:

- **Filters and lists:** `--exclude`, `--include`, `--filter`, `-C` and `--files-from`. The
  archive takes whole trees for now.
- **`--delete`:** a packed archive is replaced whole, and unpacking only adds.
- **`--relative`, `--list-only`, `--watch`, `--journal`.** To list an archive, use `xc list`.
- **`--progress=json`.**
- **S3 and iroh paths.** Archives work with local and ssh paths.
- **A remote tree.** The tree is always on this machine: `--pack` takes local sources, and
  `--unpack` extracts into a local directory. The archive is the end that can be remote.
- **`--unpack --ignore-existing` of a ZIP, 7z or RAR file:** xc stops at a file that exists
  instead of passing it by.

There is no progress bar for tar formats yet: xct, like GNU tar, prints none. A remote archive
that does not exist shows the far host's `cat` error and a line from xct before xs-rs's own.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | the command line asks for something archives don't support (the message says what) |
| 11 | xct or xc failed; its own message is printed above |
| 12 | the copy over ssh failed, or the far host could not write or rename the archive |

## For developers

- Code: `rs/xs-rs/src/archive.rs`. It is entered at the top of `run_client` when `--pack` or
  `--unpack` is given, and never falls back to rsync.
- Tests: `rs/xs-rs/tests/archive.rs`. They use the real xc and xct from `XS_TEST_XC_DIR`, or
  `~/Projects/xc/target/release`, and skip with a message when neither is there. Remote
  archives go through `tests/fakessh.sh`.
- xct is run as `xct --force-local [codec] [--xattrs] [--acls] --create --format=posix --sparse
  --file OUT -- NAMES` in the source directory, and `xct ... --extract --file IN
  [--skip-old-files] --directory DEST`. xc is run as `xc --progress auto|never create --format
  F --overwrite OUT -- NAMES` and `xc ... extract --overwrite --directory DEST IN`.
- What xs-rs would like from xc next (lists of members, JSON progress, keeping more metadata in
  ZIP, skipping existing files) is in xc's `backlog-xs.md`.
