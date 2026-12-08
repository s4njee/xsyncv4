# xs mount: a Linux tree as a Windows drive

`xs-mount` shows a directory served by `xs-rs --serve-fs` as a read-only drive
letter on Windows. The plan is [backlog-mount.md](../backlog-mount.md); the wire
protocol is [mount-protocol.md](mount-protocol.md).

## Using it

On the Windows PC, once:

1. Run `xs-mount-setup-VERSION-x64.exe` (the `xs-mount-windows-x64` artifact
   of the Windows workflow). It installs WinFsp from WinFsp's own MSI if it is
   not there, then `xs-mount.exe`, `xs-mount-tray.exe` and `xs-fs.exe` in
   `C:\Program Files\xs-mount`, a Start menu entry, and, if ticked, the tray
   app at login and xs-mount on `PATH`. Uninstalling leaves WinFsp, the
   settings, the cache and the log.
2. Set up key-based ssh to the server (`ssh-keygen`, then add the key to the
   server's `~/.ssh/authorized_keys`), and check that `ssh HOST true` runs
   without a prompt: xs-mount runs ssh with `BatchMode=yes`, so a login that
   needs a password fails instead of hanging. Windows 10 and 11 include
   `ssh.exe` (Settings > System > Optional features > OpenSSH Client).
3. Put `xs-rs` on the server: `xs-rs --install HOST` from a machine that has
   it, or copy a release binary to `~/.local/bin/xs-rs`.

Then start **xs-mount** from the Start menu. The first time, it writes a
commented settings file (`%APPDATA%\xs-mount\config.toml`) and opens it in
Notepad. Add a mount:

```toml
[[mount]]
name = "roms"
target = "raid:/mnt/raid6/roms"   # HOST:ROOT, HOST as ssh knows it
drive = "R:"
pins = ["PS2", "Nintendo - Gamecube"]
```

and choose *Reload settings* from the icon's menu. `R:` appears in *This PC*
as a network drive, also reachable as `\\xs\roms`. The icon's light is green
when every mount is connected, amber while one starts or reconnects, grey
when one is offline, red when one failed or the settings have a mistake; its
tooltip and menu say which and why, with each mount's cache use and pin
progress. The menu also opens each drive, the settings and the log, and turns
*Start at login* on and off. Balloons say when a server is lost and when it is
back. A mount that cannot start (the network not up yet at login, and no
saved tree) is tried again every 5 s, doubling to a minute.

The settings file is a small TOML: settings above the first `[[mount]]` apply
to every mount, and a mount's own win. Its keys are the long options below
without the dashes, plus `name`, `target`, `drive` and `pins` (a list). Text
in single quotes keeps backslashes as typed (`cache-dir = 'D:\xs-cache'`).
A mistake is reported with its line number.

From a console, `xs-mount` with no arguments makes every mount in the
settings file; `xs-mount roms` or `xs-mount R:` makes one; and a `HOST:ROOT`
mounts something not in the file, with the file's shared settings:

```bat
xs-mount raid:/mnt/raid6/roms R:
```

Ctrl+C unmounts. Options given on the command line override the file:

| Option | Effect |
|---|---|
| `--list` | Print the tree as Windows will show it, and the names that had to change; works on any system, no WinFsp needed |
| `--fill` | Fetch the pinned folders into the disk cache with progress, then exit; works on any system |
| `--diagnose` | Check everything a mount needs, in order, and measure the connection (below) |
| `--start-at-login on\|off` | Start `xs-mount-tray.exe` when this user logs in (the current user's `Run` key, listed in Settings > Apps > Startup), or stop |
| `--config FILE` | The settings file (default `%APPDATA%\xs-mount\config.toml`, or `~/.config/xs-mount/config.toml`) |
| `--log FILE` | Where a mount logs (default `%LOCALAPPDATA%\xs-mount\xs-mount.log`) |
| `--pin PATH` | Keep every file under `PATH` (relative to the served root) on disk: fetched in the background after mounting, never evicted. Repeatable |
| `--cache-dir DIR` | Where caches go, a folder per `HOST:ROOT` inside (default `%LOCALAPPDATA%\xs-mount\cache`, or `~/.cache/xs-mount`) |
| `--cache-size SIZE` | Disk cache limit, such as `50G` (default 20G; `0` turns the disk cache off) |
| `--memory-cache SIZE` | Memory cache limit (default 256M) |
| `--read-ahead MIB` | Largest read-ahead window (default 16; `0` turns it off) |
| `--refresh-seconds N` | Walk the tree again every N seconds (default 300; `0` never) |
| `--timeout N` | Seconds without a reply before the connection counts as lost, and how long calls then wait for it to come back (default 30) |
| `--disk` | Mount as a local disk instead of a network drive |
| `--hide-dot-files` | Mark names starting with a dot hidden |
| `--cache-seconds N` | How long Windows caches file information (default 60) |
| `-e COMMAND` | The remote shell, as for xs-rs (default `ssh`) |
| `--server-cmd CMD` | The server program (default `xs-rs --serve-fs`) |

### When something is wrong

`xs-mount --diagnose` checks, in the order a mount meets them: the settings
file, WinFsp (does the DLL load), ssh (found, and its version) and a key for
it, the login entry and the log (with its last few warnings); then for each
mount, or the one named: connecting, the server, reading the tree (with its
time), the round trip, the server's free space, read throughput (256 MiB of
the largest file, 8 requests in flight), each pin (present, and whether it
fits the cache), the cache folder (used, writable, free space on its drive)
and the saved tree. It exits 1 if anything failed. Against the RAID, through
pipes on the server itself:

```text
roms: raid:/mnt/raid6/roms at R:
  ok    connect       0.00 s
  ok    server        protocol 1, label "roms", reads up to 4096 KiB
  ok    tree          23167 files, 335 folders, 5.0 TiB in 7.0 s; 1 name changed for Windows (--list shows them)
  ok    round trip    0.01 ms (median of 20)
  ok    server space  6.9 TiB free of 12 TiB
  ok    throughput    189.6 MiB/s reading 256 MiB of xbox360/Call.Of.Duty.Advanced.Warfare.tar.zst, 8 requests in flight, 42.0 ms each
  WARN  pin           No Such Folder: nothing on the server here
  ok    cache         ...\raid__mnt_raid6_roms-a12a86ec: 873 KiB of 4.0 GiB used
  ok    saved tree    3.2 MB, from 34 s ago; the drive can mount from it with the server away
```

The log (`%LOCALAPPDATA%\xs-mount\xs-mount.log`, local times, started again
at 10 MiB keeping one old file) records each mount starting, the tree it read,
connections lost and back, refreshes, pin fills, and once a minute when files
were read: blocks from the cache and from the server, and server time per
block (half under, 99% under). Each failed read is logged with its file.

The `xs-fs` tool talks to the same server from any shell, for checks and
benchmarks: `xs-fs raid:/mnt/raid6/roms ls PS2`, `... bench FILE`.

## How it behaves

- **Metadata comes from one walk.** At mount, the whole tree is fetched once
  (23,167 files in 6 to 11 s on the RAID) and every lookup, listing and
  attribute query is answered from memory. The walk is repeated every
  `--refresh-seconds` (and at once when a read finds a file changed), then the
  new tree replaces the old in one step: added files appear, removed ones go.
  Files open across a refresh keep the tree they were opened in.
- **Reads go through a block cache.** Files are read in 1 MiB blocks, from
  memory, then the disk cache, then the server; the blocks of one read are
  fetched in parallel (up to 16), and a block several readers want at once is
  fetched once. Opening a file costs nothing until the first read, so
  Explorer's attribute-only opens are free.
- **Sequential reads are fetched ahead.** When a read starts where the last
  ended, the next blocks are queued for four background fetchers, the window
  doubling from 2 blocks to `--read-ahead`. Random reads, as emulators make
  into disc images, queue nothing.
- **Cached blocks belong to one version of a file,** keyed by its device,
  inode, size and modification and change times. A changed file has a new key,
  so old blocks are never served for it; the refresh drops them. If a read
  reaches the server before the refresh has seen a change, the server's
  answer no longer matches and the read fails with "file invalid" rather than
  mixing versions; the next refresh follows straight away. Blocks already
  cached keep answering for the version the tree shows until then.
- **The disk cache** is one file per block, `DIR/FILEKEY/INDEX`, written
  beside and renamed into place with a checksum after the data, so a block
  written when the power went is detected and fetched again. There is no
  index to damage: the folder is scanned at start, and least recently used
  blocks are evicted past `--cache-size`; after a restart, "recently used"
  means recently written. Pinned files are never evicted, even past the
  limit. One process per cache folder: a mounted drive fills its pins itself,
  so `--fill` is for filling before mounting or from another machine.
- **Read-only.** Every change is refused with "media is write protected", and
  the volume tells Windows it is read-only.
- **Names.** Characters Windows refuses (`" * : < > ? \ |`, control
  characters, a trailing dot or space) are shown as the Unicode private-use
  characters Cygwin and WSL use (`?` is U+F03F); bytes that are not UTF-8 are
  kept as lone surrogates, losslessly. Names that differ only by case get
  `~2`, `~3`... before the extension; the first in byte order keeps its name.
  `xs-mount --list` reports every changed name. In the ROM library exactly one
  name changes: `wii/Ivy the Kiwi? [RIVEXJ].rvz`.
- **The connection is made again when lost.** ssh probes the server every
  15 s (`ServerAliveInterval`), and xs-mount pings an idle connection and
  ends one where a request has waited `--timeout` with nothing arriving, so a
  dead network or a sleeping server is noticed, not waited on forever. Then it
  reconnects in the background, retrying after 1, 2, 4... up to 30 s. Reads
  that need the server wait for the new connection, at most `--timeout` from
  the loss, and files open across it are reopened by path and checked to be
  the same version. A server restart costs a pause.
- **With the server away,** cached and pinned files keep reading and listings
  keep working from memory; reads that need the server fail at once with
  "network unreachable" (only the first after the loss waits). When the
  server returns, the tree is refreshed and pinned folders are topped up.
- **Mounting with the server away.** Each walk is saved beside the disk cache
  (`DIR/tree`, 3 MB for the ROM library). If the server cannot be reached at
  start, the drive mounts from that copy in a fraction of a second, serving
  what is cached, and keeps trying the server.
- **Failed starts say why:** ssh missing (with where to add it on Windows), a
  login that ssh refused (exit 255, its message above), or no `xs-rs` on the
  host (exit 127).

## Decisions

### WinFsp, through bindings of our own (DEC-1)

Options weighed: WinFsp, the Cloud Files API (OneDrive's mechanism), ProjFS,
Dokany, and Samba (SMB). The library has 1,644 files over 1 GiB (up to
27.6 GiB) that emulators read in random order, so whole-file hydration (Cloud
Files, ProjFS) is a poor default; WinFsp gives a real drive letter and range
reads, is mature (rclone and SSHFS-Win use it) and signed. Cloud Files stays a
later option for an offline mode (LTR-2); Samba is the baseline to measure
against (TST-3).

The `winfsp` Rust crate is GPL-3.0, which would make `xs-mount` GPL while the
rest of xsyncv4 is MIT. `xs-mount` instead declares the few WinFsp structures
and calls it needs (`src/winfsp.rs`, checked against the header's size
assertions) and loads `winfsp-x64.dll` at run time the way WinFsp's own
`FspLoad` does. WinFsp's FLOSS exception allows this from MIT-licensed code.
It also means building needs no WinFsp SDK, so the Windows code type-checks
and lints on Linux (`cargo clippy --target x86_64-pc-windows-msvc`).

### Read-only, over ssh first

Emulators keep saves and memory cards in their own folders, so the drive needs
no writes to be useful; writes are LTR-1. ssh gives authentication,
encryption and the existing `xs-rs --install` path for free; a direct TCP mode
for the LAN (NET-4) waits for measurements showing ssh is the bottleneck.

### Crate layout (DEC-2)

| Crate | Builds on | Holds |
|---|---|---|
| `xs-wire` | all | frames, integers, strings |
| `xs-fs` | all; server Unix only | protocol, client, server, `xs-fs` tool |
| `xs-mount` | all; mounting Windows only | names, tree, attributes, the volume core, WinFsp adapter, `xs-mount` |
| `xs-rs` | Linux, macOS | gains `--serve-fs` |

Everything `xs-mount` answers is decided in `volume.rs`, which has no Windows
code and is tested on Linux against a real server in-process;
`winfsp.rs` only translates to and from C.

## Measurements

Reading one 3.1 GiB `.rvz` on the server itself, through pipes (`xs-fs bench`,
1 MiB requests):

| Source | Depth 1 | Depth 8 |
|---|---|---|
| RAID, not in page cache | 212 MiB/s | 292 MiB/s |
| Page cache | 1,448 MiB/s | 1,524 MiB/s |
| Page cache, through fakessh | | 1,563 MiB/s |

`cat` of the same uncached file: 212 MiB/s. The protocol is not the limit;
several reads in flight help the RAID.

Filling the disk cache on the server itself (`xs-mount --fill`, through
pipes, cache on the home disk): two pins of 11 files and 2.36 GiB took 21.0 s
from empty, about 8 s of it the walk, so about 200 MB/s; a second fill found
every block on disk and took 4.1 s, the walk alone. Sampled blocks matched the
source byte for byte.

Killing the server process during a fill (`kill -9` on `xs-rs --serve-fs`
with 230 of 1,196 blocks on disk) cost a pause: the link reconnected, the
blocks in flight were fetched again, and the fill finished with every
block. Still to measure: real ssh across the LAN (`--diagnose` from the
Windows PC gives the number), and game load times against Samba (TST-3).
