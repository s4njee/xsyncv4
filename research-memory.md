# Memory use in xs-rs: where it goes and how to cut it

The many-small-files benchmark in [benchmarks.md](benchmarks.md) sends `~/Projects/csearchv3` from freya to the MacBook Pro. The tree holds 1,345,908 files and 472,330 directories, 1.82M entries in all, 10.5 GiB.

On that run the xs-rs sender peaked at **0.4 to 1.8 GB** of resident memory, and the receiver on the Mac at **1.4 to 1.5 GB**. rsync peaked at **26 to 64 MB**. xs-rs is about three times faster, but it holds roughly 25 times the memory, and the memory grows with the size of the tree rather than the size of a window. This document explains where the memory goes, using the code and measurements, and lists the changes that would bring xs-rs down to rsync's order of magnitude without giving up speed.

Rust is the only implementation under development, so the analysis covers `rs/xs-rs` only.

## 1. What was measured

The sender's peak RSS is `ru_maxrss` of the child processes, recorded by `run.py` (`benchmarks.md` has the full table).

| run | xs-rs -az | rsync -az |
|---|---|---|
| initial copy, -j4 (2 runs) | 1507–1648 MiB | 29–49 MiB |
| initial copy, -j8 | 1568 MiB | |
| initial copy, -j16 | 1797 MiB | |
| no-op (3 runs) | 1162–1380 MiB | 60 MiB |
| delta, 13,459 changed files (2 runs) | 449–1122 MiB | 64 MiB |

The no-op and delta runs vary widely: 449 MiB against 1122 MiB on identical inputs. That spread is the first clue. Peak memory depends on a race between the sender's walk and the receiver's replies, not on any fixed cost.

The receiver on the Mac was measured later, by sampling `ps` every 2 s during the first old-vs-new receiver comparison (§5). It peaks at **1.4–1.5 GB** and never comes down.

## 2. The sender: every listing is kept until the receiver asks for it

### How a directory's entries live

`send_dir` (`transfer/sender.rs`) scans a directory, encodes its listing into a DIR frame, and then stores the scanned entries:

```rust
let sent = Arc::new(SentDir { dest_entries: entries, rel: rel.to_vec() });
dirs[id as usize] = Some(sent.clone());
```

The entry stays in `Sending::dirs` until the receiver's NEED for that directory arrives. `queue_need` then `take()`s it and hands it to the read tasks, which hold it until the needed files have been read. The receiver always sends a NEED, even an empty one, so nothing leaks. The question is how long entries wait.

The walk is far faster than the receiver. freya lists the tree from the ZFS ARC in a few seconds. The Mac generates (lstat, mkdir, compare) at fseventsd-limited speed for the whole run. The only brake on the walk is the 48 MiB outbox (`MAX_QUEUED`), and DIR frames are small and compressed. The receiver's reader also drains them without limit (§3). So the walk finishes long before the receiver has generated most directories, and nearly every `SentDir` in the tree is alive at once. In the no-op run the receiver is faster, NEEDs come back sooner, and fewer are alive at the peak. That is why those numbers vary.

### What one entry costs

`SourceEntry` (scan.rs) and its parts, measured with `size_of` on x86-64:

| type | inline bytes |
|---|---|
| `Attrs` | 168 (of which `XattrSet` 32 and `AclSet` 56, present even without `-X`/`-A`) |
| `EntryMeta` | 296 |
| `SourceEntry` | 344 |

Each entry also makes heap allocations:

| field | content | csearchv3 mean | malloc chunk |
|---|---|---|---|
| `meta.name` | the file name | 13 B | 32 B |
| `path` | full source path | 78 B | 96 B |
| `meta.output_source` | **the same full path again** | 78 B | 96 B |
| `meta.filter_source` | **the same full path a third time** | 78 B | 96 B |

`entry_from` fills all three path fields from the same `path` for every entry, whether or not `PF_OUTPUT` or filters were negotiated:

```rust
output_source: path.as_os_str().as_bytes().to_vec(),
filter_source: path.as_os_str().as_bytes().to_vec(),
...
let mut entry = SourceEntry { meta, path: path.to_path_buf(), also: Vec::new() };
```

