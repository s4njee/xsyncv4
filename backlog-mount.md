# xs mount — a Windows drive for a Linux tree

Planned 2026-12-07. This backlog makes a directory on a Linux machine appear on
Windows as an ordinary drive letter in Explorer, served by xs. The first user is
a 5 TB game library on a RAID (`/mnt/raid6/roms`) that a Windows PC's emulators
should open as if it were local. SMB and NFS are the usual answers, and the
reason for this work is to do better than them on this job. The plan is a
read-only filesystem built on **WinFsp**, fed by a new request/response mode of
`xs-rs`, with a local cache.

The product questions:

> Can a Windows user open `R:\PS2\Game.iso` from an emulator, and have it start
> about as fast as from a local disk the second time, without copying the
> library to the PC first?
>
> Does the drive behave like a local one in Explorer: browsing 23,000 files
> without stalls, sizes and dates right, never hanging when the server is away?

## Target experience

- After a one-time install (WinFsp and `xs-mount.exe`), the user runs
  `xs-mount R: raid:/mnt/raid6/roms`, or the tray app does it at login. `R:`
  shows up in *This PC* with a label and free space, like any other drive.
- Browsing is instant: the whole tree's metadata arrives once at mount time and
  is answered locally after that.
- Opening a file costs one round trip. Reads fetch only the ranges a program
  asks for, read ahead when the access looks sequential, and land in an on-disk
  cache, so a second launch of the same game reads locally.
- A folder can be pinned ("keep this console's library on this PC"), which
  fills the cache ahead of time and makes it readable when the server is off.
- The drive is read-only. Emulators keep saves and memory cards in their own
  folders, so writing waits for a later epic.

## Why WinFsp

