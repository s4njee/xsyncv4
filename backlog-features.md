# xs-rs feature backlog: large additions

Ideas for big features, beyond copying a tree once the way rsync does. Written 2026-12-08.

This is a list of candidates to choose from, not a plan. Other documents cover the rest:

| Document | What it covers |
|---|---|
| [rs/backlog.md](rs/backlog.md) | rsync parity: the options and behaviour that make `alias rsync=xs-rs` safe. `--link-dest`, `--inplace`, backups and the rest of P1 and P2 belong there, not here. |
| [backlog-optimize.md](backlog-optimize.md) | Speed, CPU, memory, wire bytes. |
| `backlog-mount.md` (branch `mount/serve-fs`) | A Linux tree as a read-only Windows drive, over WinFsp. In progress. |
| `mc.md` (branch `iroh`) | xs as the media source for the phone and Pi media centres, over iroh/QUIC. Planned. |
| [backlog-gui.md](backlog-gui.md) | The two-pane transfer app's engine contract, written against the C++ engine. |

Each idea below says:

- who it is for;
- what it builds on that exists today;
- a sketch of how it could work;
- the hard parts;
- a size: M (a few weeks) or L (a month or more), XL (several months).

Rust only: every idea is for `rs/xs-rs`.

## What xs-rs already gives a feature to build on

- **A parallel walk and a parallel receiver.** Listings go out per directory. NEEDs come back per directory. Workers read and write.
- **Its own wire protocol** (`xs-wire`): framed, feature-negotiated, with room for new frame types and feature bits.
- **Reach.** It runs over ssh with remote lookup, `--install` and rsync fallback.
- **Transfer machinery.** Adaptive zstd, delta above 1 MiB, resume prefixes, sparse files, xattrs, ACLs and hard links.
- **Bounded memory** after S1, S3, R1 and R2 (research-performance.md §15): a 400k-file copy fits in about 40 MiB on the Pi stand-in.
- **A request/response mode under construction** on `mount/serve-fs` (`--serve-fs`). Many of the ideas below need the same thing: many small requests in flight, each answered by id.

---

## 1. Knowing what changed without walking

The biggest tree here is a raidz2 pool with about 33M inodes. A no-op of a tree that size costs a full walk of the source and a full `lstat` of the destination, even when nothing changed. These ideas make a no-op cost what changed, not what exists.

### F1. Change journals as the source of the walk

**For.** Large, mostly static trees: libraries and backups. Every repeated run on them.

**Sketch.** The sender asks the filesystem what changed since the last run's marker. It then lists only the directories that changed, and marks the others "unchanged since marker M".

| Filesystem | What it offers |
|---|---|
| ZFS | `zfs diff` between two snapshots, or a snapshot plus the live dataset |
| btrfs | `find-new` by generation number |
| APFS | FSEvents history, with an event id as the marker |
| NTFS | The USN journal (for when the sender is on Windows) |
| ext4 and the rest | No journal. Fall back to a full walk. |

The receiver must trust that its copy still matches the marker. So the marker is stored on both ends with the run's result. A receiver that has been changed since (detected by its own journal, or by a cheap root check) forces a full run.

**Hard parts.**
- Making the trust model safe. A wrong "unchanged" silently skips data.
- `zfs diff` needs snapshot permissions.
- FSEvents coalesces events, and its history can be lost.

**Size.** L.

**Status (2026-12-08): partly done. ZFS works; btrfs, APFS and NTFS are not started.** Branch `features/f1-zfs-journal`, merged into `main`.

- **Built:** `--journal`. Each run takes a ZFS snapshot of the source and asks `zfs diff` what changed since the last clean run's snapshot. It then lists only the changed directories in full, and walks new trees.
- **The trust model:** the destination keeps the snapshot it matches in an extended attribute (`user.xs.journal`). A run that can't trust it lists everything: the mark is missing or different, the destination changed, or there is no ZFS permission. The old snapshot is destroyed while the files copy.
- **Measured:** a snapshot and a destroy each cost 2–6 s on the raidz2 with a scrub running; `zfs diff` took 15 ms to 1.5 s. So a run costs a few seconds whatever changed. That's slower than a plain check on a small tree (20,000 files: 2.7 s plain, 7–9 s with `--journal`), and pays off on trees whose full check takes minutes.
- **Limits:**
  - Local copies and pushes only, not pulls.
  - One source directory, recursive, and no `-R`, `--files-from` or `-L`.
  - A source that spans datasets needs `-x`.
