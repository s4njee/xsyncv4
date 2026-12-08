# xsync and ZFS

Everything in this project that has to do with ZFS, in one place. Most of it is about
`--journal`, which makes repeat copies of a large ZFS dataset fast, and `--dest-index`, its
partner on the destination side. The rest covers what the benchmarks learned about ZFS and
what is planned next.

You need to know the basics of ZFS for this page: pools, datasets, snapshots, and running
`zfs` as root. You do not need to know how xsync works inside.

| Topic | Where |
|---|---|
| Fast repeat runs from a ZFS source (`--journal`) | [Fast repeat runs with --journal](#fast-repeat-runs-with---journal) |
| Letting a normal user take snapshots | [One-time setup](#one-time-setup) |
| How long a run takes, and when it pays | [What a run costs](#what-a-run-costs) |
| What the snapshots are and when they go away | [The snapshots it keeps](#the-snapshots-it-keeps) |
| Why a run listed everything | [When a run lists everything](#when-a-run-lists-everything) |
| How it stays safe | [Why it is safe, and the one rule you must follow](#why-it-is-safe-and-the-one-rule-you-must-follow) |
| Skipping the destination's listing too (`--dest-index`, any filesystem) | [Fast destinations with --dest-index](#dest-index) |
| ZFS as a destination, and in the benchmarks | [ZFS in the benchmarks](#zfs-in-the-benchmarks) |
| What is planned | [Planned](#planned) |
| Code and tests | [For developers](#for-developers) |

> [!NOTE]
> **Status.** `--journal` is on branch `features/f1-zfs-journal` and not in a release yet. It
> is tested against a stand-in for the `zfs` command (see [For developers](#for-developers)),
> and on a real pool. The real-pool test used OpenZFS 2.4.4 and a raidz2 of hard disks, with a
> user given `zfs allow`. It made a full run, then partial runs after edits, new files,
> deletions, renamed directories and a new tree. Each partial run left the destination
> identical to the source. `--dest-index` is on the same branch and is tested on local
> disks; see [its section](#dest-index).

---

## Fast repeat runs with --journal

### The problem it solves

A normal xs-rs run (like rsync) looks at every file on both sides to find what changed.
On a dataset with a million files that hardly change, such as a ROM library, a photo
archive or a backup, that look is most of the run's time. Every run pays it again, even
when nothing changed.

ZFS already knows what changed. `zfs diff` compares two snapshots and lists only the files
and directories that are different. With `--journal`, xs-rs asks ZFS instead of looking
everywhere.

### What a run does

1. **The destination says where it left off.** A destination that a `--journal` run
   finished cleanly has a small *mark* on its top directory. The mark names the snapshot
   the destination matches.
2. **The sender takes a new snapshot** of the source's dataset, before it reads anything.
3. **ZFS says what changed.** `zfs diff OLD-SNAPSHOT NEW-SNAPSHOT` lists the changes
   between the snapshot in the mark and the new one.
4. **Only those directories are compared.** Each directory with a change is listed in
   full, so new, changed and deleted files are handled exactly as in a normal run,
   `--delete` included. A new or renamed directory is copied whole. Every other directory
   is skipped, and the destination's copy of it is left alone.
5. **The destination records the new mark** if the run finished with exit code 0.
6. **The old snapshot is destroyed.** Between runs there is one snapshot per destination.

The first run has no mark, so it lists everything, as a run without `--journal` would. It
still takes a snapshot and leaves a mark, so the second run is fast.

### What you need

- **The source on a mounted ZFS dataset**, and the `zfs` command on the source host. It
  was written against OpenZFS 2.4 on Linux.
- **xs-rs with `--journal` support on both ends.** The receiving side must keep the mark.
  The C++ `xs` and older xs-rs do not, and with them the run lists everything (it still
  works).
- **A destination that can hold extended attributes**, because the mark is one
  (`user.xs.journal`). ext4, XFS, btrfs, ZFS and APFS can. So can tmpfs from Linux 6.6.
  FAT and exFAT cannot: there every run lists everything.
- **Permission to snapshot the dataset.** Root has it. For another user, see the next
  section.

### One-time setup

Run this as root on the source host, once per dataset. Replace `alice` and `tank/roms` with
the user who runs xs-rs and the dataset that holds the source:

```bash
zfs allow -u alice snapshot,destroy,mount,diff tank/roms
```

| Permission | Why xs-rs needs it |
|---|---|
| `snapshot` | to take the snapshot at the start of each run |
| `diff` | to run `zfs diff` between two snapshots |
| `destroy` | to remove the previous run's snapshot |
| `mount` | ZFS requires it alongside `snapshot` and `destroy` |

To check what a user may do on a dataset:

```bash
zfs allow tank/roms
```

A permission given on a dataset also covers the datasets below it. To undo it:

```bash
zfs unallow -u alice snapshot,destroy,mount,diff tank/roms
```

If you skip this step, `--journal` still works but every run lists everything. Each run
prints the exact `zfs allow` command it needs.

### Using it

Add `--journal` to the command you already run. The source must be one directory written
with a trailing slash, and the run must be recursive (`-r` or `-a`):

```bash
# A local copy, for example onto a USB backup disk
xs-rs -a --delete --journal /mnt/raid6/roms/ /media/backup/roms/

# A push to another machine over ssh
xs-rs -a --delete --journal /mnt/raid6/roms/ nas:/backup/roms/
```

Run it on the host where the source is: as a local copy, or a push. A pull
(`xs-rs host:src/ dst/`) is refused, because only the source host can ask its ZFS what
changed.

Add `-v` to see what it decided. A first run:

```text
journal: the destination has no journal mark (a first run, or the last one did not finish cleanly); listing everything
journal: took snapshot tank/roms@xs-5c1f02aa-20261208-101500
journal: the destination now matches tank/roms@xs-5c1f02aa-20261208-101500
```

A later run:

```text
journal: took snapshot tank/roms@xs-5c1f02aa-20261209-101500
journal: 14 changes since tank/roms@xs-5c1f02aa-20261208-101500: listing 6 directories in full and walking 1 new tree
journal: destroyed snapshot tank/roms@xs-5c1f02aa-20261208-101500
journal: the destination now matches tank/roms@xs-5c1f02aa-20261209-101500
```

To run it on a schedule, put the same command in cron or a systemd timer, as the user you
gave the permissions to. Nothing else is needed: each run picks up from the last.

A dry run (`-n`) compares the mark's snapshot with the live dataset and shows what a real
run would copy. It takes no snapshot and leaves the mark as it is.

### What a run costs

Every `--journal` run takes one snapshot and destroys one. Both wait for the pool to write
out a transaction group. On a raidz2 of hard disks with a scrub running, that measured 2 to
6 seconds each. `zfs diff` took between 15 ms and 1.5 s. The old snapshot is destroyed
while the files are being copied, so on a long run that time is hidden. On a run with
nothing to copy, it is the run's length.

So a run costs a few seconds whatever changed, and saves the time it takes to look through
the whole tree. On that pool, 20,000 small files took 2.7 s to check without `--journal`,
and 7 to 9 s with it. A tree whose full check takes a minute or an hour is where it pays.
To find out for your tree, time one run without `--journal` and two with it, and compare
the third with the first.

### The snapshots it keeps

Snapshots are named `DATASET@xs-KEY-DATE-TIME`, for example
`tank/roms@xs-5c1f02aa-20261208-101500`. The time is in UTC. `KEY` identifies the
destination and the options, so two destinations of the same dataset each keep their own
snapshot and never remove each other's.

To see them:

```bash
zfs list -t snapshot -o name,creation,used -s creation | grep '@xs-'
```

How many there are:

- **Between runs:** one per destination.
- **During a run:** two per destination, the old one and the new one, until `zfs diff`
  has run. Then the old one is destroyed.
- **After a failed run:** none for that destination. Its next run lists everything.

A snapshot keeps the space of files that were deleted or overwritten after it was taken.
On a dataset that changes little, that is small. On a dataset that churns, the `used`
column shows what the snapshot holds, and the next run frees it.

You may destroy an `@xs-` snapshot by hand at any time. The next run for that destination
notices that the snapshot is gone and lists everything. xs-rs only ever destroys snapshots
whose name starts with `xs-`.

### When a run lists everything

A run that cannot trust the journal does a normal full run instead. It never skips work it
is not sure about. The table says why it happens and what to do. Messages that start with
`xs-rs: journal:` are printed unless you give `-q`. The others (`journal: ...`) are printed with `-v`.

| What you see | What it means | What to do |
|---|---|---|
| `the destination has no journal mark` | The first run, or the last run did not finish with code 0, or something else wrote to the destination | Nothing. This run leaves a mark |
| `cannot take a snapshot of DATASET: ... permission denied` | This user may not snapshot the dataset | Run the `zfs allow` command it prints |
| `... is not on a mounted ZFS dataset` | The source is not on ZFS, or `zfs` cannot see the dataset | Nothing to do on other filesystems. `--journal` is ZFS-only for now |
| `cannot run zfs` | The `zfs` command is not on the `PATH` of the user or cron job | Add `/usr/sbin` (or wherever `zfs` is) to `PATH` |
| `other ZFS datasets are mounted inside the source` | A child dataset is mounted under the source. Its changes are not in the parent's `zfs diff` | Add `-x` to leave child datasets out, or run each dataset on its own |
| `the destination's journal mark is from another source or other options` | The mark was made by a run with different options or a different source | Nothing. Keep the options the same from run to run |
| `snapshot ... is gone` or `was replaced` | Someone destroyed the snapshot the mark names | Nothing. This run takes a new one |
| `... gained or lost a hard link` or `... has other hard links` | A changed file has several names. `zfs diff` reports only one of them | Nothing. Hard links that change are rare |
| `the receiving side does not keep journal marks` | The other end is the C++ `xs` or an older xs-rs | Upgrade xs-rs on the receiving side |
| `-L follows symlinks ...` | With `-L` the copy reaches places `zfs diff` does not cover | Drop `-L`, or accept full runs |
| `cannot keep the journal mark on DEST` | The destination cannot store extended attributes | Use a destination filesystem that can |

These options are part of what the mark remembers. Changing any of them between runs makes
the next run list everything, once:

`-r`, `-l`, `-L`, `-p`, `-t`, `-g`, `-o`, `-D` (`--devices`, `--specials`), `--copy-devices`,
`-H`, `-X`, `-A`, `--chmod`, `-E`, `--numeric-ids`, `--chown`, filters (`--exclude`,
`--include`, `--filter`, `-C`), `--delete`, `--delete-excluded`, `-x`, `-u`, `--existing`,
`--ignore-existing`, `--size-only`, `--modify-window`.

### Why it is safe, and the one rule you must follow

Skipping a directory is only safe if the destination's copy of it really matches the
snapshot in the mark. xs-rs keeps that true like this:

- **The mark is removed at the start of every xs-rs run** that writes to the destination,
  with or without `--journal`, before anything is written. This also happens for runs into
  any directory *inside* the destination, and for runs into a directory *above* it (a run
  into `/media/backup` removes the mark on `/media/backup/roms`). To find marks below the
  directory it writes to, xs-rs keeps a note of each mark in `~/.cache/xs-rs/dest` (see
  [Where it keeps its records](#where-it-keeps-its-records)).
- **The mark is written back only at the end of a `--journal` run that exited with code
  0.** An interrupted run, a run with errors (exit code 23 or 24), or a run stopped by
  `--max-delete` leaves no mark.
- **A destination without a mark always gets a full run.**
- **Every doubt lists everything.** A missing or replaced snapshot, changed options, a
  `zfs` error, or `zfs diff` output it does not understand all lead to a full run.

**The rule:** only xs-rs knows to remove the mark. If anything else changes the destination
(you by hand, rsync, the C++ `xs`, a restore from another backup), remove the mark
yourself, or run once without `--journal`:

```bash
# show the mark
getfattr -n user.xs.journal /media/backup/roms

# remove it: the next --journal run lists everything
setfattr -x user.xs.journal /media/backup/roms
```

(`getfattr` and `setfattr` are in the `attr` package.) A plain `xs-rs -a src/ dest/` run
removes it too, as said above.

Two more things to know:

- **Files are read from the live dataset, not from the snapshot.** A file that changes
  while a run is going may be copied in either state. Its change is after the snapshot, so
  the next run's `zfs diff` reports it again and the next run copies it again. Nothing is
  lost. For a copy frozen at one point in time, see `--snapshot-source` under
  [Planned](#planned).
- **Copying the destination copies the mark.** `cp -a` or `rsync -X` of the destination to
  a third place carries `user.xs.journal` along. A `--journal` run from the same source to
  that copy would trust it. If you clone a destination that way, remove the mark from the
  clone.

### Limits

- One source directory with a trailing slash per run: `--journal` refuses several sources,
  `-R` (`--relative`) and `--files-from`.
- The run must be recursive (`-r` or `-a`).
- Local copies and pushes only, not pulls.
- ZFS only. btrfs, APFS and the Windows USN journal are planned (see below). On every other
  filesystem a run lists everything, as before.
- A source that spans several datasets needs `-x`, or one run per dataset.
- With `-L` every run lists everything.

---

<a id="dest-index"></a>

## Fast destinations with --dest-index

### What it does

`--journal` stops the *sender* from looking at directories that did not change. The
*receiver* still looks at its side of every directory the sender lists: it reads the
directory and stats every file in it, to compare them with the source. On a destination
that is slow to stat (a disk that has to seek, a network filesystem, a cold cache) that is
most of a run.

`--dest-index` keeps what the receiver saw at the end of each clean run: every directory's
listing, and the directory's own inode and change time (ctime). On the next run, for each
directory it would read, the receiver stats the directory once. If the inode and ctime are
the ones it kept, it takes the listing from the index instead of reading the directory and
stating every file in it.

It works on any filesystem, and on its own as well as with `--journal`. Together they make
a run with nothing to copy cost a few stats on each side, plus the cost of the snapshot.

```bash
xs-rs -a --journal --dest-index /tank/roms/ /media/backup/roms/
```

It also pairs with `--watch` ([watch.md](watch.md)), which copies changes as they happen: each
of its runs lists only a few directories, and the index spares the receiver the rest.

It works for local copies, pushes and pulls. On a push, the remote xs-rs keeps the index
and needs to be built from the same branch. If it is not, the client warns and the run
goes on without an index.

### The rule

A directory's ctime changes when a file is added, removed or renamed in it, so the receiver
notices those whoever made them. It does **not** change when a file inside is rewritten in
place, or has its mode or owner changed. The receiver would not see that, so it would not
fix the file. So:

**Use `--dest-index` only for a destination nothing but xs-rs writes into.** That is the
same rule as for `--journal`'s mark, and the same fix applies: after anything else changes
the destination, run once without `--dest-index`. A run without `--dest-index` into the
destination, or into any directory above or below it, throws the index away. The next run
with it reads everything and builds a new one.

### When the index is kept

- It is written at the end of a run that exited with code 0. A failed or interrupted run
  leaves no index, so the next run reads everything.
- It is thrown away at the start of every run that writes to the destination, with or
  without `--dest-index`, before anything is written.
- A dry run (`-n`) uses it and leaves it as it was.
- A directory where nothing was written keeps its listing in the index. Any other is read
  again at the end of the run, so the index matches what is on disk.

It cannot be used with `-U` (`--atimes`): reading a file changes its access time without
changing its directory's ctime, so the index could not keep access times right.

### What it saves

On a tree of 100,000 files whose metadata was already in memory, a run with nothing to copy
took the same time with and without the index. `strace` showed where the work went: the
receiver went from about 101,000 stats to about 2,000, and from about 2,000 directory reads
to none. The gain is in those stats, so it shows on a destination where each one costs
something: a pool of hard disks after the cache has gone cold, or a network mount.

### Where it keeps its records

Both features keep small files in `$XDG_CACHE_HOME/xs-rs/dest`, or `~/.cache/xs-rs/dest` if
`XDG_CACHE_HOME` is not set, under the user that runs the receiver (on a push, the user on
the remote machine):

| File | What it is |
|---|---|
| `<hash>.index` | A destination's index (`--dest-index`) |
| `<hash>.mark` | A note that a destination has a `--journal` mark, so a run into a directory above it can find and remove it |

The hash is of the destination's full path. Deleting the directory is always safe. It
costs one full read of each destination, and the marks lose only the cleanup by runs into a
directory above them.

---

## ZFS in the benchmarks

These are findings from benchmarking xs and rsync on hosts with ZFS. They matter if you
measure copy speed on ZFS yourself.

- **Clearing the page cache does not clear ZFS's cache.** ZFS keeps file data in its own
  ARC, which `echo 3 > /proc/sys/vm/drop_caches` does not empty, and the ARC keeps at least
  its minimum size. So a "cold cache" run on ZFS cannot be proven cold this way. The
  benchmark lab treats ZFS cells as warm-cache only, and its helper's `drop-caches` says so
  ([benchmarks/lab/README.md](../benchmarks/lab/README.md),
  [benchmarks/README.md](../benchmarks/README.md)).
- **The ARC is recorded with each run.** `benchmarks/snapshot.py` saves the ARC's size,
  limits and hit and miss counters from `/proc/spl/kstat/zfs/arcstats`. The lab's
  `probe.py` records whether ZFS is loaded and the ARC's size, so a result can be read in
  light of what was cached.
- **`df` on ZFS overstates the space a tiny file takes.** ZFS can report a 128 KiB block in
  `statvfs` even when a small file uses 512 bytes. The large-tree fixture generator
  (`benchmarks/large_tree.py`) therefore reserves 4 KiB of data and 4 KiB of metadata per
  file, rather than one 128 KiB unit.
- **Where ZFS is in the lab.** freya's home directory is a ZFS dataset. Its benchmark root
  is on ext4 (`/mnt/nvme`), and the lab's preflight refuses a root that is not on the
  filesystem declared for it, ZFS included ([benchmarks/lab/hosts.toml](../benchmarks/lab/hosts.toml)). ZFS stays in
  the plan as a second receiving filesystem, to compare with ext4 and tmpfs
  ([experiments.md](../experiments.md), hypothesis H19).
- **The 10 Gb/s pool.** Experiments that copy onto freya's raidz2 pool of spinning disks
  (zstd compression, 128 KiB records) over a 10 Gb/s link are being drafted. They compare
  xs, rsync, the number of receiving workers and the write size.

---

## Planned

| Feature | What it would do | Backlog |
|---|---|---|
| Snapshot the destination after a run | `--snapshot-dest=NAME`: a ZFS or btrfs snapshot of the destination after each clean run, for versioned backups without hard-link farms | F4 in [backlog-features.md](../backlog-features.md) |
| Copy from a snapshot | `--snapshot-source`: take a snapshot of the source first and copy from it, for a copy frozen at one point in time | F4 |
| Journals on other filesystems | btrfs (`find-new`), APFS (FSEvents) and NTFS (USN journal) behind the same `--journal` | F1 |

`--snapshot-source` and `--journal` fit together: a journal run already takes the
snapshot it would copy from.

---

## For developers

| Piece | Where |
|---|---|
| The journal: `zfs` calls, the mark, reading `zfs diff`, choosing what to list, cleanup | `rs/xs-rs/src/journal.rs` |
| Building a listing of only some directories | `scan::build_partial` in `rs/xs-rs/src/scan.rs` |
| Walking new trees inside such a listing | `walk_dir` in `rs/xs-rs/src/transfer/sender.rs` (`WalkTask::walking`) |
| Removing, sending and storing the mark | `run_receiver` and `receive` in `rs/xs-rs/src/transfer/receiver.rs` |
| The records in `~/.cache/xs-rs/dest`: taking marks and the index at the start of a run, storing them at the end | `rs/xs-rs/src/registry.rs` |
| The destination index: listings from it, what a run left untouched, writing it | `rs/xs-rs/src/transfer/receiver/index.rs`, used by `generate` in `receiver/dir.rs` |
| The mark's xattr, kept out of `-X` copies | `JOURNAL_MARK` in `rs/xs-rs/src/xattr.rs` |
| Command-line checks | `journal_usage` in `rs/xs-rs/src/main.rs` |

**On the wire.** The feature bit `JOURNAL` (`1 << 46`) is xs-rs only. The C++ `xs` ignores
unknown bits, so mixed pairs keep working and simply list everything. Only a client asking
for `--journal` offers the bit, and only to a receiving peer. With the bit agreed, the
receiver sends frame `JOURNAL` (64) with its mark (empty if none) just before `DEST`. The
sender answers with `JOURNAL_BEGIN` (65), carrying the new mark, before its first `DIR`. A
receiver without the bit never sees either frame. It still removes marks at the start of
every run it writes to.

`--dest-index` has the feature bit `DEST_INDEX` (`1 << 47`), offered only by a client that
asks for it, and only to a receiving peer. It adds no frames: it only tells the receiver to
use and keep its index. The index file is a version, then per directory its path, its key
(device, inode, ctime) and its entries' stats, then an xxh3 checksum of the whole. A file
that fails the checksum or has another version is ignored.

**The mark** is text:

```text
xs-journal 1
snapshot=tank/roms@xs-5c1f02aa-20261208-101500
guid=8731390193712361881
fingerprint=3f9a0c2d71e4b8a6
```

The GUID catches a snapshot destroyed and taken again under the same name. The fingerprint
is a hash of the dataset's GUID, the source's path inside the dataset, and the options
listed above.

**From `zfs diff` to a listing.** Each line names a change (`-` removed, `+` added, `M`
modified, `R` renamed), a type (`F` file, `/` directory, `@` symlink and so on) and a
path. Non-printable bytes, spaces and backslashes come escaped as `\` and four octal
digits. The rules:

- Anything added, removed, modified or renamed: its directory is listed in full.
- A modified directory is listed in full too.
- An added or renamed directory is walked whole.
- A changed per-directory filter file (`--filter='dir-merge NAME'`, or `.cvsignore` with
  `-C`): its directory is walked whole.
- Directories on the way to those are listed only as far as needed, and marked so the
  receiver deletes nothing else in them.

**Tests.** `rs/xs-rs/tests/journal.rs` runs xs-rs against `rs/xs-rs/tests/fake_zfs.py`, a
stand-in that snapshots by recording each file's inode, type, times and link count, and
answers `zfs diff` from that. xs-rs runs whatever `$XS_RS_ZFS` names in place of `zfs`.
The tests cover a full run then a partial one (local and push), removal of the mark by
other runs, changed options, a lost snapshot, refused permissions, dry runs, failed runs,
hard links, a source off ZFS, filters, and the command-line checks. The unit tests in
`journal.rs` cover reading `zfs diff` output and the mark.

`rs/xs-rs/tests/dest_index.rs` covers `--dest-index`: it proves the index is used (a file
changed in place behind xs-rs's back stays unfixed with the index and is fixed without
it), that what a run changes is in the next index, that runs above or below take the index
away, that failed and dry runs write none, and that `-U` is refused. Both test files point
`XDG_CACHE_HOME` at a scratch directory.

To try it on a real pool without root, give your user the permissions from
[One-time setup](#one-time-setup) on a scratch dataset. Then copy it twice with `-v` and
compare the second run's output and time with the first.
