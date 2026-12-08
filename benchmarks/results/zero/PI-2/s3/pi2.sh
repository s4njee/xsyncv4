#!/bin/bash
# 1M files on the stand-in with S3, and more small-corpus runs over the shaped link.
S=/tmp/claude-1000/s/114134530014/scratchpad; H=sanjee@192.168.1.219; B=$S/wt-dry/benchmarks/lab/zero_bench.py; X=/usr/local/sbin/xsbench-helper
declare -A LOC=([r1h]=$S/bin/xs-rs-r1h [s3]=$S/bin/xs-rs-s3)
use() { ssh -o BatchMode=yes $H "cp ~/.local/bin/xs-rs.$1 ~/.local/bin/xs-rs"; }
for round in 1 2; do
  use s3; echo -n "copy1m s3 "
  python3 $B $S/s3/pi-s3.jsonl --host $H --corpus wide1m=/dev/shm/xs-s3/zcorp/wide1m --reps 1 --conditions cpu --tools xs --xs ${LOC[s3]} | grep rep1
done
for round in 1 2; do for v in r1h s3; do
  use $v; echo -n "small $v "
  python3 $B $S/s3/pi-$v.jsonl --host $H --corpus small=$HOME/Projects/csearchv3/congress/data/93 --reps 1 --conditions wifi --tools xs --xs ${LOC[$v]} | grep rep1
done; done
ssh -o BatchMode=yes $H "sudo -n $X zero clear >/dev/null; sudo -n $X wifi clear >/dev/null; cp ~/.local/bin/xs-rs.s3 ~/.local/bin/xs-rs; sudo -n $X status | grep -E '^(zero|wifi)='"
echo S3-PI2-DONE
