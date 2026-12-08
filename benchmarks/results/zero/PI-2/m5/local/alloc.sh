#!/bin/bash
S=/tmp/claude-1000/s/114134530014/scratchpad; L=$S/s3/local; D=/mnt/nvme/xsbench/xs-s3-dst
for r in 1 2 3; do for v in base:xs-rs-m5c: mi:xs-rs-mi: a2:xs-rs-m5c:MALLOC_ARENA_MAX=2; do
  IFS=: read n b e <<<"$v"
  rm -rf $D; sync; echo 3 | sudo -n tee /proc/sys/vm/drop_caches >/dev/null 2>&1
  t0=$(date +%s%N)
  env $e $L/fast.sh $S/bin/$b /home/sanjee/Projects/csearchv3 $D $L/alloc-$n-$r
  t=$(( ($(date +%s%N)-t0)/1000000 ))
  pk=$(awk '{for(i=1;i<=NF;i++) if($i ~ /^VmRSS:/){sub("VmRSS:","",$i); if($i+0>m)m=$i+0}} END{print int(m/1024)}' $L/alloc-$n-$r.log)
  echo "$n r$r peak=${pk}MiB wall=${t}ms $(tail -1 $L/alloc-$n-$r.log)"
done; done | tee $L/alloc.txt
