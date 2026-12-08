# PI-2, M5: the sender's allocator

Results for research-performance.md §17 (commit ee501220).

All local runs copy `~/Projects/csearchv3` to freya's NVMe over `tests/fakessh.sh`, with `-az`,
sampling the sender's VmRSS every 50 ms (`../s3/local/fast.sh`). Caches are dropped before each run.

| File | Builds compared |
|---|---|
| `local/trim-pin.txt` | m5 with `malloc_trim(0)` every second; m5 with `MALLOC_MMAP_THRESHOLD_=262144` |
| `local/arena.txt` (`arena.sh`) | m5 with `MALLOC_ARENA_MAX` unset, 1, 2 and 4 |
| `local/alloc.txt` (`alloc.sh`) | m5 with glibc, with mimalloc, and with `MALLOC_ARENA_MAX=2` |
| `local/final.txt` (`final.sh`, `final-*.log`) | s3c (a8aea179) against ee501220, alternating |

"m5" is the pool, frame and zstd-context changes without the built-in arena limit. The
mimalloc build was an experiment and is not in the tree.

`pi.sh` is the stand-in's 1M-file comparison of S3 against ee501220. It has not run: neo was
unreachable after a network change.
