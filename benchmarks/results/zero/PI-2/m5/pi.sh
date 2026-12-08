#!/bin/bash
# 1M files on the stand-in: S3 against M5 (buffer reuse and two glibc arenas), alternating.
S=/tmp/claude-1000/s/114134530014/scratchpad; H=sanjee@192.168.1.219; B=$S/wt-dry/benchmarks/lab/zero_bench.py; X=/usr/local/sbin/xsbench-helper
declare -A LOC=([s3]=$S/bin/xs-rs-s3 [m5a]=$S/bin/xs-rs-m5a)
use() { ssh -o BatchMode=yes $H "cp ~/.local/bin/xs-rs.$1 ~/.local/bin/xs-rs"; }
for round in 1 2; do for v in s3 m5a; do
  use $v; echo -n "copy1m $v "
  python3 $B $S/s3/pi-m5-$v.jsonl --host $H --corpus wide1m=/dev/shm/xs-s3/zcorp/wide1m --reps 1 --conditions cpu --tools xs --xs ${LOC[$v]} | grep rep1
done; done
ssh -o BatchMode=yes $H "sudo -n $X zero clear >/dev/null; cp ~/.local/bin/xs-rs.s3 ~/.local/bin/xs-rs; sudo -n $X status | grep -E '^zero='"
echo M5-PI-DONE
