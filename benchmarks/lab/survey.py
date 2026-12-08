#!/usr/bin/env python3
"""Time-boxed, randomized survey of one directory tree, for building realistic corpora
(research-performance.md, section 11). Records aggregate statistics only: no file or
directory names leave this script (extensions are kept, lower-cased, at most 8 chars).

usage: survey.py OUT.jsonl LABEL PATH [SECONDS] [SKIP,NAMES,...]

Appends one JSON line to OUT.jsonl. SKIP names top-level entries of PATH to leave out.
The walk pops a random pending directory each time, so a walk cut short by SECONDS
still samples across the tree; "truncated" in the output says when that happened.
Run it at low I/O priority (ionice -c3 nice -n19) on a live pool.
"""
import json, os, random, stat, subprocess, sys, time, collections

out, label, root = sys.argv[1], sys.argv[2], sys.argv[3]
budget = float(sys.argv[4]) if len(sys.argv) > 4 else 60
random.seed(label)
SKIP = set(filter(None, sys.argv[5].split(','))) if len(sys.argv) > 5 else set()
now = time.time()
t0 = time.monotonic()
root_dev = os.lstat(root).st_dev

sizes, depths, per_dir, name_len, path_len = [], [], [], [], []
ages = collections.Counter()
ext_count, ext_bytes = collections.Counter(), collections.Counter()
counts = collections.Counter()
hardlinked = 0
sample_files = []  # (size, path) kept in memory only, for the compressibility probe
truncated = False

stack = [(root, 0)]
while stack:
    if time.monotonic() - t0 > budget:
        truncated = True
        break
    # Pop a random pending directory: a time-boxed walk then samples across the tree.
    i = random.randrange(len(stack))
    stack[i], stack[-1] = stack[-1], stack[i]
    d, depth = stack.pop()
    try:
        it = list(os.scandir(d))
    except OSError:
        counts['unreadable_dirs'] += 1
        continue
    counts['dirs'] += 1
    nfiles = 0
    for e in it:
        if depth == 0 and e.name in SKIP:
            continue
        try:
            st = e.stat(follow_symlinks=False)
        except OSError:
            continue
        if st.st_dev != root_dev:
            continue  # another dataset: surveyed on its own
        m = st.st_mode
        if stat.S_ISDIR(m):
            stack.append((e.path, depth + 1))
        elif stat.S_ISLNK(m):
            counts['symlinks'] += 1
        elif stat.S_ISREG(m):
            nfiles += 1
            counts['files'] += 1
            s = st.st_size
            sizes.append(s)
            depths.append(depth + 1)
            name_len.append(len(e.name.encode()))
            path_len.append(len(e.path.encode()) - len(root.encode()))
            if st.st_nlink > 1:
                hardlinked += 1
            base, dot, ext = e.name.rpartition('.')
            ext = ext.lower() if dot and base and len(ext) <= 8 else '(none)'
            ext_count[ext] += 1
            ext_bytes[ext] += s
            a = now - st.st_mtime
            for k, lim in (('1d', 86400), ('7d', 7 * 86400), ('30d', 30 * 86400), ('365d', 365 * 86400)):
                if a <= lim:
                    ages[k] += 1
            if s > 0 and random.random() < 0.02 and len(sample_files) < 4000:
                sample_files.append((s, e.path))
        else:
            counts['other'] += 1
    per_dir.append(nfiles)

def q(v, ps=(10, 50, 90, 99)):
    if not v:
        return {}
    v = sorted(v)
    r = {f'p{p}': v[min(len(v) - 1, int(len(v) * p / 100))] for p in ps}
    r['max'] = v[-1]
    return r

buckets = [('<4K', 4 << 10), ('4K-64K', 64 << 10), ('64K-1M', 1 << 20), ('1M-16M', 16 << 20),
           ('16M-256M', 256 << 20), ('256M-4G', 4 << 30), ('>=4G', 1 << 62)]
hist = {k: [0, 0] for k, _ in buckets}
for s in sizes:
    for k, lim in buckets:
        if s < lim:
            hist[k][0] += 1
            hist[k][1] += s
            break

# Compressibility: zstd -3 on the first 1 MiB of up to 40 sampled files, weighted by bytes read.
random.shuffle(sample_files)
raw = comp = 0
probe = 0
for s, p in sample_files[:40]:
    try:
        with open(p, 'rb') as f:
            data = f.read(1 << 20)
        c = subprocess.run(['zstd', '-3', '-c', '-q'], input=data, capture_output=True).stdout
        raw += len(data)
        comp += len(c)
        probe += 1
    except OSError:
        pass

total = sum(sizes)
res = {
    'area': label,
    'seconds': round(time.monotonic() - t0, 1),
    'truncated': truncated,
    'dirs_seen': counts['dirs'],
    'files_seen': counts['files'],
    'symlinks': counts['symlinks'],
    'hardlinked_files': hardlinked,
    'other': counts['other'],
    'bytes_seen': total,
    'size_quantiles': q(sizes),
    'size_histogram': hist,
    'files_per_dir': q(per_dir, (50, 90, 99)),
    'depth': q(depths, (50, 90)),
    'mean_name_len': round(sum(name_len) / len(name_len), 1) if name_len else 0,
    'mean_rel_path_len': round(sum(path_len) / len(path_len), 1) if path_len else 0,
    'modified_within': {k: round(ages[k] / max(1, counts['files']), 4) for k in ('1d', '7d', '30d', '365d')},
    'top_ext_by_count': ext_count.most_common(8),
    'top_ext_by_bytes': [(k, v) for k, v in ext_bytes.most_common(8)],
    'zstd3_ratio_first_mib': round(raw / comp, 2) if comp else None,
    'zstd_probe_files': probe,
}
with open(out, 'a') as f:
    f.write(json.dumps(res) + '\n')
print(label, res['files_seen'], 'files', round(total / 2**30, 1), 'GiB', 'truncated' if truncated else 'complete')