That makes about **660 bytes per entry**, and 1.82M entries × 660 B ≈ **1.2 GB**. This matches the no-op peaks. On an initial copy, the 48 MiB outbox, per-worker read buffers and zstd contexts come on top, and with -j16 more of each. That accounts for 1.5–1.8 GB.

After the listing is encoded, the NEED path uses only `path`, `meta.size`, `meta.kind`, `meta.sum`, and `meta.attrs` for xattrs, ACLs and hard links. Encoding uses the rest, and that has already happened.

## 3. The receiver: listings are parsed eagerly and never freed

On the Mac the receiver's RSS climbs steadily for the whole run, to 1.4–1.5 GB (§5). The code shows three places where it grows with the tree.

**3a. The reader queues every DIR frame it reads, without limit.** `Lanes::dirs` is a plain `VecDeque<ParsedDir>`. The reader blocks only on DATA (`write_bytes <= QUEUE_MAX`, 16 MiB). DIR frames arrive before any DATA, because the sender sends data only after a NEED. So early in the run the reader parses the sender's whole walk into `ParsedDir { entries: Vec<EntryMeta>, .. }`, at 296 B plus the name for each entry, and it waits in memory for a worker to generate it. Children whose parent has not been generated go into `DirTable::waiting` instead. That map is unbounded too.

**3b. `RecvDir` is never dropped.** After generate, each directory's state goes into `DirTable::dirs[id]`. That state holds:

- `entries: Vec<EntryMeta>`;
- `existing: Vec<Option<Stat>>`, at about 80 B per entry;
- `dir_created`, `skipped`, `need`, `prefixes`, `delta_candidates`, `bases`.

`RecvDir::received` drops only the open directory handle when the last needed file lands:

```rust
self.need.remove(&idx);
if self.need.is_empty() {
    self.out = None;
}
```

The entry itself stays until the end. Two things keep it alive:

- **Arrival check.** `dir_arrived` uses "is `dirs[parent]` Some" to mean "the parent's generator has run".
- **Final completeness check.** The end-of-run check scans every `RecvDir` for a non-empty `need`.

So the receiver ends every run holding every listing in the tree, at roughly 420 B per entry, or about **750 MB** for csearchv3.

**3c. Directory finals are kept until the end.** Each directory pushes a `FinalDir { path: PathBuf, attrs: Attrs, .. }` so its mode and times can be set after everything inside it. That is about 470k × (168 + full destination path ≈ 128 + bookkeeping) ≈ **150 MB**, sorted and applied in one pass at the end.

## 4. How rsync stays at 30–60 MB

rsync 3.x (protocol ≥ 30) uses *incremental recursion*:

- The sender sends the file list in per-directory segments as it walks.
- It stays only a bounded number of segments ahead of the receiver's generator: the receiver tells it when to continue.
- Each segment is freed on both sides (`flist_free`) once all of its files are done.
- A `file_struct` is packed: about 40–80 bytes plus the basename, with optional fields (link target, rdev, checksum) present only when used. Directory names are stored once and shared.
- Directory mtimes are fixed when each directory's segment finishes, not in one pass at the end.

The memory is therefore O(window), not O(tree), and the window is a few thousand files.

xs-rs already has the right shape:

- per-directory listings;
- NEED as an explicit "done with this listing" signal;
- generation in parallel workers.

It lacks two things: a bound on how far ahead the listings may run, and a compact form for an entry once its listing is encoded or parsed.

## 5. Measured time series

Resident memory sampled every 2 s:

- freya: `VmRSS`/`VmHWM` from `/proc`;
- the Mac: `ps -o rss`.

The runs are an initial copy at -j4, with the old receiver and then the new one (direct creation and per-directory write batches; see benchmarks.md). Each row gives RSS in MiB at each tenth of the run.

| run | wall | host | peak | 10% | 20% | 30% | 40% | 50% | 60% | 70% | 80% | 90% | 100% |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| old receiver | 153 s | freya sender | 957 | 288 | 425 | 198 | 225 | 926 | 875 | 605 | 451 | 422 | 345 |
| | | Mac receiver | 1378 | 319 | 553 | 713 | 860 | 1298 | 1303 | 1223 | 1223 | 1333 | 1333 |
| new receiver | 133 s | freya sender | 380 | 195 | 197 | 184 | 136 | 130 | 171 | 173 | 250 | 209 | — |
| | | Mac receiver | 1480 | 288 | 390 | 505 | 618 | 742 | 976 | 1068 | 1227 | 1480 | 1224 |

