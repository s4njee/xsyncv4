#!/bin/bash
# Run the sender with a local receiver over fakessh; every second log the sender's RSS, threads and open files.
S=/tmp/claude-1000/s/114134530014/scratchpad; D=$1; OUT=$2
$S/bin/xs-rs-s3b --no-fallback -e $S/wt-dry/tests/fakessh.sh --rsync-path=$S/bin/xs-rs-s3b -az $JOBS /home/sanjee/Projects/csearchv3/ fake:$D/ > $OUT.out 2>&1 &
xp=$!; t0=$(date +%s)
while kill -0 $xp 2>/dev/null; do
  rss=$(awk '/VmRSS/{print int($2/1024)}' /proc/$xp/status 2>/dev/null); th=$(awk '/Threads/{print $2}' /proc/$xp/status 2>/dev/null)
  big=$(ls -l /proc/$xp/fd 2>/dev/null | awk '{print $NF}' | grep csearchv3 | head -3 | tr '\n' ' ')
  echo "$(( $(date +%s)-t0 )) rss=$rss threads=$th $big"
  sleep 1
done > $OUT.log
wait $xp; echo "rc=$? wall=$(( $(date +%s)-t0 ))" >> $OUT.log
