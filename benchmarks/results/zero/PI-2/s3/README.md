# PI-2, second step: S3 and the sender's buffers

Raw records for `research-performance.md` §16. Builds (sender on freya, receiver as named):

| name | commit | what |
|---|---|---|
| r1h | ae2cca2c | S1, R1, R2: the result of §15 (the Mac's `xs-rs-mem`) |
| s3 | 412e6d6c | S3, the walk window of 32k entries |
| s3b | 72c24b92 | s3, and a large file's range readers hold at most two ranges each |
| s3c | a8aea179 | s3b, and the outbox counts frames until they are written |

- `stand-in.log`, `pi.sh`: neo as the receiver (cpu condition: card limits off) for wide400k and
  wide100k copies, a direct copy then no-ops of wide400k, pulls with neo as the sender, and the small
  corpus over the shaped link. `rss` and `maxrss_kib` are the stand-in's tree.
- `stand-in-1m.log`, `pi2.sh`, `gen1m.py`: a 1M-file tree (10,000 directories of 100 files of 48 B)
  with s3, and more small-corpus pairs.
- `freya-local.txt`: wide400k local copies and no-ops on freya, r1h against s3, `peak.py`.
- `mac/`: csearchv3 freya -> Mac, `-az -j4`, s3 against r1h, two copies and two no-ops each (as
  `../mac/`). `NAME.local` is freya's VmHWM in KiB, so it never falls.
- `mac-ranges/`: two more copies each of s3b and s3.
- `local/`: csearchv3 (and its `congress/data/govinfo/CHRG` subtree) from freya to its own NVMe over
  `tests/fakessh.sh`, sampling the sender's VmRSS: `run1` (s3b, -j4), `run-jdef`/`run-j-j4` (s3b,
  default jobs against -j4), `cmp-*` (s3c against s3b), `chrg` (the subtree, 50 ms samples) and
  `allocator.txt` (s3c, default glibc against `MALLOC_MMAP_THRESHOLD_=262144`).
