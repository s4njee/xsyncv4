#!/bin/bash
# Alternate base (7db41ced) and mem (S1+R2+R1) csearchv3 copies freya -> Mac, sampling RSS.
S=/tmp/claude-1000/s/114134530014/scratchpad; O=$S/mem2; MAC=sanjee@192.168.2.1
M=/Users/sanjee/benchmarks/xsbench.noindex/csearch; SRC=/home/sanjee/Projects/csearchv3/
declare -A SND=([base]=$S/rs-target-base/release/xs-rs [mem]=$S/rs-target-recv/release/xs-rs)
one() { # name variant dst
  local name=$1 v=$2 dst=$3
  ssh -o BatchMode=yes $MAC "while true; do ps -axo pid=,rss=,command= | awk -v t=\$(date +%s) '/bin\/xs-rs-$v/ && !/awk/ {print t, \$1, \$2}'; sleep 1; done" > $O/$name.mac &
  local mp=$!
  local t0=$(date +%s.%N)
  ${SND[$v]} --no-fallback --rsync-path=$M/bin/xs-rs-$v -az -j4 --stats $SRC $MAC:$M/$dst/ > $O/$name.out 2>&1 &
  local xp=$!
  while kill -0 $xp 2>/dev/null; do
    for p in $(pgrep -P $xp) $xp; do awk -v p=$p -v t=$(date +%s) '/VmHWM/{print t, p, $2}' /proc/$p/status 2>/dev/null; done
    sleep 1
  done > $O/$name.local
  wait $xp; local rc=$?; local t1=$(date +%s.%N)
  kill $mp; ssh -o BatchMode=yes $MAC "pkill -f 'while true; do ps -axo'" 2>/dev/null
  echo "$name rc=$rc wall=$(echo "$t1 - $t0" | bc)" | tee -a $O/runs.txt
  sleep 20
}
for round in 1 2; do
  for v in base mem; do one $v-initial-$round $v mem-$v-$round; done
done
for v in base mem; do one $v-noop $v mem-$v-1; done
echo MEM-DONE
