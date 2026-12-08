# xs mount: a Linux tree as a Windows drive

`xs-mount` shows a directory served by `xs-rs --serve-fs` as a read-only drive
letter on Windows. The plan is [backlog-mount.md](../backlog-mount.md); the wire
protocol is [mount-protocol.md](mount-protocol.md).

## Using it

On the Windows PC, once:

1. Install [WinFsp](https://winfsp.dev/rel/) (2.0 or later).
2. Set up key-based ssh to the server (`ssh-keygen`, then add the key to the
   server's `~/.ssh/authorized_keys`). Windows 10 and 11 include `ssh.exe`.
3. Put `xs-rs` on the server: `xs-rs --install HOST` from a machine that has
   it, or copy a release binary to `~/.local/bin/xs-rs`.

Then:

```bat
xs-mount raid:/mnt/raid6/roms R:
```

`R:` appears in *This PC* as a network drive named after the served folder,
also reachable as `\\xs\roms`. Ctrl+C in the window unmounts it. Options:

| Option | Effect |
|---|---|
| `--list` | Print the tree as Windows will show it, and the names that had to change; works on any system, no WinFsp needed |
| `--disk` | Mount as a local disk instead of a network drive |
| `--hide-dot-files` | Mark names starting with a dot hidden |
| `--cache-seconds N` | How long Windows caches file information (default 60) |
| `-e COMMAND` | The remote shell, as for xs-rs (default `ssh`) |
| `--server-cmd CMD` | The server program (default `xs-rs --serve-fs`) |

The `xs-fs` tool talks to the same server from any shell, for checks and
benchmarks: `xs-fs raid:/mnt/raid6/roms ls PS2`, `... bench FILE`.

## How it behaves

- **Metadata comes from one walk.** At mount, the whole tree is fetched once
  (23,167 files in 6 to 11 s on the RAID) and every lookup, listing and
  attribute query is answered from memory. Files added on the server later do
  not appear until the drive is mounted again (CCH-1's refresh is to come).
- **Reads go to the server on demand,** by byte range, in requests of up to
  4 MiB. Opening a file costs nothing until the first read, so Explorer's
  attribute-only opens are free. There is no cache or read-ahead yet (E3).
- **Read-only.** Every change is refused with "media is write protected", and
  the volume tells Windows it is read-only.
- **Names.** Characters Windows refuses (`" * : < > ? \ |`, control
  characters, a trailing dot or space) are shown as the Unicode private-use
  characters Cygwin and WSL use (`?` is U+F03F); bytes that are not UTF-8 are
  kept as lone surrogates, losslessly. Names that differ only by case get
  `~2`, `~3`... before the extension; the first in byte order keeps its name.
  `xs-mount --list` reports every changed name. In the ROM library exactly one
  name changes: `wii/Ivy the Kiwi? [RIVEXJ].rvz`.
- **A lost connection** fails reads at once with "network unreachable";
  listings keep working from memory. A connection that stalls without closing
  still blocks reads until NET-2 adds timeouts.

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
several reads in flight help the RAID. Still to measure: real ssh across the
LAN, and game load times against Samba (TST-3).
