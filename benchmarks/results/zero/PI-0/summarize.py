import json, sys, statistics as st
from collections import defaultdict
rows = [json.loads(l) for l in open(sys.argv[1])]
raw = {'small': 127406080, 'large': 201338880}
g = defaultdict(list)
for r in rows:
    g[(r['condition'], r['corpus'], r['tool'])].append(r)
print('| condition | corpus | tool | n | settled s (median, range) | MB/s | Pi CPU s | Pi CPU s/GB | Pi CPU s/10k files | tree RSS MiB | freya CPU s | write IOs | fails |')
print('|---|---|---|---|---|---|---|---|---|---|---|---|---|')
for key in sorted(g):
    rs = g[key]
    ok = [r for r in rs if r['exit'] == 0 and r['dst_files'] in (26224, 3)]
    fails = len(rs) - len(ok)
    if not ok:
        print(f'| {key[0]} | {key[1]} | {key[2]} | {len(rs)} | — | — | — | — | — | — | — | {fails} |')
        continue
    w = [r.get('settled_s', r['wall_s']) for r in ok]
    cpu = st.median(r['pi_cpu_s'] for r in ok)
    files = 26224 if key[1] == 'small' else 3
    print(f"| {key[0]} | {key[1]} | {key[2]} | {len(ok)} | {st.median(w):.1f} ({min(w):.1f}–{max(w):.1f}) | "
          f"{raw[key[1]] / 1e6 / st.median(w):.1f} | {cpu:.1f} | {cpu / (raw[key[1]] / 1e9):.0f} | "
          f"{cpu / files * 1e4:.1f} | {max(r['pi_tree_maxrss_mib'] for r in ok):.0f} | "
          f"{st.median(r['local_cpu_s'] for r in ok):.1f} | {st.median(r['pi_io_wios'] for r in ok)/1000:.1f}k | {fails} |")