| Option | In Explorer | Reads | Verdict |
|---|---|---|---|
| **WinFsp** user-mode filesystem | A drive letter or `\\xs\...` path; every program sees plain files | Any byte range, on demand | **Chosen.** Mature (rclone, SSHFS-Win), signed driver, Rust bindings (`winfsp` crate). One-time install. |
| Cloud Files API (OneDrive's) | A sidebar folder with cloud and check icons | A file is copied locally as it is read | Later, as an optional offline mode (LTR-2). 1,644 files over 1 GiB, up to 27.6 GiB, make whole-file hydration a poor default. |
| ProjFS | Files turn into local copies once touched | Whole file | No. |
| Dokany | Drive letter | On demand | Works, but slower and less maintained than WinFsp. |
| Samba (SMB) | Mapped network drive | On demand | The baseline to beat on the LAN (TST-3). No offline cache, no pinning, awkward over the internet. |

## Starting point

- **xs-rs** (`rs/`) is a Rust rsync replacement: the `xs-wire` crate holds the
  frame format (a 5-byte header: `u32` length and a type byte), LEB128 integers
  and strings; `xs-rs` holds the client and `--server`. A connection is the
  stdin and stdout of a server started through ssh. Both crates have no
  external dependencies.
- xs-rs's protocol moves whole trees: the sender walks, the receiver asks for
  what it needs, data streams one way. A mount needs the opposite shape: many
  small, independent requests in flight at once, each answered by ID.
- xs-rs is Linux and macOS only (it calls libc throughout), so the Windows side
  must be a separate crate that shares only the portable pieces.
- The library: 5.0 TB in 23,167 files under 28 top-level folders. 5,366 files
  are under 1 MiB, 16,157 between 1 MiB and 1 GiB, 1,644 over 1 GiB. 538 files
  (443 GiB) are `.zst`-compressed, which no emulator reads directly (LTR-3).

## Layout

| Crate | Platforms | Holds |
|---|---|---|
| `xs-wire` | all | Frames, integers, strings (existing) |
| `xs-fs` | all, server part Unix only | The mount protocol, the multiplexed client library, the server, and the `xs-fs` test tool |
| `xs-rs` | Linux, macOS | Gains `--serve-fs ROOT`, so a host with xs-rs installed (`xs-rs --install HOST`) can serve a mount |
| `xs-mount` | Windows | The WinFsp filesystem, cache, tray app |

## Definition of done for the first usable mount

Slices 1 and 2 below: a Windows PC mounts the RAID read-only over ssh as a
drive letter, Explorer browses it without stalls, emulators run games from it,
and a dropped connection makes calls fail fast instead of hanging Explorer.

---

## E0 — Decisions

### DEC-1 — WinFsp, read-only, over ssh first · P0 · S

**Why:** the choice of driver shapes every later story.

**Scope:** record the comparison above, the read-only decision and the
transport plan (ssh first, direct TCP later) in `docs/mount.md`.

**Done when:** the decision record is in `docs/` and this backlog links it.

**Progress (2026-12-07). Done.** [docs/mount.md](docs/mount.md). One addition:
`xs-mount` uses its own WinFsp declarations and loads the DLL at run time,
instead of the GPL-3.0 `winfsp` crate, so xsyncv4 stays MIT and the Windows
code builds without the WinFsp SDK.

### DEC-2 — Crate layout · P0 · S

**Why:** the Windows client must build without xs-rs's Unix code.

**Scope:** the `xs-fs` crate depends only on `xs-wire` and std. Its server
module is `cfg(unix)`. `xs-mount` depends on `xs-fs` and the WinFsp bindings.

**Done when:** `cargo check -p xs-fs --target x86_64-pc-windows-msvc` passes.

**Progress (2026-12-07).** `rs/xs-fs` depends only on `xs-wire` and std; the
server and its `statvfs` call are `cfg(unix)`. `cargo check -p xs-fs --lib
--bins --target x86_64-pc-windows-msvc` and clippy for that target pass.
**Done** with WIN-1's workflow.

---

## E1 — Remote filesystem protocol and Linux server

Everything here builds and tests on Linux, before any Windows work.

### SRV-1 — Written protocol specification · P0 · S

**Why:** the Windows client, a future FUSE client and other servers need a
reference that is not the source.

**Scope:** `docs/mount-protocol.md`: transport, frames, handshake, request and
reply layout, every operation, status codes, attribute encoding, path rules,
concurrency and ordering guarantees, and versioning.

**Done when:** the document describes every byte the server sends and accepts,
and the tests cover each operation it lists.

**Progress (2026-12-07). Done.** [docs/mount-protocol.md](docs/mount-protocol.md).

### SRV-2 — Protocol codec · P0 · M

**Why:** both sides must agree on one encoding, tested on its own.

**Scope:** an `xs_fs::proto` module on top of `xs-wire`'s frames and integers:
hellos, requests, replies, attributes, entries and status codes, with encode
and decode for each, and refusal of truncated, trailing or out-of-range input.

**Done when:** every message round-trips in unit tests, and malformed payloads
decode to errors rather than panics.

**Progress (2026-12-07). Done.** `xs_fs::proto`, with unit tests for every
message, every truncated prefix of an attribute record, out-of-range values,
and requests that keep their ID when only their arguments are bad.

### SRV-3 — Handshake and versioning · P0 · S

**Why:** a mount client must never misread a different program's stream.

**Scope:** a distinct magic (`XSFS\x01`), so neither xs's own HELLO nor stray
shell output is mistaken for it. A protocol version and feature bits. The
server's hello carries its read size limit and a volume label. A mismatch gets
a FATAL frame with a readable message, not a hang.

**Done when:** tests cover a good handshake, a version mismatch and a server
that cannot open its root.

**Progress (2026-12-07). Done.** Tests in `xs-fs/tests/protocol.rs` also cover
an xs HELLO sent to the mount server and a client that leaves before its
hello.

### SRV-4 — Metadata operations · P0 · M

**Why:** Explorer and emulators stat and list constantly.

**Scope:** `STAT`, `READDIR` (sorted, with attributes, so a listing needs no
follow-up stats), `WALK` (a whole subtree in pages, which seeds the client's
metadata cache in one exchange: 23k entries in a handful of frames) and
`STATFS` (total, free and available bytes, for Explorer's drive bar).
Attributes carry kind, size, permissions, device and inode (Windows file IDs),
and modification, access, change and birth times at nanosecond precision.

**Done when:** tests compare every field with what the local filesystem
reports, and walk a tree large enough to span several pages.

**Progress (2026-12-07). Done.** Against the real library, `xs-fs tree` walks
all 23,167 files and 335 directories (5.0 TiB) in 6.2 s with a cold metadata
cache on the RAID.

### SRV-5 — Open, read, close · P0 · M

**Why:** reads are the hot path for game loading.

**Scope:** `OPEN` returns a handle and the file's attributes in one round trip.
`READ` takes a handle, offset and length (up to the server's limit, 4 MiB) and
returns the bytes, short at end of file. Reads use positioned I/O (`pread`), so
one handle serves many concurrent requests. A worker pool answers requests in
any order, so a slow seek on one file never blocks another. `CLOSE` frees the
handle. Handles are limited per connection.

**Done when:** tests read at arbitrary offsets, past the end, from many threads
at once, and check that a closed or unknown handle is refused.

**Progress (2026-12-07). Done.** 16 threads read random ranges of one handle
in the tests. On the RAID, a 3.1 GiB `.rvz` reads byte-exact by range.

### SRV-6 — Paths stay inside the served root · P0 · S

**Why:** a mount of `/mnt/raid6/roms` should show that tree and nothing else.
(The ssh user can already run anything; this is about correct behaviour, not a
security boundary.)

**Scope:** paths are relative, `/`-separated bytes. `..`, `.`, empty
components, leading or trailing `/` and NUL are refused. Symlinks are followed
only when their target is inside the root; others are left out of listings and
refused when named. Walks do not loop through symlinked directories.

**Done when:** tests cover each refused form, an inside link, an outside link
and a symlink loop.

**Progress (2026-12-07). Done.** A non-UTF-8 name is listed and opened by its
bytes too.

### SRV-7 — Errors with portable codes · P0 · S

**Why:** the Windows side maps each failure to an `NTSTATUS`; it needs to know
which failure it was.

**Scope:** not found, not a directory, is a directory, access denied, bad
handle, invalid request, I/O error, too many handles, unsupported operation.
Each error reply also carries the server's message. An unknown operation gets
"unsupported" with its request ID, so newer clients can probe older servers.

**Done when:** tests produce each code.

**Progress (2026-12-07).** Tests produce every code except `Io`, which needs a
failing disk; the mapping from `io::ErrorKind` is in `server.rs`.

### SRV-8 — Multiplexed client library · P0 · M

**Why:** WinFsp calls the filesystem from a pool of threads; each call must be
able to wait for its own reply while others are in flight.

**Scope:** `xs_fs::Client`: connect over any reader and writer, or spawn a
command (ssh) and use its pipes. One reader thread hands each reply to its
caller by ID. Every method is callable from many threads. When the connection
ends, every waiting call fails at once with the reason. Portable: builds for
Windows.

**Done when:** tests drive many concurrent calls through one client, and a
dropped connection fails pending calls instead of hanging them.

**Progress (2026-12-07). Done.** `xs_fs::Client` (`connect`, `spawn`, `ping`,
`statfs`, `stat`, `read_dir`, `walk`, `open`, `read`, `read_into`, `close`,
`shutdown`). Tests include a fake server that answers three reads last-first
and one that dies mid-request. Builds for Windows.

### SRV-9 — `xs-rs --serve-fs` and the `xs-fs` tool · P0 · S

**Why:** the server must be on the hosts that already run xs-rs, and the
protocol must be usable from a shell before Windows exists.

**Scope:** `xs-rs --serve-fs ROOT` serves on stdin/stdout, as `--server` does.
The `xs-fs` binary connects to `HOST:ROOT` through ssh (`-e`, `$XSYNC_RSH`,
`$RSYNC_RSH`) or to a local root, and offers `ping`, `df`, `stat`, `ls`,
`tree`, `cat` and `bench`. `xs-fs serve ROOT` is a server too, for tests and
for hosts without xs-rs.

**Done when:** tests run the tool through `tests/fakessh.sh` against both
servers.

**Progress (2026-12-07). Done.** `xs-fs/tests/cli.rs` runs every command
locally and through fakessh and requires the same output;
`xs-rs/tests/serve_fs.rs` drives `xs-rs --serve-fs` directly and through
fakessh. A server that already sent its reason in FATAL does not print it again,
so a refused root is reported once.

### SRV-10 — File identity for cache validation · P1 · S

**Why:** a cached block is only good while the file is unchanged.

**Scope:** attributes carry device, inode, size and modification and change
times, which together identify a version of a file. `OPEN` returns them, so a
client can drop cached blocks of a file that changed since it cached them.

**Done when:** a test replaces a file between two opens and sees different
identity values.

**Progress (2026-12-07). Done.** `Attrs::same_version` compares them; the test
also checks that an open handle keeps reading the file it opened.

### SRV-11 — Throughput benchmark · P1 · S

**Why:** "faster than SMB" needs numbers.

**Scope:** `xs-fs bench` reads a file with N requests in flight and reports
MiB/s and the request latency; a benchmark script runs it locally, over
fakessh and over real ssh to the RAID, at several depths and request sizes.

**Done when:** results are recorded in `docs/mount.md`, with the depth and
request size the client should default to.

**Progress (2026-12-07).** `xs-fs bench` exists. First numbers, on the server
itself through pipes, reading the 3.1 GiB file above:

| Source | Depth 1 | Depth 8 |
|---|---|---|
| RAID, not in page cache (1 MiB requests) | 212 MiB/s | 292 MiB/s |
| Page cache (1 MiB requests) | 1,448 MiB/s | 1,524 MiB/s |
| Page cache, through fakessh | | 1,563 MiB/s |
| `cat` of the same file, uncached | 212 MiB/s | |

The protocol is not the limit; the disks are, and several reads in flight help
them. Remaining: real ssh across the LAN, and `docs/mount.md`.

---

## E2 — Windows filesystem (WinFsp)

### WIN-1 — Build the client side for Windows · P0 · S

**Scope:** `xs-fs`'s client and tool build for `x86_64-pc-windows-msvc`; a CI
job checks it on a Windows runner.

**Done when:** CI builds `xs-fs.exe` and runs `xs-fs ping` against a server
over ssh to a Linux service container (or a loopback ssh on the runner).

**Progress (2026-12-07).** `.github/workflows/xs-mount-windows.yml` builds
`xs-fs.exe` and `xs-mount.exe` with MSVC on `windows-2025`, runs the unit
tests and clippy, installs WinFsp and checks its DLL is where `xs-mount` looks,
and uploads both executables as an artifact. Not yet run: it starts once the
branch is pushed. Remaining: `xs-fs ping` against a real server (with TST-2).

### WIN-2 — Read-only WinFsp filesystem · P0 · L

**Scope:** the `xs-mount` crate on the `winfsp` bindings: volume info, security
by name, open, get file info, read directory with markers, read, close, and
refusing every write with `STATUS_MEDIA_WRITE_PROTECTED`. Metadata comes from
the WALK snapshot (CCH-1); reads go to `Client::read`.

**Done when:** `xs-mount R: host:/path` shows the tree in Explorer, `copy` and
`fc /b` match the server's bytes, and an emulator boots a game from the drive.

**Progress (2026-12-07).** Written, not yet run on Windows. `rs/xs-mount`:
`volume.rs` answers every call (lookup, open, read, directory listings with
markers, volume information) and is tested on Linux against a real server;
`winfsp.rs` declares WinFsp's structures (checked against the header's size
assertions), loads the DLL at run time, and implements get volume info, get
security by name, open, close, cleanup, read, flush, get file info, get
security and read directory, and refuses the rest with
`STATUS_MEDIA_WRITE_PROTECTED`. Server handles are opened at the first read,
so attribute-only opens cost no round trip. The command is
`xs-mount HOST:ROOT [DRIVE]` (argument order differs from the scope above).
Remaining: run it on the Windows PC; the done-when checks.

### WIN-3 — Names Windows cannot represent · P0 · M

**Why:** Linux allows names Windows refuses: `:` `*` `?` `"` `<` `>` `|`,
trailing dots and spaces, reserved names (`CON`, `NUL`...), names that differ
only by case, and bytes that are not UTF-8.

**Scope:** map forbidden characters to the Unicode private-use range as Cygwin
and WSL do, and back; suffix case-colliding names deterministically; decode
non-UTF-8 bytes losslessly. Lookups are case-insensitive, as Windows programs
expect.

**Done when:** a test tree of every awkward name lists in Explorer and opens.

**Progress (2026-12-07).** `names.rs` and `tree.rs`, with unit tests for each
rule; case-colliding names become `name~2.ext` (first in byte order keeps the
name). Reserved device names (`CON`, `NUL`...) are not mapped yet.
`xs-mount --list` on the ROM library: one name changes,
`wii/Ivy the Kiwi? [RIVEXJ].rvz`. Remaining: the Explorer check.

### WIN-4 — Attributes, times and IDs · P0 · S

**Scope:** sizes, allocation size, the four Windows times from the server's
times, `FILE_ATTRIBUTE_READONLY` on every file, hidden for dot-files (an
option), file IDs from device and inode, and a security descriptor granting
read and execute to everyone.

**Done when:** Explorer's Properties and `dir /T:C /T:W` show the server's
values.

**Progress (2026-12-07).** `info.rs`: FILETIMEs from the server's times
(creation from the birth time, else the modification time), read-only on
files only, sizes rounded up to 4 KiB clusters, file IDs from inode and
device, hidden dot-files as an option, and a descriptor giving everyone read
and execute (`O:BAG:BAD:P(A;;FRFX;;;WD)`). Remaining: the Windows check.

### WIN-5 — Drive letter, folder or UNC path · P1 · M

**Scope:** mount on a drive letter, an empty NTFS folder, or through the WinFsp
launcher as `\\xs\host\path`, which also makes it work with Explorer's *Map
network drive* and `net use`.

**Progress (2026-12-07).** Mounts as a network drive with the UNC prefix
`\\xs\LABEL` by default (`--disk` for a local disk), at a given drive letter
or folder, or the next free letter. The launcher and *Map network drive* are
still to do.

**Done when:** each form works and survives log-off and log-on.

### WIN-6 — Explorer behaviour on a big library · P1 · M

**Why:** Explorer reads files to draw thumbnails and read metadata; on a
network drive that can mean reading gigabytes just to show a folder.

**Scope:** measure what Explorer reads when browsing folders of disc images,
then limit it: answer such probes from the cache, cap them, or mark files
`FILE_ATTRIBUTE_OFFLINE` / `RECALL_ON_DATA_ACCESS` where that stops the reads
without breaking emulators.

**Done when:** opening any folder of the library in Explorer reads under 1 MiB
per file from the server.

### WIN-7 — Errors as NTSTATUS · P0 · S

**Scope:** map each protocol status to its `NTSTATUS`; a lost connection
becomes `STATUS_NETWORK_UNREACHABLE` or `STATUS_DEVICE_NOT_READY`, returned at
once.

**Done when:** tests check the mapping, and pulling the network cable never
leaves an Explorer window hung.

**Progress (2026-12-07).** `status.rs` maps every protocol status; a closed
connection is `STATUS_NETWORK_UNREACHABLE` at once, tested with a server that
dies after the walk. A connection that stalls without closing still blocks
until NET-2 adds timeouts.

---

## E3 — Performance and caching

### CCH-1 — Metadata cache from one walk · P0 · M

**Scope:** at mount, WALK the root into an in-memory tree; answer every lookup,
listing and stat from it. Refresh on a timer and when a directory is opened
after its entry expired; a READDIR replaces one directory's entries.

**Done when:** browsing the whole library in Explorer sends no requests after
the initial walk, and a file added on the server appears within the refresh
interval.

**Progress (2026-12-07).** The tree is built from one walk at mount and
answers everything after it (6 to 11 s for the library). Remaining: refresh.

**Progress (2026-12-08).** Refresh is a whole new walk, every
`--refresh-seconds` (300 by default) and at once when a read found a file
changed; the new tree is swapped in under a lock, and open files keep the tree
they were opened in. It reports added, changed and removed files. Not done:
the per-directory READDIR on expiry; at 8 s a walk every five minutes is
cheap enough that it may never be needed. Remaining: the Explorer check.

### CCH-2 — Read-ahead and request pipelining · P0 · M

**Scope:** detect sequential access per handle and keep several reads in
flight ahead of it; merge small reads into the server's preferred size;
coalesce duplicate in-flight reads of the same block.

**Done when:** reading a large file sequentially reaches at least 90% of the
link's throughput (SRV-11 baseline).

**Progress (2026-12-08).** `fetch.rs`: reads are cut into 1 MiB blocks, the
blocks of one read fetched in parallel (up to 16); a block already in flight
is waited for, not fetched again (tested with eight readers, one fetch). A
read that starts where the last ended doubles a per-file window from 2 blocks
up to `--read-ahead` (16) and queues the blocks after it for four background
workers; a random read resets it. Remaining: the throughput check across the
LAN against SRV-11.

### CCH-3 — Persistent block cache · P0 · L

**Scope:** an on-disk cache of fixed-size blocks keyed by file identity
(SRV-10) and offset, with a size limit, LRU eviction, crash-safe metadata and a
configurable location. Reads that hit the cache never touch the network.

**Done when:** a second launch of the same game sends no READ requests, and
the cache recovers after the PC is switched off mid-write.

**Progress (2026-12-08).** `blocks.rs`: a memory LRU (256 MiB) in front of a
disk cache of one file per block, keyed by a hash of the file's version
(device, inode, size, mtime, ctime) and the block index. Blocks are written to
`tmp` and renamed into place with an 8-byte checksum after the data; a short
or damaged block is dropped and fetched again, and there is no index file to
corrupt (the folder is scanned at start). Default location
`%LOCALAPPDATA%\xs-mount\cache\<target>`, limit 20 GiB. Tests: a second read
fetches nothing; reads still work from disk after the connection is shut
down, and in a new volume over the same cache. Limits: LRU order after a
restart is write order; two processes on one cache folder are safe (the
checksum and length check) but do not coordinate eviction. Remaining: the
power-off check on Windows.

### CCH-4 — Pinned folders · P1 · M

**Scope:** pin a folder (from the CLI, and later an Explorer context menu) to
fetch it fully into the cache and exempt it from eviction; show progress.

**Done when:** a pinned folder stays fully readable with the server off.

**Progress (2026-12-08).** `--pin PATH` (repeatable): the mount fills pinned
files in the background after mounting and again after each refresh;
`xs-mount --fill --pin ...` does it in the foreground with progress and exits,
on any OS. Pinned blocks are exempt from eviction, even past the limit. The
test fills a pin larger than the cache, reads another file to force eviction,
shuts the server down and reads the pinned files whole. On the RAID: 2.36 GiB
in 21 s from empty, 4.1 s (the walk alone) when already filled. Remaining:
the Explorer context menu (E5).

### CCH-5 — Invalidation when files change · P1 · S

**Scope:** on open and on refresh, compare identity; drop cached blocks of a
changed file.

**Done when:** a test replaces a file on the server and the client reads the
new bytes.

**Progress (2026-12-08).** Done. Blocks are keyed by file version, so a new
version never meets old blocks; a refresh also drops the old version's blocks.
When a server open finds the file no longer matches the tree, the read fails
with `STATUS_FILE_INVALID` (never mixed versions) and the volume is marked
stale, which triggers a refresh. Tested: changed, added and removed files
after a refresh, and the stale path.

---

## E4 — Connection

### NET-1 — ssh through Windows' OpenSSH · P0 · S

**Scope:** spawn `ssh.exe` (built into Windows 10 and 11) with key-based
login, `BatchMode`, keepalives; the remote command is `xs-rs --serve-fs ROOT`.
Clear errors when ssh is missing, the key is refused, or the host has no xs-rs.

**Done when:** a mount works from a clean Windows install with only an ssh key.

**Progress (2026-12-08).** When the remote shell is ssh, xs-mount adds
`BatchMode=yes`, `ServerAliveInterval=15` and `ServerAliveCountMax=3` after
any options given with `-e` (ssh keeps the first value, so the user's win).
A failed start says why from the exit status: ssh not found (on Windows, with
where to add the OpenSSH client), 255 from ssh (login refused or host not
reached; ssh's own message is shown above it), 127 (no server program on the
host, with `xs-rs --install`), 126. Checked with real ssh for an unknown host
and a refused login; tests cover each case. Remaining: the clean Windows
install.

### NET-2 — Keepalive and reconnect · P0 · M

**Scope:** ping on idle; reconnect with backoff when the connection drops;
reopen handles transparently by path and identity; fail calls that cannot wait.

**Done when:** restarting sshd on the server while a game runs causes at most a
stall, not a crash or a broken drive.

**Progress (2026-12-08).** `Client::watch` ends a connection when a request
has waited `--timeout` (30 s) with no frame arriving, killing the ssh process,
and pings after 15 s idle so a dead link is found before it is needed.
`link.rs` reconnects in the background with backoff (1 s doubling to 30 s);
each connection is a generation, and server handles from an older one are
reopened by path and checked against the tree's version. A fetch whose
connection drops is retried once on the new one. Calls wait for a reconnect
only within `--timeout` of the loss, then fail at once until it is back.
After a reconnect the tree is refreshed and pins topped up. Tests: a stalled
server, idle probing, a dropped connection mid-file, a server that stays
away. On the RAID: `kill -9` of the server during a 1.17 GiB fill, and the
fill completed. Remaining: sshd restart during a game on Windows.

### NET-3 — Offline behaviour · P1 · S

**Scope:** with the server unreachable, cached and pinned files stay readable,
listings come from the metadata cache, and other reads fail fast.

**Done when:** a pinned game launches with the server off.

**Progress (2026-12-08).** Cached and pinned files read with the connection
gone, listings come from the tree, and uncached reads fail at once with
"network unreachable" (tested). Remaining: launching a game on Windows, and
a stalled rather than closed connection (NET-2).

**Progress (2026-12-08, E4).** Stalls are handled (NET-2). Each walk is saved
beside the disk cache (`snapshot.rs`: checksummed, renamed into place); when
the server cannot be reached at start, the volume loads from it (0.1 s for the
library's 3 MB), marked stale, and the link keeps trying; the first
connection refreshes it. Tested, and checked from the CLI against an
unreachable host. Remaining: launching a pinned game on Windows with the
server off.

### NET-4 — Direct TCP on the LAN · P2 · M

**Why:** ssh's encryption costs CPU and caps a single stream; on a home LAN
plain TCP with a shared-secret handshake may be enough and faster.

**Scope:** `xs-rs --serve-fs --listen ADDR` with an authentication key, and
the client side. Measured against ssh before it is offered.

**Done when:** benchmarks show the gain, and an unauthenticated client gets
nothing.

**Status (2026-12-08).** Not started, by its own rule: it waits for ssh to be
measured across the LAN from the Windows PC (CCH-2's throughput check). If
ssh reaches the link's speed there, this story closes unbuilt.

---

## E5 — Windows app

### APP-1 — `xs-mount` command and configuration · P0 · S

**Scope:** `xs-mount DRIVE HOST:ROOT [options]` and a TOML file listing mounts,
cache size and location, and pins.

**Done when:** the RAID mounts from the settings file alone, and a mistake in
it is reported with its line.

**Progress (2026-12-08).** `config.rs` reads a TOML subset (strings both
ways, numbers, booleans, lists, comments, `[[mount]]` tables) from
`%APPDATA%\xs-mount\config.toml`. Settings above the first mount apply to
all; the keys are the long options' names, set through one function
(`settings.rs`) for the file and the command line alike, so options override
the file. `xs-mount` alone makes every mount; a name or a mount's drive picks
one; `HOST:ROOT` still works, with the file's shared settings; the drive may
come before or after. `--cache-dir` is now a folder of caches, one per
target. Mistakes name their line (unknown keys and sections, a missing
target, two mounts with one name or drive, a `\` escape that is really a
Windows path). Checked on the RAID: `--list`, `--fill R:` (pins from the
file) and `--diagnose` from a settings file. Remaining: a mount on Windows.

### APP-2 — Tray app and start at login · P1 · M

**Scope:** a tray icon showing each mount's state (connected, reconnecting,
offline), cache usage, and pin progress; mounts at login.

**Done when:** after a reboot the drive is there without a console window, and
unplugging the network shows in the icon.

**Progress (2026-12-08).** `xs-mount-tray.exe` (a GUI program, so no console
at login) makes every mount in the settings file through `app.rs`, which the
console uses too: connect, read the tree or load the saved one, mount, then
look after it (the E3/E4 refresh and pin loop, moved out of `main.rs`). The
tray retries a mount that cannot start, after 5 s doubling to a minute; the
console reports it. The icon is drawn at the system's small-icon size
(`icon.rs`): a network drive with a light, green, amber, grey or red for the
worst mount. Tooltip and menu give each mount's state, cache use and pin
progress, open the drive, the settings (written as a commented example on
first run) and the log, reload the settings, toggle start at login (the
user's `Run` key; also `xs-mount --start-at-login on|off`), and unmount and
quit. Balloons on a lost or returned server. One instance per user; the icon
is added again if Explorer restarts. Tests cover the runner (start, retry,
fail, stop, reports) and the icon; the Win32 code is checked by clippy and
run in CI with `--quit-after`. Remaining: a reboot and a pulled cable on
the PC.

### APP-3 — Installer · P1 · M

**Scope:** one installer that installs WinFsp (its MSI, unchanged) if missing,
then `xs-mount.exe`, a Start menu entry and the login task.

**Done when:** a clean Windows install gets a working drive from the
installer, an ssh key and a settings file.

**Progress (2026-12-08).** `rs/xs-mount/installer/xs-mount.iss` (Inno Setup
6): installs WinFsp 2.2's MSI, carried inside and pinned in CI by its
SHA-256, before anything else when WinFsp is missing (stopping with the
msiexec code if it fails); then the three programs in Program Files, a Start
menu entry, and as ticked the login entry (written as the user who ran the
installer) and `PATH`. Uninstalling stops the tray app and removes the login
entry and the `PATH` entry, and leaves WinFsp. The Windows workflow builds it,
installs it silently on a runner without WinFsp, checks the files, WinFsp,
the login entry, `--diagnose` and the tray icon, uninstalls it and checks
what is left, and keeps the installer as an artifact. Remaining: the clean
install on the PC (NET-1's check too).

### APP-4 — Diagnostics · P1 · S

**Scope:** a log file with request timings and errors, and
`xs-mount --diagnose` that checks ssh, the server, WinFsp and the cache.

**Done when:** each failure the earlier epics name (no ssh, a refused key, no
xs-rs, no WinFsp, an unreachable host, a full cache drive) shows up in
`--diagnose` with what to do.

**Progress (2026-12-08).** `log.rs` writes `%LOCALAPPDATA%\xs-mount\xs-mount.log`
(local times, started again at 10 MiB keeping one): mounts, trees read,
connections lost and back, refreshes, pin fills, and a summary each minute
with reads: blocks from cache and server, MiB, and server time per block
(half under, 99% under, from a log2 histogram kept by `fetch.rs`), plus each
failed read with its file. `--diagnose` (`diagnose.rs`) checks the settings,
WinFsp, ssh and its version, an ssh key, the login entry and the log's last
problems; then per mount: connect (with E4's hints), server, tree time, round
trip, server space, throughput (256 MiB of the largest file, 8 in flight,
through `xs_fs::bench`, which `xs-fs bench` now shares), pins (present, and
whether they fit the cache), the cache folder (used, writable, free space)
and the saved tree; it exits 1 on a failure. On the RAID through pipes: tree
7.0 s, 0.01 ms round trip, 136 to 190 MiB/s from the RAID. From the Windows
PC its throughput line is the LAN measurement NET-4 waits for.

---

## E6 — Verification

### TST-1 — Protocol tests on Linux · P0 · S

Unit tests of the codec, in-process server and client tests, and tests of the
tool through fakessh, in the existing `cargo test` run.

### TST-2 — Windows CI with WinFsp · P1 · M

A Windows runner installs WinFsp, mounts a test tree served from a Linux
container or WSL, and runs file-level checks (listings, reads, names, errors).

### TST-3 — Load times against Samba · P1 · M

On the real LAN: time a set of games to their title screen (PCSX2, Dolphin,
xemu, RetroArch) from local SSD, Samba, the xs mount cold, and the xs mount
cached. The numbers go in `docs/mount.md`.

### TST-4 — Soak test · P2 · S

A day of random reads and listings under fault injection (dropped connections,
server restarts), with no leaked handles and no wrong bytes.

---

## E7 — Later

### LTR-1 — Writes · P2 · L

Create, write, rename and delete, for save files kept next to games. Needs a
write-back or write-through policy and conflict rules.

### LTR-2 — Cloud Files offline mode · P2 · L

A OneDrive-style sync root using the built-in Cloud Files API, for users who
prefer "always keep on this device" over a drive letter.

### LTR-3 — Compressed files shown decompressed · P2 · M

Present `Game.iso.zst` as `Game.iso`. Cheap only for seekable zstd (independent
frames with a seek table); others would need decompression from the start or a
cached decompressed copy.

### LTR-4 — FUSE client for Linux and macOS · P2 · M

The same client library behind FUSE, so the mount works on other machines too.

---

## Delivery slices

1. **Protocol and server (E1)**, testable on Linux alone.
2. **First mount:** DEC-1, DEC-2, WIN-1, WIN-2, WIN-3, WIN-4, WIN-7, CCH-1,
   NET-1, APP-1. A drive letter on the PC, browsing from cache, reads on demand.
3. **Fast and dependable:** CCH-2, CCH-3, NET-2, WIN-6, SRV-11, TST-3.
4. **Everyday use:** CCH-4, CCH-5, NET-3, WIN-5, APP-2, APP-3, APP-4, TST-2.
5. **Later (E7)**, NET-4 and TST-4.

## Rules for every story

- The server never writes, renames or deletes anything under its root.
- Nothing hangs: every client call either completes or fails with a reason.
- Protocol changes update `docs/mount-protocol.md` and bump the version or add
  a feature bit.
- `cargo test`, `cargo clippy -- -D warnings` and `cargo fmt --check` pass for
  the workspace.
