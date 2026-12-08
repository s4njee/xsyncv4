# PI-2, first step: S1, R1 and R2

Raw records for `research-performance.md` §15. Builds:

| name | commit | what |
|---|---|---|
| base | 7db41ced | before S1, R1 and R2 |
| mem | 5c52dc38 | S1, R2, and R1 holding the reader whenever 32k listed entries wait |
| nor1 | ab487a04 with `LISTED_MAX = usize::MAX` | S1 and R2, no R1 |
| r1h | ae2cca2c | S1, R2, and R1 holding the reader only while no files are owed (the result) |

- `stand-in-*.jsonl`: `zero_bench.py` records on neo, one file per receiver build. `small` is
  `csearchv3/congress/data/93` over the shaped link; `wide100k` and `wide400k` are synthetic
  trees (100 files of about 100 B per directory, 1,000 and 4,000 directories) with the card
  limits off (`cpu` condition). `pi_tree_maxrss_mib` is the receiver's peak RSS.
- `stand-in-r1-variants.log`: wide400k copies alternating r1h, nor1 and mem, then no-ops into
  the finished copy, then three more r1h/nor1 pairs.
- `stand-in-noop-first.log`: the first no-op pairs, base against mem. Its first base line is a
  full copy (the destination had been removed), not a no-op.
- `freya-local.txt`: local copies on freya (sender and receiver both on the desktop).

`mac/`: csearchv3 (1,818,242 entries) from freya to the Mac, `-az -j4`, by `run.sh`. There `mem`
is the final build (ae2cca2c, r1h above) and `base` is 7db41ced. Each run
has `NAME.local` (freya: time, pid, VmHWM KiB), `NAME.mac` (Mac: time, pid, RSS KiB, sampled
every second) and `NAME.out` (`--stats`). `runs.txt` has wall times from the later runs (the
first six lost theirs to a missing `bc`; their sample timestamps give about 130-143 s for
copies). `win-*` runs compare the R1 window on the no-op: `mem` is r1h's 32k entries,
`r128` 128k, `nor1` no bound (receiver builds only; the sender is r1h in all three).
`freya-local-r1h.txt` adds the final build to `freya-local.txt`.
