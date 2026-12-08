import subprocess, sys, time, os
def kids(pid):
    try: return [int(x) for x in open(f'/proc/{pid}/task/{pid}/children').read().split()]
    except OSError: return []
def hwm(pid):
    try:
        for l in open(f'/proc/{pid}/status'):
            if l.startswith('VmHWM'): return int(l.split()[1])
    except OSError: return None
p = subprocess.Popen(sys.argv[1:]); peaks = {}; t0 = time.time()
while p.poll() is None:
    for q in [p.pid] + kids(p.pid):
        h = hwm(q)
        if h: peaks[q] = max(peaks.get(q, 0), h)
    time.sleep(0.05)
print(f"rc={p.returncode} wall={time.time()-t0:.1f}s client={peaks.get(p.pid,0)//1024}MiB peer={[v//1024 for k,v in peaks.items() if k!=p.pid]}MiB")