- **Not done:** btrfs `find-new`, APFS FSEvents history and the NTFS USN journal.
- **Docs:** [docs/zfs.md](docs/zfs.md) has setup (`zfs allow`), costs, the safety rule, and every message that forces a full run.
- **Commits:** 16e25508, 18d7412a, d32ecc2e.

### F2. A persistent index of the destination

**For.** No-ops and small updates into a slow or cold destination: a Pi's SD card, a NAS of spinning disks.

**Sketch.** The receiver keeps a compact index of what it last wrote: path, size, mtime and mode per entry, plus each directory's own mtime and inode. A directory whose mtime and inode still match the index is not re-listed. Its entries are answered from the index.

This is the receiving-side half of F1, and it works on any filesystem. It can live in one file under the destination root, or in `~/.cache/xs`.

**Hard parts.**
- Directory mtimes miss changes inside files edited in place. So it is safe only for the quick-check comparison xs-rs already uses (size + mtime), and only when nothing else writes into the destination.
- An index as an opt-in mode with that rule stated is honest. A silent default is not.

**Size.** M.

**Status (2026-12-08): done.** Branch `features/f1-zfs-journal`, merged into `main`.

- **Built:** `--dest-index`. The receiver keeps each directory's listing between runs, under the cache directory, keyed by the destination's real path. A directory whose device, inode and change time still match is answered from the index, with one stat instead of one per entry.
- **Opt-in, as the sketch asked:** it is safe only when nothing but xs-rs writes into the destination. [docs/zfs.md](docs/zfs.md#dest-index) states that rule.
  - Every run that writes to the destination drops the index first, with or without `--dest-index`.
  - It is written back only after a run that ended with code 0.
  - It refuses `-U`, because reading a file changes its access time without touching its directory.
- **Measured:** a no-op of 100,000 files with a warm cache took the same time with and without it. `strace` showed the receiver's stats fall from about 101,000 to about 2,000, and its directory reads from about 2,000 to none. So the gain shows where a stat is expensive: cold hard disks, network mounts.
- **Works with** `--journal` (F1) for a no-op that costs what changed on both ends, and with `--watch` (F3).
- **Commits:** 163e9c84, 0b4607de.

### F3. Watch mode: continuous one-way sync

**For.** A working tree mirrored to another machine as it changes. A camera or download folder drained to the NAS. The Pi as a sync target.

**Sketch.**
- `xs-rs --watch src/ host:dst/` runs one normal transfer first.
- It keeps the session open, watches the source (inotify, FSEvents), debounces for a second, and sends listings for only the directories that changed.
- The receiver keeps its state for the session.
- A dropped connection reconnects and runs one catch-up transfer.

**Builds on.** The per-directory DIR/NEED protocol already works one directory at a time, so a watch event maps onto it naturally. The mount branch's keepalive and reconnect (NET-2) are the same problem.

**Hard parts.**
- inotify needs one watch per directory, and limits run out on million-directory trees. fanotify with `FAN_REPORT_DFID_NAME` avoids that but needs privileges.
- Rename storms.
- Files still being written: wait until they are closed or stable.

**Size.** L.

**Status (2026-12-08): done for Linux.** Branch `features/f1-zfs-journal`, merged into `main`.

- **Built:** `--watch` and `--watch-delay=SECONDS`. It copies once in full, then watches the source with inotify. After the source has been quiet for the delay (1 s by default), it runs a transfer that lists only the directories that changed.
- **Different from the sketch:** each run is a fresh child transfer (`--watch-child`), not one long session. A dropped connection or a failed run simply makes the next run a full one. Over ssh, `ControlMaster` keeps each run's start cheap; [docs/watch.md](docs/watch.md) explains it.
- **Handled:**
  - **Rename storms and bursts:** one debounced run each.
  - **Files still being written:** held back until they are stable, up to a limit.
  - **The kernel's queue overflowing:** one full run, then watching again.
  - **Too few inotify watches:** it keeps the watches it has and also checks everything once a minute.
  - **Signals:** SIGTERM or SIGINT stop it cleanly. A run cut short leaves no temp files and exits 20.
- **Limits:**
  - Local copies and pushes only.
  - One source directory, and no `-L`.
  - Changes made by another machine on a network filesystem are not seen.
- **Not done:** FSEvents on macOS (it falls back to a full check every minute there), and fanotify for million-directory trees.
- **Commits:** ce3f9017, a80eaec7.

---

## 2. Backup, history and integrity

### F4. Snapshot after a run, snapshot before a run

**For.** Anyone backing up to ZFS or btrfs, which is this lab's NAS.

**Sketch.**
- `--snapshot-dest=NAME` takes a snapshot of the destination dataset after a successful run. That gives versioned backups with no hard-link farms and no extra space.
- `--snapshot-source` takes a snapshot of the source first and sends from it, for a consistent point in time while files keep changing.
- Retention rules (keep 24 hourly, 30 daily and so on) are a separate small command.

**Builds on.** Nothing in the protocol: the receiver runs the snapshot command at the end, with the run's exit code deciding.

**Hard parts.**
- Permissions (`zfs allow`).
- Mapping a path to its dataset.
- Doing nothing harmful on filesystems without snapshots.

**Size.** M.

### F5. Verify and scrub

**For.** Long-lived copies: is the backup still what was sent? It catches bitrot, a bad cable, a lying disk.

**Sketch.**
- `xs-rs verify src/ host:dst/` walks both ends as a no-op would. It then hashes every file on both sides in parallel, on each machine's own workers, with no file data on the wire. It prints the files that differ.
- `--manifest` writes each file's hash beside the run's result, so a later `verify --manifest` checks the destination alone, with no source needed.

**Builds on.** `-c` already hashes on both ends. Verify is that, made parallel, resumable and reported rather than acted on.

**Hard parts.**
- Throttling, so a 5 TB scrub does not starve the machine (backlog-optimize D2).
- Resuming a scrub that was interrupted.

**Size.** M.

### F6. A deduplicating backup store

**For.** Many versions of large trees with little change between them: disk images, VM images, Time Machine bands, build trees.

**Sketch.** A destination mode where files are stored as content-defined chunks in a content-addressed store, with a small manifest per run, as restic and borg do.
- `xs-rs backup src/ host:store/` sends only chunks the store does not hold.
- `xs-rs restore store@run path/` reads them back.
- The xs-rs protocol carries chunk hashes instead of rsync blocks, so a delta against any earlier version (not just the file of the same name) is free.

**Hard parts.**
- It is a new product with its own format, garbage collection, locking and repair.
- Restic, borg and kopia exist. This pays only if it is much faster, which the xs-rs walk and pipeline may make it, or if it combines with F1 so a backup of 33M unchanged inodes takes seconds.

**Size.** XL.

### F7. Encryption at rest for an untrusted destination

**For.** An off-site copy on a friend's NAS or a rented box.

**Sketch.** The sender encrypts file contents, and optionally names, with a key the receiver never sees. The receiver stores opaque files. Restoring runs in the other direction with the key. This is simplest on top of F6's store, and much harder for plain trees, because of names, sizes and delta.

**Size.** L on top of F6. XL alone.

---

## 3. Transports and reach

### F8. iroh/QUIC transport

Planned in `mc.md` on the `iroh` branch:

- dial a server by public key, through NAT or a relay;
- connection migration when a phone changes network;
- TLS 1.3 always;
- no sshd.

The same transport would serve plain transfers: `xs-rs src/ iroh:KEY/dst/` from a laptop anywhere, with no port forward and no VPN. That reuse is the reason to write it as a transport under the whole engine, not only for the media source.

**Size.** L.

**Status (2026-12-08): done for transfers.** The media source in `mc.md` is not started. The `iroh` branch was merged into `features/f1-zfs-journal` (64973d65), then into `main`.

- **Built:** `xs-rs src/ iroh:ID/dst/` (and `iroh:ID:PATH`). It reaches a machine by its public key, through NAT or n0's relay, over QUIC with TLS 1.3, with no sshd.
  - `xs-helper listen --allow ID` on the far side runs only its own `--program`.
  - `xs-helper id` prints this machine's ID.
  - `XS_DATA_STREAMS=N` carries each sending worker's file data on its own stream.
- **Post-quantum:** the helper uses rustls on aws-lc-rs and agrees on X25519MLKEM768 with another current helper. `--require-pq` (or `xs-helper listen --require-pq`) refuses a classical exchange. Checked between freya and neo over a real network. IDs and signatures stay ed25519. (ce8e9c1b)
- **Measured (Mac to Linux, direct cable):** QUIC reached 32–97 MB/s against ssh's 365–374 MB/s on a push. It is CPU-bound in iroh's UDP path (about 33 µs per packet on macOS). The helper's parallel TCP streams (`XS_HELPER_TCP`) matched ssh on push and beat it on pull. Over the internet, a 94 MB tree copied in 4 s through the relay, then on a direct path.
- **Limits:**
  - `xs-helper` is not in the release builds (`cargo build -p xs-helper`).
  - There is no read-only mode.
  - n0's relays are used, with no switch yet for your own.
  - `--install` works over ssh only.
- **Not done:** connection migration for phones. It's untested here; iroh provides it, but nothing exercises it yet.
- **Docs:** [docs/transports.md](docs/transports.md).

### F9. Direct TCP with TLS, and several streams

**For.**
- The Pi, where sshd is a large share of the CPU per byte (PI-4).
- 10 GbE and faster, where one ssh stream with AES-GCM caps the C++ engine at 8–9 Gb/s.

**Sketch.**
- ssh starts the server as today, and the two ends agree on a one-time key over that channel.
- The data then flows over direct TCP connections with TLS (or a lighter AEAD), one per worker if the link needs it.
- ssh remains the authentication and the fallback. This is NET-4 on the mount branch, generalised.

**Hard parts.**
- Firewalls.
- Making it safe by default: never send in clear text, and never trust a connection that has not proved the key.

**Size.** M for one stream. L with several.

**Status (2026-12-08): done, with several streams.** Branch `features/f1-zfs-journal`, merged into `main`.

- **Built:** `--direct` and `--direct-port=N`. ssh starts the server and carries everything except file data, as before. The server listens at the address ssh reached it on (`SSH_CONNECTION`) and sends the port and a fresh 256-bit key inside ssh. The client opens one TCP connection per sending worker (up to 16).
- **The lighter AEAD option from the sketch:** each record is sealed with AES-256-GCM (ring); there is no TLS. Each connection proves the key with a sealed hello and ack before it is used, and ends with a sealed end mark, so a cut connection is an error.
- **Safe by default, as asked:** nothing goes in clear text. If any connection fails (a firewall, NAT, a jump host, an older server), both ends drop them all, say so in one line, and the data stays on ssh. `--stats` counts the bytes on the connections.
- **Post-quantum:** the key travels inside ssh, so `--direct` is as safe as ssh's key exchange. With `--require-pq`, xs-rs passes ssh only its post-quantum `KexAlgorithms`; neo's OpenSSH 10.0 agreed on mlkem768x25519-sha256.
- **Measured:** freya to neo over 1 Gb/s, ssh and `--direct` both ran at line rate (about 113 MB/s), push and pull.
- **Not measured yet:**
  - 10 Gb/s, where the gain is expected.
  - The Pi's sshd cost (PI-4).
- **Found along the way:** a receiver whose file write failed (a full disk) hung the transfer, with or without `--direct`. It is fixed: the run now ends with exit 11 and `write failed on "PATH"` (63441b32).
- **Docs:** [docs/transports.md](docs/transports.md#direct-tcp-beside-ssh).
- **Commits:** b28d8070, 4cfdadc5.

### F10. A long-running xs server with keys and exports

**For.**
- Machines that serve many clients: the NAS, the media centre, the mount.
- Clients that cannot run ssh: phones, Windows without OpenSSH.

**Sketch.**
- `xs-rs serve --config exports.toml` declares named exports (path, read-only or read-write, which keys may use them) and listens on iroh, TLS or a Unix socket.
- Transfers, mounts and media requests all go through it.
- It is not the rsync daemon (P3 refuses `rsync://`): it is xs-rs's own protocol, with keys instead of passwords.

**Builds on.** `--serve-fs`, F8 and F9.

**Size.** L.

### F11. Remote to remote

**For.** Copying between two servers from a laptop: NAS to off-site, or one VPS to another.

**Sketch.** `xs-rs hostA:src/ hostB:dst/` starts a sender on A and a receiver on B. If B can reach A, the data goes directly over F9, and the client only watches. Otherwise it is relayed through the client. rsync refuses this form.

**Size.** M with the relay. L with direct connections.

**Status (2026-12-08): done, both parts.** Branch `features/f1-zfs-journal`, merged into `main`.

- **Built:** `xs-rs hostA:src/ hostB:dst/`. The client starts a receiver on B and a sender on A, each with the HELLO an ordinary push or pull would send, and passes the frames between them. Neither server knows it is relayed.
  - The receiver's file events (`-v`, `-i`), progress and messages are printed on the client, as for a push.
  - Its `--stats` counts come in a new TOTALS frame (feature bit `1 << 51`).
- **Direct, as the sketch asked:** with `--direct`, A listens as F9 does and B connects to it (new DIRECT_CONNECT frame, bit `1 << 50`). Only the control frames pass through the client: about 12 KB for a 30 MB tree. When B cannot reach A, or either side is too old, one line says so and the data goes through the client.
- **The client's handshake** was pulled out of `run_client` into `open_peer` and `configure_peer`, shared by ordinary runs and the relay.
- **Tested** (`rs/xs-rs/tests/between_hosts.rs`) through fakessh on one machine:
  - a copy, an update with `--delete` and `-i`, and `--stats`;
  - `--direct`, its fallback when A cannot offer, and its fallback when B cannot reach A (B in its own network namespace);
  - a missing source (exit 23), refused source mixes, and a write error on B (exit 11, no hang, with and without `--direct`).
- **Not done:**
  - A run between two real hosts: neo was offline, and this machine has no ssh login to itself.
  - Two `iroh:` hosts (should work, untested). One `iroh:` host with one ssh host is refused.
  - `--journal` and `--watch` (they need the source on the client).
- **Docs:** [docs/transports.md](docs/transports.md#between-two-hosts).

### F12. Object storage as an endpoint

**For.** Off-site copies to S3-compatible storage, B2 or R2.

**Sketch.** A destination (and source) backend that maps a tree onto keys. The walk, filters, progress and parallelism stay. Metadata goes in object metadata or a sidecar index (F2), since object stores have no mtime you can set.

**Hard parts.**
- rclone is mature here. The case for this is reusing xs-rs's pipeline and memory bounds on huge trees, plus F6's store as an object layout.

**Size.** L.

**Status (2026-12-08): done, both directions.** Branch `features/f1-zfs-journal`, merged into `main`.

- **Built:** `xs-rs SRC/ s3://BUCKET/PREFIX/` and `xs-rs s3://BUCKET/PREFIX/ DST/`.
  - The client starts `xs-rs --server --object-store` beside itself and speaks the ordinary protocol to it. As receiver it compares each listing with the bucket and uploads what differs (multipart above 8 MiB, on 8 workers); as sender it lists the bucket and answers NEEDs with ranged GETs. The walk, filters, `--delete`, `-n`, `-c`, progress and `--stats` are the existing ones.
  - `rs/xs-rs/src/s3.rs` is a small S3 client of our own: SigV4 on `ring`, `ureq` with rustls. No AWS SDK. Credentials and region as the AWS tools read them; `AWS_ENDPOINT_URL_S3` for other services. Retries on throttling and server errors, and drops a connection that stalls for 30 s.
- **Metadata, as the sketch asked:** mtime (with nanoseconds), mode, uid and gid in object metadata under rclone's names. Directories and the metadata of every file in a sidecar index object (`PREFIX/.xs-rs-index`), trusted per object while its size and ETag match the listing. An unchanged tree costs a LIST per 1,000 objects and one GET.
- **Tested:**
  - `rs/xs-rs/tests/object_store.rs`, against an S3 stand-in in the test process: round trip with exact modes, nanosecond times, a symlink, an empty directory and a 20 MB multipart file; an unchanged second run that writes and reads nothing; updates, a dry run and `--delete` both ways; a pull of part of a tree; throttling retries with `-z`; single files; and the errors (no bucket, no prefix, `s3://` to `s3://`, `-H`).
  - Against real AWS S3 in a test bucket, created for the run and deleted after it: the same cases by hand, and `real_bucket_round_trip` (opt-in, `XS_TEST_S3_URL`).
- **Not done:** R2, B2 and MinIO untested (MinIO's image could not be pulled). SSO and instance-role credentials. `--relative`, `--files-from`, `--journal`, `--watch`, `--list-only`, and `s3://` to `s3://`. Storage class, encryption and tags. F6's store as an object layout.
- **Docs:** [docs/object-storage.md](docs/object-storage.md).

### F13. Windows as a first-class end

**For.**
- Game and media libraries used from Windows.
- The mount's users, who will want to copy as well as browse.

**Sketch.** Port the engine's libc calls behind a platform layer. The mount branch already builds the client side for Windows (WIN-1). Map names Windows cannot represent (WIN-3), ACLs and attributes.

**Size.** L.

**Status (2026-12-08): built, not yet run on Windows.** Branch `features/f1-zfs-journal`.

- **Built:** xs-rs compiles for `x86_64-pc-windows-gnu` (zig, from Linux) and `x86_64-pc-windows-msvc` (CI), as client, local copier and server.
  - `rs/xs-rs/src/os.rs` is the platform layer: Unix's metadata, file-type, open, positioned-I/O and name traits on Unix, small Windows equivalents on Windows. `ffi.rs` keeps zstd and XXH3; its system calls moved to `ffi/unix.rs`, with `ffi/windows.rs` giving the same functions from Win32 (times, console size and escapes, local time, standard handles). Owners by number, devices, FIFOs, directory-relative files and descriptor passing answer `Unsupported`; xattrs and ACLs fail as on a filesystem without them.
  - Ctrl-C and closing the console clean up temporary files as SIGINT does. Local paths take `\` and drive letters (`C:` is never a host). Times compare at 100 ns, so unchanged files are not copied again. Read-only files are replaced and deleted. `same_inode` no longer takes Windows' missing inode numbers (0) as one file.
  - Names (WIN-3's rules, in both directions): `:` `?` `*` and the like to the private-use area and back, trailing dots and spaces, non-UTF-8 bytes as lone surrogates. WTF-8 for Windows names with lone surrogates of their own.
  - `rs/scripts/build-release.sh x86_64-pc-windows-gnu` builds `xs-rs.exe` with zstd and xxHash from `third_party/`.
- **Tested:**
  - On Linux: the name mapping's unit tests (`os::tests`, both directions and round trips); the whole suite, unchanged; clippy with `-D warnings` for Linux and for the Windows target.
  - Written, not yet run: `rs/xs-rs/tests/windows.rs` (local copies with `C:\` paths, read-only files, 100 ns times, mapped names on the wire, `--delete`, and pushing and pulling through a Windows server reached by `cmd /c`), run with the unit tests by `.github/workflows/xs-rs-windows.yml` on Windows Server 2025. The Unix integration tests are now `#![cfg(unix)]`.
- **Not done:** a run on a Windows PC and against Linux over real ssh. Names that differ only in case, and reserved names (`CON`, `NUL`...). Windows ACLs, alternate data streams and attributes beyond read-only. File IDs (so no hard-link detection on a Windows source). `--watch` (ReadDirectoryChangesW) and the USN journal (F1). `--install` to Windows, a Windows release asset, iroh (`xs-helper`), `XS_DATA_STREAMS`, Windows on ARM. A blocked read on Windows does not wake for a stop request (no `poll` on pipes).
- **Docs:** [docs/windows.md](docs/windows.md).

---

## 4. Access instead of copy

### F14. Mounts beyond the first

`backlog-mount.md` builds a read-only Windows drive with a block cache and pinned folders. Next steps:

- **The same mount on Linux and macOS**, over FUSE and macFUSE (or FSKit). The protocol and cache are the same. Only the filesystem glue changes.
- **Writes.** Write-back through the cache, with conflict detection against the server's file identity (SRV-10).
- **Offline edits** that sync when the server returns, which leads to F15.

**Size.** M per platform. L for writes.

### F15. Two-way sync

**For.** Two machines that both change the same tree: a laptop and a desktop, or a working tree on two hosts.

**Sketch.**
- Each side keeps the state of the last sync (F2's index, on both ends).
- A run compares each side with that state, applies one-sided changes in the right direction, and reports conflicts. It does not guess at them.
- Deletions propagate only when the other side is unchanged since the last sync.

**Hard parts.**
- Conflict semantics, renames, case-insensitive filesystems, and clocks.
- backlog-gui.md says plainly that two panes do not imply this. It is a different product promise, and Unison and Syncthing show how much care it needs.

**Size.** XL.

### F16. The media source

Planned in `mc.md`:

- the server walks, probes and streams media for the phone and Pi media centres;
- it answers probes from its own disk in milliseconds instead of the client reading megabytes per file.

It depends on F8 and on the request/response session from the mount branch.

---

## 5. Running it day to day

### F17. Named jobs, schedules and history

**For.** Anyone with more than one recurring copy: nightly NAS to off-site, the Pi's backup, the camera drain.

**Sketch.**
- Jobs live in `~/.config/xsync/jobs.toml`, each a source, a destination, options and a schedule. `xs-rs run nas-offsite` runs one.
- `xs-rs schedule` writes the systemd timer or launchd plist, rather than running a scheduler of its own.
- Each run's result goes in a small local history: start, end, files, bytes, errors and exit code. `xs-rs history` and `xs-rs status` read it.
- Notifications on failure only, through the platform's notifier or a command hook.

**Builds on.** P1-15's personal defaults and P2-4's log files.

**Size.** M.

### F18. Plan, review, apply

**For.** Destructive runs (`--delete` on a big tree), and anyone who wants to see before they leap.

**Sketch.**
- `xs-rs --plan plan.json src/ dst/` does everything but write: the itemized changes, bytes to send, deletions.
- `xs-rs --apply plan.json` carries it out, and refuses if either side changed since the plan.
- A deletion guard stops a run that would delete more than N files or N% of the destination unless it is confirmed. That catches the classic empty-source mistake.

**Builds on.** `-n` and itemized output already exist. GUI story G-13 asks for read-only plans.

**Size.** M.

### F19. Pause, resume, and restart after a crash

**For.** Multi-hour transfers over unreliable links, and laptops that sleep.

**Sketch.**
- Pause holds the workers and lets the queues drain.
- A journal records finished directories as they complete. After a crash or a lost connection, a restart skips them without re-listing them, and resumes partial files from their verified prefixes (resume already exists per file).

**Builds on.** GUI stories G-11 and G-12 designed this for the C++ engine. The ideas port.

**Size.** M–L.

### F20. A live dashboard and runtime controls

**For.** Long runs watched by a person.

**Sketch.**
- A full-screen TUI with per-worker activity, the rate over time, what is slow and the remaining estimate.
- Keys change things live: rate limit, worker count, pause.
- The same events as a JSON stream for the GUI (docs/app-protocol.md), and a metrics endpoint for long jobs on servers.

**Builds on.** The NERV-coloured progress display.

**Size.** M.

---

## 6. Moving data in new shapes

### F21. Archives as endpoints

**For.**
- Sending a tree into a single archive on the far side, or out of one.
- Backups to filesystems that hate small files.
- Shipping a tree to a host without xs-rs.

**Sketch.** `xs-rs src/ host:backup.tar.zst` and `xs-rs host:backup.tar.zst dst/`. A tar or zip stream is treated as a destination or source, with the same walk, filters and progress. The C++ engine had archive packing (P3 in rs/backlog.md). This would be a cleaner version on the xs-rs pipeline.

**Size.** M.

**Status (2026-12-08): done, without filters.** Branch `features/f1-zfs-journal`, not pushed yet.

- **Built:** `--pack SRC... ARCHIVE` and `--unpack ARCHIVE DEST`, with `--pack-format=FMT` for a name without a suffix. The archive may be local or on an ssh host (`host:PATH`). The tree is always local.
- **The tools:** xs-rs runs two programs from [xc](https://github.com/s4njee/xc) rather than writing archives itself:
  - `xct`, xc's GNU tar, for the tar formats. It writes POSIX (pax) tar, which keeps nanosecond times, hard links, holes and, with `-X`/`-A`, xattrs and ACLs.
  - `xc` for ZIP, 7z and RAR. It keeps contents, modes, symlinks, and times to the second.
  - xc's own `create`/`extract` was the first choice for everything. It was dropped for tar after a probe showed it drops xattrs, fills in holes, rounds times to the second and writes archives as 0600.
- **Over ssh:** the archive is made or read here, and its bytes go through `ssh host cat`. The far host needs a shell and `cat`, `mv` and `rm`; it needs neither xs-rs nor xc. A ZIP or 7z being unpacked is copied beside the destination first, because xc must seek in it.
- **Safety:** every archive is written to `.NAME.xs-rs-PID.tmp` beside it and renamed into place only when the tool, the copy and the far write all succeeded. A failed or cut run leaves the old archive.
- **Tested:** `tests/archive.rs` (7 tests, with the real xc and xct; they skip with a message when the tools are missing):
  - local tar round trips, checking nanosecond times, hard links, holes and modes;
  - xattrs with `-X`;
  - ZIP through xc;
  - push and pull through fakessh, to a path with a space;
  - `--ignore-existing`;
  - a failing tool leaving the old archive, both locally and remotely;
  - every refusal.
  - Live: packed to and unpacked from apollo (which has no xs-rs or xc), as `.tar.zst` and `.zip`, and the result matched the source. A 7z round trip was checked by hand.
- **Not done:**
  - filters and `--files-from` (the tools take whole trees; xct already reads a NUL-separated list, so this is xs-rs work);
  - progress for tar formats (xct prints none) and `--progress=json`;
  - `--delete`;
  - `--unpack --ignore-existing` for ZIP and 7z;
  - iroh and S3 ends.
  - All of these are refused with a message rather than ignored. What xs-rs needs from xc is in `~/Projects/xc/backlog-xs.md`.
- **Docs:** [docs/archives.md](docs/archives.md), the row in [docs/features.md](docs/features.md), and the README's option table.

### F22. Deduplicate within a transfer

**For.** Trees full of identical files: build outputs, photo exports, game libraries with shared assets.

**Sketch.**
- The sender hashes candidate files of the same size and sends one copy.
- The receiver makes the rest as hard links or reflinks (`--dedup=link|clone|copy`).
- A cross-file delta (the new file as a delta against a similar existing file anywhere in the destination) is the general form. rsync's `--fuzzy` (P2-10) is the narrow form.

**Size.** M for exact copies. L for cross-file deltas.

### F23. Block devices and disk images

**For.** Imaging an SD card, a VM disk or a partition to the NAS, and updating that image cheaply next time.

**Sketch.**
- A device or image is read as one large file.
- Zero blocks are skipped (sparse support exists), and the delta works against the previous image.
- Optional zstd at rest.
- The C++ engine had disk-image writing. Pairs with F6 for versioned images.

**Size.** M.

---

## Choosing

Where the value is, given how this lab uses xs-rs:

| Idea | Value here | Size | Depends on |
|---|---|---|---|
| F1 change journals / F2 destination index | A no-op of a 33M-inode pool in seconds instead of hours. The largest single win for repeated runs. | L / M | — |
| F5 verify and scrub | Trust in the copies that already exist. Cheap, because `-c` does half of it. | M | — |
| F17 named jobs and history | Turns one-off commands into a backup system. | M | P1-15 |
| F4 snapshots | Versioned NAS backups for almost nothing. | M | — |
| F18 plan and apply | Safety for `--delete` on big trees. | M | — |
| F9 direct TCP | The Pi's CPU and 10 GbE's ceiling. | M–L | — |
| F3 watch mode | A new way to use it daily. | L | F2 helps |
| F8, F10, F14, F16 | A platform: one server for transfers, mounts and media. | L each | the mount branch's session |
| F6, F7, F15 | New products in their own right. Only with a clear reason to beat restic, borg or Syncthing. | XL | F1, F2 |

A suggested path:

1. **F5, F17 and F18.** Cheap, and they make the existing engine safer and easier to run.
2. **F2, then F1.** No-ops that scale with change, not with size.
3. **F4.**
4. **F10, F9 and F8**, as a shared server and transport layer under the mount, the media source and remote transfers.
5. **F3 and F19.**
6. The XL products only with a concrete reason.