What this shows:

- **The receiver grows with the tree, not with time or bytes.** It rises nearly linearly as listings are generated and stays at its peak until the process exits. Its peak is the same, 1.4–1.5 GB, whichever receiver is used, because both keep every `RecvDir` (§3b) and every `FinalDir` (§3c). That is about 800 B per entry, more than the ~500 B estimated from struct sizes in §3b and §3c. The extra is likely the per-directory `HashSet`/`HashMap`s and the allocator's per-allocation overhead on macOS.
- **The sender's peak is a race, and it lost by less when the receiver got faster.** With the old receiver the sender reached 957 MiB. With the new receiver, which answers NEEDs sooner, it reached 380 MiB, on the same tree and source. Across the earlier matrix runs it ranged from 449 MiB to 1.8 GB. The sender's RSS also falls during a run, from 926 MiB to 345 MiB. So `SentDir`s really are freed once NEEDed, and glibc returns the space. The problem is how many are alive at once, not a leak.
- **Neither number is bounded.** A tree twice the size doubles the receiver, and doubles the sender's worst case. On a 64 GB Mac this is harmless. On a NAS or a small VM receiving tens of millions of files, it is not.

## 6. Changes, in order of payoff for effort

Estimates are for csearchv3 (1.82M entries). The measurement for each is the sender's `ru_maxrss` and the receiver's peak `ps` RSS on the same matrix.

### S1. Stop storing the path three times (sender, small change)

- Keep `path` only.
- Fill `output_source` with the path's bytes only when `PF_OUTPUT` is negotiated, and `filter_source` only when filters, `--relative` or `--files-from` are in use. Otherwise leave them as empty `Vec`s, which allocate nothing.
- Better still, make them `Option<Box<[u8]>>` or derive them on demand from `path` at encode time, since `entry_from` builds them from `path` anyway.

**Saves about 190 B per entry: ~350 MB.** No protocol change.

### S2. Keep a compact record after encoding (sender, medium change)

Once the DIR frame is built, `SentDir` needs only what NEED and the read tasks use. Store a `SentEntry` instead of `SourceEntry`:

```rust
struct SentEntry {
    name: Box<[u8]>,  // 16 B + name; the path is the SentDir's path + name
    size: i64,
    kind: u8,
    extra: Option<Box<SentExtra>>, // sum, xattr/ACL/hard-link data: only when negotiated
}
struct SentDir { path: PathBuf, rel: Vec<u8>, entries: Box<[SentEntry]> }
```

Directories, symlinks and devices are never NEEDed for data. They can be dropped from `entries` (keeping an index map), or kept as name-only records.

**About 50 B per entry instead of 660: ~1.1 GB down to ~90 MB** even with no other change. No protocol change.

### S3. Bound the walk-ahead (sender, medium change; the real fix)

Count the entries in `SentDir`s that have been sent but not yet NEEDed. When the count passes a window, the walk workers wait on a condvar that `queue_need` signals; something like 256k entries or 32 MiB of `SentEntry`s would do. This turns the sender's memory into O(window).

- **Deadlock check.** The receiver sends a NEED for a directory once that directory is generated. Generation needs only the parent generated, and the sender walks parents first. The receiver's reader never waits on the sender's walk. So a bounded walk cannot deadlock, as long as the window is at least one directory's listing. A directory bigger than the window must be let through alone.
- **Speed check.** The receiver generates on the order of 10k entries/s here. A 256k-entry window is tens of seconds of lead, far more than it needs to keep its workers fed. The metric to watch is wall time on the no-op run, which is the run most sensitive to listing lead.

With S2 and S3 together, the sender lands around 50 MB here.

### R1. Bound the reader's DIR intake (receiver, small change)

