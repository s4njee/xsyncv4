#!/bin/bash
# S3 on the stand-in: freya sends with r1h or s3 (and neo receives with the same build).
S=/tmp/claude-1000/s/114134530014/scratchpad; H=sanjee@192.168.1.219; B=$S/wt-dry/benchmarks/lab/zero_bench.py; X=/usr/local/sbin/xsbench-helper
declare -A LOC=([r1h]=$S/bin/xs-rs-r1h [s3]=$S/bin/xs-rs-s3)
use() { ssh -o BatchMode=yes $H "cp ~/.local/bin/xs-rs.$1 ~/.local/bin/xs-rs"; }
SSHE='ssh -o BatchMode=yes -o ControlMaster=no -o ControlPath=none -c chacha20-poly1305@openssh.com'
for round in 1 2 3; do for v in s3 r1h; do
  use $v; echo -n "copy $v "
  python3 $B $S/s3/pi-$v.jsonl --host $H --corpus wide400k=$S/zcorp/wide400k --reps 1 --conditions cpu --tools xs --xs ${LOC[$v]} | grep rep1
done; done
for v in s3 r1h; do
  use $v; echo -n "copy100k $v "
  python3 $B $S/s3/pi-$v.jsonl --host $H --corpus wide100k=$S/zcorp/wide100k --reps 1 --conditions cpu --tools xs --xs ${LOC[$v]} | grep rep1
done
ssh -o BatchMode=yes $H "sudo -n $X zero set 400 29 1500 0 0 0 0 >/dev/null; rm -rf ~/xsbench/zero-dst"
# zero_bench removes its destination, so the no-ops start from this copy.
use s3; ssh -o BatchMode=yes $H "sudo -n $X drop-caches >/dev/null && sudo -n $X zero reset >/dev/null && rm -f ~/xsbench/zero.rusage"
t0=$(date +%s%N); ${LOC[s3]} -a --rsync-path='~/.local/bin/zero-exec xs-rs' -e "$SSHE" $S/zcorp/wide400k/ $H:xsbench/zero-dst/; rc=$?
sleep 1; echo "copyd s3 rc=$rc wall=$(( ($(date +%s%N)-t0)/1000000 ))ms $(ssh -o BatchMode=yes $H 'cat ~/xsbench/zero.rusage' | tr '\n' ' ')"
for round in 1 2; do for v in s3 r1h; do
  use $v; ssh -o BatchMode=yes $H "sudo -n $X drop-caches >/dev/null && sudo -n $X zero reset >/dev/null && rm -f ~/xsbench/zero.rusage"
  t0=$(date +%s%N)
  ${LOC[$v]} -a --rsync-path='~/.local/bin/zero-exec xs-rs' -e "$SSHE" $S/zcorp/wide400k/ $H:xsbench/zero-dst/; rc=$?
  sleep 1; echo "noop $v rc=$rc wall=$(( ($(date +%s%N)-t0)/1000000 ))ms $(ssh -o BatchMode=yes $H 'cat ~/xsbench/zero.rusage; grep oom_kill /sys/fs/cgroup/xsbench-zero/box/run/memory.events | head -1' | tr '\n' ' ')"
done; done
# Pulls: the stand-in sends.
for round in 1 2; do for v in s3 r1h; do
  use $v; rm -rf /dev/shm/xs-s3/pull; ssh -o BatchMode=yes $H "sudo -n $X drop-caches >/dev/null && sudo -n $X zero reset >/dev/null && rm -f ~/xsbench/zero.rusage"
  t0=$(date +%s%N)
  ${LOC[$v]} -a --rsync-path='~/.local/bin/zero-exec xs-rs' -e "$SSHE" $H:xsbench/zero-dst/ /dev/shm/xs-s3/pull/; rc=$?
  sleep 1; echo "pull $v rc=$rc wall=$(( ($(date +%s%N)-t0)/1000000 ))ms files=$(find /dev/shm/xs-s3/pull -type f | wc -l) $(ssh -o BatchMode=yes $H 'cat ~/xsbench/zero.rusage; grep oom_kill /sys/fs/cgroup/xsbench-zero/box/run/memory.events | head -1' | tr '\n' ' ')"
done; done
rm -rf /dev/shm/xs-s3/pull
ssh -o BatchMode=yes $H "sudo -n $X zero clear >/dev/null; cp ~/.local/bin/xs-rs.s3 ~/.local/bin/xs-rs"
for v in s3 r1h; do
  use $v; echo -n "small $v "
  python3 $B $S/s3/pi-$v.jsonl --host $H --corpus small=$HOME/Projects/csearchv3/congress/data/93 --reps 1 --conditions wifi --tools xs --xs ${LOC[$v]} | grep rep1
done
ssh -o BatchMode=yes $H "sudo -n $X zero clear >/dev/null; sudo -n $X wifi clear >/dev/null; cp ~/.local/bin/xs-rs.s3 ~/.local/bin/xs-rs; sudo -n $X status | grep -E '^(zero|wifi)='"
echo S3-PI-DONE
