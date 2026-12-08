<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/xs-icon-dark.png">
  <img src="docs/assets/xs-icon-light.png" alt="xs" width="128" height="128">
</picture>

# xs-rs

**A fast, parallel rsync work-alike, written in Rust.**<br>
rsync's command line, with a multi-threaded engine and a pipelined wire protocol built for trees of many small files.

[![Release build](https://github.com/s4njee/xsyncv4/actions/workflows/xs-rs-release.yml/badge.svg)](https://github.com/s4njee/xsyncv4/actions/workflows/xs-rs-release.yml)
[![Latest release](https://img.shields.io/github/v/release/s4njee/xsyncv4?label=release&color=2ea44f)](https://github.com/s4njee/xsyncv4/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](rs/Cargo.toml)
<br>
[![Rust](https://img.shields.io/badge/Rust-2021-CE422B?logo=rust&logoColor=white)](rs/Cargo.toml)
[![Crate dependencies](https://img.shields.io/badge/crate%20dependencies-0-success)](rs/xs-rs/Cargo.toml)
[![Platforms](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-555?logo=linux&logoColor=white)](#installation)
[![zstd](https://img.shields.io/badge/compression-zstd-8A2BE2)](https://github.com/facebook/zstd)
[![XXH3](https://img.shields.io/badge/checksums-XXH3-c2185b)](https://github.com/Cyan4973/xxHash)
[![Protocol](https://img.shields.io/badge/wire%20protocol-v4-blueviolet)](#how-it-works)
[![Tests](https://img.shields.io/badge/tests-145%20passing-success)](#testing)

[Quick start](#quick-start) ·
[Why xs-rs?](#why-xs-rs) ·
[Benchmarks](#benchmarks) ·
[Usage](#usage) ·
[Limitations](#current-limitations) ·
[How it works](#how-it-works) ·
[Tech stack](#tech-stack)

<br>

<img src="docs/assets/xs-demo.gif" alt="Terminal recording: rsync -az takes 7.1 s to copy 77,423 files; xs-rs -az copies the same tree in 1.1 s, sends one changed file in 0.08 s, and rsync -anci then finds 0 differences" width="900">

<sub>Real, unedited recording: a 77,423-file, 1.9 GiB tree (Python's stdlib, <code>/usr/include</code> and two large media files) sent through
<code>tests/fakessh.sh</code>, which runs both tools' real remote protocol over a pipe instead of a network, with xs-rs on both ends. Ryzen 9 7950X, tmpfs.</sub>

</div>

---

> [!NOTE]
> **xs is now a Rust project.** `xs-rs` (in [`rs/`](rs/)) is the maintained implementation. The original C++ engine in
> [`src/`](src/) is **deprecated**: it stays in the tree as the wire-protocol reference and as the peer xs-rs's interop
> tests run against. Its documentation lives in [docs/reference.md](docs/reference.md).

## Why xs-rs?

`rsync` is one of the most dependable tools in Unix, but its design dates from 1996: a generator,
a sender and a receiver, each a single thread, moving one file at a time. On today's machines (many
cores, fast SSDs, trees of hundreds of thousands of small files) most of the hardware sits idle.

`xs-rs` keeps rsync's command-line style, trailing-slash rules, itemized output and exit codes, and
replaces the engine:

|  | rsync 3.x | **xs-rs** |
|---|---|---|
| Directory scanning | single-threaded | **walks the source on worker threads, one task per directory**; bulk `getattrlistbulk` reads on macOS |
| File transfer | one sender and one receiver process, file by file | **parallel sender and receiver workers** (`-j`); an explicit `-jN` splits one large file into 4 MiB ranges |
| Small files on the wire | per-file messages | **DATA blocks that pack many files' records together**, with listing, reading, sending and writing all overlapped |
| Compression | zlib or zstd at a fixed level | **zstd with a CPU-aware adaptive level**; a push compresses automatically while the link is slower than compression, even without `-z` |
| Resuming with `--partial` | delta against the partial file | **verified-prefix resume**: both sides hash the prefix with XXH3-128, then only the tail is sent |
| Receiver paths | path-based | **writes relative to open directory descriptors** (`openat`, `renameat`, `futimens`) |
| No-op runs | re-stats and re-sends the whole file list | **reuses the destination listing and writes only attributes that differ** |
| Dependencies | many | **zero crates**: only the standard library, plus zstd and xxHash through FFI |

## Benchmarks

**On the demo machine** (Ryzen 9 7950X, 32 threads, tmpfs; the 77,423-file / 1.9 GiB tree from the
recording; median of 3 runs; every xs-rs copy verified identical with `rsync -anci --delete`).
The deprecated C++ `xs` is shown for reference.

| Scenario | rsync 3.5.2 | **xs-rs 0.1.0** | xs (C++) |
|---|---:|---:|---:|
| Remote protocol over a pipe, `-az`, fresh | 7.08 s | **1.03 s (6.9×)** | 1.04 s |
| Remote protocol over a pipe, `-az`, nothing changed | 0.49 s | **0.08 s (6.5×)** | 0.13 s |
| Local copy, `-a`, fresh | 3.41 s | **1.16 s (2.9×)** | 0.39 s |
| Local copy, `-a`, nothing changed | 0.46 s | **0.07 s (6.2×)** | 0.06 s |

Over the wire, xs-rs matches or beats the C++ engine. Fresh local copies are still slower than C++,
which uses copy-on-write clones and `copy_file_range`. The [benchmark lab](benchmarks/lab/README.md)
measures xs-rs, C++ xs and rsync on real links between hosts; see [benchmarks/](benchmarks/README.md).

## Quick start

```bash
curl -LO https://github.com/s4njee/xsyncv4/releases/latest/download/xs-rs-linux-amd64
```

```bash
chmod +x xs-rs-linux-amd64 && mv xs-rs-linux-amd64 ~/.local/bin/xs-rs
```

```bash
xs-rs -a ~/Projects/ /mnt/backup/Projects/
```

For transfers to another machine, put xs-rs there too. One command does it, for Linux x86-64,
Linux ARM64 (a Raspberry Pi) or macOS:

```bash
xs-rs --install user@host
```

Without xs-rs on the other end, a transfer falls back to rsync. See [Remote hosts](#remote-hosts).

## Installation

### Prebuilt binaries

Every [release](https://github.com/s4njee/xsyncv4/releases/latest) has static binaries and a
`SHA256SUMS` manifest:

| File | Platform |
|---|---|
| `xs-rs-linux-amd64` | Linux x86-64 (static musl, no runtime dependencies) |
| `xs-rs-linux-arm64` | Linux ARM64, including Raspberry Pi |
| `xs-rs-darwin-universal` | macOS 11+, Apple silicon and Intel |

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

Windows (x86-64) is not in the releases yet: its `xs-rs.exe` comes from the `xs-rs-windows` CI
job, and it has not been run on a Windows PC yet. See [docs/windows.md](docs/windows.md).

### Build from source

You need a stable Rust toolchain and the zstd and xxHash C libraries.

```bash
sudo apt install libzstd-dev libxxhash-dev
```

```bash
brew install zstd xxhash
```

```bash
cargo install --path rs/xs-rs
```

That puts `xs-rs` in `~/.cargo/bin`. `cargo build --release --manifest-path rs/Cargo.toml` builds it
at `rs/target/release/xs-rs` instead. `xs-rs --version` names the git commit it was built from. For a fully static release binary linked against the
project's pinned zstd and xxHash, use `rs/scripts/build-release.sh <target-triple> <output>`
(for example `x86_64-unknown-linux-musl`).

### Remote hosts

`xs-rs --install user@host` asks the host for its OS and CPU, and installs the matching release
binary at `~/.local/bin/xs-rs`. The binary is taken from:

1. `$XSYNC_RELEASE_DIR`, or a release file beside the local binary;
2. the local binary itself, when it is a static build for the same platform;
3. the GitHub release of the same version, checked against its `SHA256SUMS`.

The remote checks that the upload runs before renaming it into place, so a failed or interrupted
install leaves the old binary alone. A newer or unrecognised version already there is kept unless
you add `--force`.

A transfer starts the other side as `<ssh> host … --server`, and looks for the remote program in
this order:

1. `xs-rs` on the remote `PATH`;
2. `~/.local/bin/xs-rs`;
3. the program `$XSYNC_REMOTE_PATH` names (from the local environment, else the remote's; `~/` is
   allowed);
4. the C++ `xs`, on the `PATH` or in `~/.local/bin`.

`--rsync-path=PROG` names the remote program and skips the lookup:

```bash
xs-rs -az --rsync-path=/opt/xs-rs/bin/xs-rs src/ user@host:/backup/
```

If none of them is there, xs-rs prints one line saying so and runs the same command with the local
`rsync` instead, without the options only xs-rs has (`-j`, `--no-atomic` and the like). The
rsync on the remote does the rest. `--no-fallback`, or `XSYNC_FALLBACK=0`, makes this an error (exit
127) that says how to install xs-rs. An explicit `--rsync-path` never falls back. Neither does a
remote xs-rs that runs but refuses the transfer.

The remote shell comes from `-e`, then `$XSYNC_RSH`, then `$RSYNC_RSH`, then `ssh`. xs-rs speaks
wire protocol v4 and interoperates with the C++ `xs` in both directions, so either can sit on the
other end.

## Usage

### Everyday sync

```bash
xs-rs -a src/ dst/                           # local copy, preserving metadata
xs-rs -az src/ user@host:/backup/src/        # push over SSH, compressed
xs-rs -az user@host:/data/ data/             # pull
xs-rs -ai src/ dst/                          # itemize what changed (rsync's %i format)
xs-rs -ani src/ host:/dst/                   # dry run: show what would change, write nothing
xs-rs -av src/ dst/                          # list transferred files
xs-rs -aP big.iso host:/isos/                # resumable: keeps a verified partial if interrupted
xs-rs -aHAX src/ host:/dst/                  # also hard links, POSIX ACLs and xattrs
xs-rs -a --exclude='*.tmp' --exclude=.cache/ src/ dst/
xs-rs -aR /data/./project/file host:/dst/    # keep path components after /./
xs-rs -a --files-from=list.txt ./ host:/dst/ # copy only the listed paths
xs-rs -a --chown=www:www src/ host:/srv/     # set ownership on the receiver
xs-rs -a --bwlimit=20M --timeout=60 src/ host:/dst/
xs-rs -a -j 8 src/ dst/                      # pin the worker count
xs-rs -r host:/srv/www/                      # one path and no destination lists it, as rsync's ls -l
xs-rs -a --direct nas:/data/ vps:/backup/    # between two hosts, which rsync refuses; --direct sends host to host
xs-rs -a --delete photos/ s3://bucket/photos/ # to S3 or an S3-compatible service, and back with s3://bucket/photos/ photos/
```

### Options

| Option | Meaning |
|---|---|
| `-a`, `-r`, `-d`, `-l`, `-L`, `-p`, `-t`, `-g`, `-o`, `-D` | rsync's archive, recursion and metadata flags |
| `--specials`, `--devices`, `--copy-devices`, `--write-devices` | FIFOs and sockets, device nodes (as root), a device's contents sent as a file, a file written into a device; what is left out is reported as rsync's `skipping non-regular file` |
| `-H`, `-A`, `-X` / `-XX` | hard links, POSIX ACLs, extended attributes |
| `-z`, `--compress-level=N`, `--skip-compress=LIST`, `--compress-choice=zstd\|none` | compression |
| `--no-auto-compress` | never compress a push unless `-z` is given |
| `-P`, `--partial`, `-W`, `-I` | resume, whole-file, ignore times |
| `-S`, `--preallocate`, `--fsync` | leave runs of zeros as holes, reserve space first, flush each file before it is published |
| `--delete`, `--delete-before`/`-during`/`-delay`/`-after`, `--delete-excluded`, `--force`, `--max-delete=N`, `--ignore-errors` | deletion, with protect (`P`) and perishable rules; skipped after a source I/O error |
| `-u`, `-c`, `--size-only`, `--existing`, `--ignore-existing`, `--modify-window=N`, `-x`/`-xx` | what to compare and where to stop |
| `--journal` | on a ZFS source, list only what `zfs diff` says changed since the last clean run; see [docs/zfs.md](docs/zfs.md) |
| `--dest-index` | keep the destination's directory listings between runs, so an unchanged directory costs one stat; only for destinations nothing else writes into; see [docs/zfs.md](docs/zfs.md#dest-index) |
| `--watch`, `--watch-delay=SECONDS` | copy once, then keep copying what changes in the source until stopped (Linux, inotify); see [docs/watch.md](docs/watch.md) |
| `--direct`, `--direct-port=N` | over ssh, send the file data on several encrypted TCP connections of its own, so one ssh encryption thread is no longer the limit; falls back to ssh if they cannot connect; see [docs/transports.md](docs/transports.md#direct-tcp-beside-ssh) |
| `--require-pq` | refuse a connection whose key exchange is not post-quantum (ssh's ML-KEM or NTRU Prime hybrids, iroh's X25519MLKEM768), instead of using it when both ends happen to have it; see [docs/transports.md](docs/transports.md#post-quantum-key-exchange) |
| `--pack SRC... ARCHIVE`, `--unpack ARCHIVE DEST`, `--pack-format=FMT` | write a local tree into one `.tar.zst`, `.tar.gz`, `.zip`, `.7z` … archive, here or on an ssh host that needs only a shell, or extract one; done by xc's `xct` and `xc`; see [docs/archives.md](docs/archives.md) |
| `s3://BUCKET/PREFIX` | copy to or from S3 or an S3-compatible service, with credentials as the AWS tools read them; see [docs/object-storage.md](docs/object-storage.md) |
| `iroh:ID/PATH`, `iroh:ID:PATH` | reach a machine by its public key over iroh (QUIC, through NAT or a relay) with `xs-helper` on both ends; see [docs/transports.md](docs/transports.md) |
| `--progress`, `--info=progress2`, `--progress=json`, `--no-progress`, `--stats`, `-h`/`-hh` | progress (on by default when stderr is a terminal: pip-style bars in Evangelion NERV colors, per file and for the whole transfer; `NO_COLOR` turns color off), statistics, size units |
| `--exclude`, `--include`, `--filter`/`-f`, `-C`, `--files-from`, `-0`, `-R` | selection |
| `--chown`, `--numeric-ids` | ownership mapping |
| `--chmod=RULES`, `-E`, `-U`/`-UU`, `--open-noatime` | change incoming modes, keep executability without `-p`, keep access times, read sources without updating theirs |
| `--bwlimit`, `--timeout` | pacing and idle timeouts |
| `-n`, `--dry-run` | report what would change and write nothing, ending with `would transfer N files (SIZE), delete M` |
| `--list-only`, or one path and no destination | list the sources as rsync does, here or on a server, opening no file; `--no-h` prints sizes ungrouped |
| `-v`, `-i`, `-q`, `--out-format`, `-8` | output; `-v` ends with rsync's `sent … received …` summary |
| `--log-file=FILE`, `--log-file-format=FMT` | rsync's log: stamped lines for each changed item (`%i %n%L` by default), every diagnostic and the totals, whatever `-q` says |
| `-j N`, `-e CMD`, `--rsync-path=PROG` | workers, remote shell, remote program |
| `--install HOST`, `--force` | install this version on a host (`--force` replaces a newer one) |
| `--no-fallback` | fail, rather than run rsync, when the remote has no xs-rs |

Options xs-rs doesn't implement are refused with an error before anything is written. They aren't
silently ignored, with the exceptions listed below.

A dry run is carried out by whichever side receives, so a pulling or local `-n` works with any peer,
and a C++ client can push a dry run to xs-rs. **Pushing** a dry run needs a receiving xs-rs that
confirms it honours `-n` (xs-rs 0.1.0 ignored it and wrote). xs-rs refuses to push a dry run to a
receiver that doesn't confirm, the C++ `xs --server` included, and exits with code 4 before sending
anything.

## Current limitations

xs-rs covers the everyday rsync options. Compared with rsync and the C++ engine, it does **not**
yet have:

- **Some selection and write modes.** `--inplace`, `--safe-links`, `-m`, `-O`, `-J`,
  `--max-size`/`--min-size` and `--exclude-from` are refused.
- **Some attributes.** `--usermap`/`--groupmap`, `--super`/`--fake-super` and `-N` (creation times)
  are refused.
- **Everything on Windows.** Owners, permission bits other than read-only, ACLs and xattrs are
  not kept there, and `--watch` is not available; see [docs/windows.md](docs/windows.md).
- **Other C++-only features:** `--link-dest`, copy-on-write clones, disk-image
  writing, HTTP downloads and archive packing.

All `--delete-WHEN` timings delete at the end, once every file is in place, as the C++ engine does.
`-xx` needs xs-rs as the sender: the C++ wire carries `-x` as a single flag.

## How it works

```mermaid
flowchart LR
    subgraph S["Sender"]
        direction TB
        A["Walk directories<br/>on worker threads"] --> B["Read workers<br/>(ranges with -jN)"]
        B --> C["Build DATA blocks<br/>zstd + XXH3-64"]
    end
    subgraph R["Receiver"]
        direction TB
        D["Frame reader<br/>verify XXH3"] --> E["Write workers<br/>temp file → renameat"]
        F["Compare with<br/>destination listing"] -.->|"NEED"| A
    end
    C ==>|"SSH stdin/stdout<br/>framed protocol v4"| D
```

1. **HELLO and feature negotiation.** Both sides exchange a HELLO with protocol version 4 and a set
   of feature bits (compression, resume, delta, filters, xattrs, ACLs, hard links and more). Only
   the intersection is used, and configuration frames follow for each agreed feature.
2. **Listings stream, parent before child.** The sender emits one `DIR` frame per directory,
   zstd-packed. The receiver compares each against its destination listing and answers with a
   `NEED` frame naming exactly the entries it wants. Unchanged files (same size and mtime) are
   never requested.
3. **Data in packed blocks.** Small files travel whole inside shared `DATA` blocks, so a tree of
   tiny files doesn't cost a round trip each. Large files travel as chunks, split across workers
   with `-jN`. Every block carries an XXH3-64 checksum the receiver checks, and every file ends
   with an `END` record carrying its status and final attributes.
4. **Delta and resume.** For a changed large file, the receiver sends block signatures and the
   sender transmits only what doesn't match. With `--partial`, an existing prefix is hashed on both
   sides with XXH3-128 and only the remainder is sent.
5. **Safe publication.** Files are written under temporary names relative to their directory's file
   descriptor, then renamed into place with their final attributes.

The protocol is byte-for-byte compatible with the C++ `xs`. The [`xs-wire`](rs/xs-wire/) crate holds
the codec, and the C++ `src/remote.cpp` is the reference it's tested against.

## Tech stack

| Layer | Technology | Used for |
|---|---|---|
| Language | **Rust** (2021 edition), standard library only | the whole engine: no crates.io dependencies |
| Concurrency | `std::thread` worker pools and channels | parallel walk, read, compress and write |
| Compression | [**zstd**](https://github.com/facebook/zstd) via FFI | one-shot frames for listings and DATA blocks, adaptive level |
| Hashing | [**xxHash**](https://github.com/Cyan4973/xxHash) via FFI (XXH3-64/128) | block checksums, delta matching, resume verification |
| Filesystem | `openat`, `statx`, `renameat`, `futimens`, `pread`/`pwrite`; `getattrlistbulk` on macOS | descriptor-relative writes, bulk directory reads, range I/O |
| Transport | SSH (or any `-e` command) over stdin/stdout | framed, feature-negotiated protocol v4 |
| Release | musl static Linux binaries, universal macOS binary, GitHub Actions | `xs-rs-release` workflow on version tags, with `SHA256SUMS` |
| Testing | `cargo test`, clippy, rustfmt; Python frame recorder | unit tests, and interop tests against a C++ `xs --server` |
| Benchmarking | Python lab agents, **TypeScript** + **Vite** dashboard | multi-host measurements of xs-rs, C++ xs and rsync |

## Testing

```bash
cargo test --manifest-path rs/Cargo.toml
```

```bash
XS_BIN=build/xs cargo test --manifest-path rs/Cargo.toml
```

```bash
cargo clippy --manifest-path rs/Cargo.toml --all-targets -- -D warnings && cargo fmt --manifest-path rs/Cargo.toml --check
```

The second command also runs the interop suites, which transfer real trees between xs-rs and a C++
`xs --server` in both directions (build the C++ reference first with
`cmake -S . -B build -G Ninja && cmake --build build`). There are 145 tests across unit tests and 12
integration suites: interop, compression, delta, resume, filters, hard links, ownership, xattrs, ACLs,
I/O control, output and workers. All pass on `main`.

## Project layout

```text
rs/                 xs-rs, the Rust implementation (maintained)
  xs-wire/          protocol v4 codec: frames, integers, HELLO, configuration frames
  xs-rs/            the client and --server: walk, transfer, receive, compression, delta, resume
  scripts/          static release builds
src/                C++ xs (deprecated): the protocol reference and interop peer
tests/              C++ differential, protocol and SSH-rig test suites (Python)
benchmarks/         performance lab, CI regression gate and results dashboard
docs/               C++ reference manual, GUI protocol, weekly writeups
```

| Key file | Role |
|---|---|
| [`rs/xs-rs/src/main.rs`](rs/xs-rs/src/main.rs) | client and server entry points, peer spawning |
| [`rs/xs-rs/src/cli.rs`](rs/xs-rs/src/cli.rs) | rsync-compatible option parsing |
| [`rs/xs-rs/src/transfer/sender.rs`](rs/xs-rs/src/transfer/sender.rs) | source walk, reads, DATA blocks |
| [`rs/xs-rs/src/transfer/receiver.rs`](rs/xs-rs/src/transfer/receiver.rs) | listing comparison, NEED, file publication |
| [`rs/xs-rs/src/delta.rs`](rs/xs-rs/src/delta.rs) | block signatures and matching |
| [`rs/xs-wire/src/hello.rs`](rs/xs-wire/src/hello.rs) | HELLO and feature negotiation |

## Documentation

- **[Windows](docs/windows.md)**: xs-rs on Windows, what it keeps and how names are mapped
- **[rs/README.md](rs/README.md)**: xs-rs development notes and the order the port was built in
- **[Changelog](docs/reference.md#changelog)**: recent xs-rs and engine changes
- **[C++ reference](docs/reference.md)**: the deprecated C++ engine's full behaviour reference
- **[Benchmarks](benchmarks/README.md)**: methodology, harness and raw results

## License

xs-rs is released under the MIT license, as declared in [`rs/Cargo.toml`](rs/Cargo.toml).

<div align="center">
<sub>Built for trees of a million small files.</sub>
</div>