Charge each queued `ParsedDir` its entry count, as DATA is charged by `data_charge`. The reader then waits in `wait_lanes` when parsed-but-ungenerated entries pass a limit, for example 128k, just as it already waits on `QUEUE_MAX` for DATA.

The backpressure then flows through TCP to the sender's outbox, and from there (with S3) to the walk. It needs no protocol change.

There is one caveat. The reader also carries DATA, so a reader blocked on listings must not starve the writes the generator is waiting on. DATA only follows NEEDs, which follow generation, so the generator always makes progress. Even so, the limit should apply only to DIR frames, never block a DATA frame, and be tested with `-j1`.

### R2. Free a `RecvDir` when it is finished (receiver, medium change)

A directory is finished when both hold:

- `need` is empty;
- every child directory listed in it has been generated, which requires counting `T_DIR` entries and decrementing as each child's generate runs.

When it is finished:

- replace `dirs[id]` with a tombstone, for example a bit in a `Vec<u64>` bitset, so `dir_arrived` still knows that the parent was generated;
- keep a counter of outstanding needs, so the end-of-run "incomplete file data" check no longer scans the table.

Child generation (`dir.rs`, the `parent_plus1 != 0` branch) reads these from the parent:

- `dest` and `rel`;
- the child's own row: `entries[pidx]` (kind and name), `dir_created[pidx]`, `existing[pidx]` and `skipped[pidx]`.

The parent's generator can save that row per child directory in a small map until the child's DIR is generated. That removes the remaining reason to keep the whole parent, and with it every file row.

**~750 MB down to a window.**

### R3. Apply directory finals as subtrees finish (receiver, medium change)

With the child counter from R2, a directory's subtree is complete when its own needs and all its children's subtrees are done. Apply its mode and times then, as rsync does at the end of each segment, and drop the `FinalDir`.

The ordering guarantee stays the same: a directory's time is set after everything inside it. If R3 is postponed, at least store the destination-relative bytes and a 32-byte attribute record (mode, mtime, mtime_ns, uid, gid) instead of `PathBuf` + `Attrs`. That alone is ~150 MB → ~60 MB.

### A1. Slim `Attrs` (both sides, mechanical)

- `XattrSet` (32 B) and `AclSet` (56 B) sit inline in every `Attrs`, including every entry, even without `-X`/`-A`. Make them `Option<Box<..>>`, which is 8 B each.
- `atime` is `dead_code` on the send path.
- `hdev`/`ino`/`nlink`/`ctime`/`ctime_ns` are needed only with `PF_HLINK` or `--checksum` races. Move them into the same optional box.

`Attrs` then drops from 168 B to about 40 B. It helps everywhere entries live: `EntryMeta` on both sides, `FinalDir`, and the scan.

### A2. Allocator behaviour (both sides, measure first)

- glibc malloc on freya keeps per-thread arenas. With 8+ sender threads, freed listing memory may not return to the OS. `MALLOC_ARENA_MAX=2` is a free experiment. mimalloc is a larger one.
- The Mac's default zone allocator returns memory differently. Measure there with `footprint` or `vmmap --summary`, not only RSS.

A1 and A2 only pay off once S1 to R3 have removed tree-sized retention. Do them after.

## 7. Guarding against regressions

- Add the sender's `ru_maxrss` and the receiver's peak RSS to `--stats` output, or behind `--debug=mem`, so every benchmark records them without an external sampler.
- Add a test that sends a synthetic wide tree to a local receiver and checks that `VmHWM` stays under a bound that does not grow with entry count. Use, for example, 200k empty files in 50k directories, run twice at 2× the size; peak memory must not double.
- Keep the csearchv3 no-op run in the benchmark matrix. It is the most sensitive to listing retention and takes 17 s.

## 8. Suggested order

1. **S1.** A tiny, safe change, ~30% off the sender.
2. **R2 and R1.** The receiver's whole-tree retention: 1.4–1.5 GB measured on the Mac, growing with the tree.
3. **S2 and S3.** The sender's walk window.
4. **R3.**
5. **A1.**
6. **A2**, measured on both hosts.

Each step is measured on the csearchv3 initial and no-op runs. Wall time must not regress by more than run-to-run noise (±2 s on the initial copy, ±1 s on no-op).
