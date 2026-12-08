#!/bin/bash
# fast.sh BIN SRC DST OUT [args]: sample the sender every 50 ms (RSS, anon, threads).
BIN=$1; SRC=$2; D=$3; OUT=$4; shift 4
S=/tmp/claude-1000/s/114134530014/scratchpad
$BIN --no-fallback -e $S/wt-dry/tests/fakessh.sh --rsync-path=$BIN -az "$@" $SRC/ fake:$D/ > $OUT.out 2>&1 &
xp=$!; t0=$(date +%s%N)
while kill -0 $xp 2>/dev/null; do
  echo "$(( ($(date +%s%N)-t0)/1000000 )) $(awk '/VmRSS|RssAnon|Threads/{printf "%s%s ", $1, $2}' /proc/$xp/status 2>/dev/null)"
  sleep 0.05
done > $OUT.log
wait $xp; echo "rc=$?" >> $OUT.log
