#!/bin/bash
# S3 against r1h (bin/xs-rs-mem on the Mac): csearchv3 freya -> Mac, -az -j4, sampling RSS on both ends.
S=/tmp/claude-1000/s/114134530014/scratchpad; O=$S/s3/mac; MAC=sanjee@192.168.2.1
M=/Users/sanjee/benchmarks/xsbench.noindex/csearch; SRC=/home/sanjee/Projects/csearchv3/
mkdir -p $O
declare -A SND=([mem]=$S/bin/xs-rs-r1h [s3]=$S/bin/xs-rs-s3)
one() { # name variant dst
  local name=$1 v=$2 dst=$3
  ssh -o BatchMode=yes $MAC "while true; do ps -axo pid=,rss=,command= | awk -v t=\$(date +%s) '/bin\/xs-rs-$v/ && !/awk/ {print t, \$1, \$2}'; sleep 1; done" > $O/$name.mac &
  local mp=$!
  local t0=$(date +%s%N)
  ${SND[$v]} --no-fallback --rsync-path=$M/bin/xs-rs-$v -az -j4 --stats $SRC $MAC:$M/$dst/ > $O/$name.out 2>&1 &
  local xp=$!
  while kill -0 $xp 2>/dev/null; do
    for p in $(pgrep -P $xp) $xp; do awk -v p=$p -v t=$(date +%s) '/VmHWM/{print t, p, $2}' /proc/$p/status 2>/dev/null; done
    sleep 1
  done > $O/$name.local
  wait $xp; local rc=$?; local t1=$(date +%s%N)
  kill $mp; ssh -o BatchMode=yes $MAC "pkill -f 'while true; do ps -ax[o]'" 2>/dev/null
  echo "$name rc=$rc wall=$(( (t1-t0)/1000000 ))ms" | tee -a $O/runs.txt
  sleep 20
}
for round in 1 2; do
  for v in s3 mem; do one $v-initial-$round $v s3-$v-$round; done
done
for round in 1 2; do
  for v in s3 mem; do one $v-noop-$round $v s3-$v-1; done
done
echo S3-MAC-DONE
