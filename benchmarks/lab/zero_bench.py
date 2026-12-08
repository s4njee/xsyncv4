#!/usr/bin/env python3
"""Fresh copies from this host to the Pi Zero 2 W stand-in, for PI-0 in research-performance.md.

    zero_bench.py OUT.jsonl --host sanjee@neo --corpus NAME=DIR ... [--reps N]
                  [--conditions wifi,cpu] [--tools xs,xs-z,rsync-a,rsync-az,tar-zstd]
                  [--xs PATH] [--profile "400 29 1500 23 18 2000 600"] [--wifi "40000 2 1"]

Each condition sets the stand-in up once:
  wifi  the zero profile and the shaped link; the destination is on the (throttled) disk
  cpu   the zero profile with the disk limits off and an unshaped link: the Pi's CPU
        ceiling (not tmpfs: on a 512 MB board the files themselves would fill the memory)
  disk  the zero profile, the corpus already on the Pi in tmpfs, untarred locally onto the
        throttled disk: the card's ceiling (tool `local-tar` only)

Every run starts with an empty destination, dropped caches and a fresh run cgroup, and
appends one JSON line: wall time, time until the destination is flushed, exit status, this host's CPU (ssh included), and on the
Pi the run cgroup's counters (sshd included) and the process tree's peak RSS. Tools run
in a shuffled order within each repetition.
"""
import argparse
import json
import os
import random
import resource
import shlex
import subprocess
import sys
import time

SSH_CIPHER = ['-c', 'chacha20-poly1305@openssh.com']
SSH_OPTS = ['-o', 'BatchMode=yes', '-o', 'ControlMaster=no', '-o', 'ControlPath=none']
HELPER = 'sudo -n /usr/local/sbin/xsbench-helper'


def remote(host, script, check=True, timeout=600):
    result = subprocess.run(['ssh', *SSH_OPTS, host, script], capture_output=True, text=True, timeout=timeout)
    if check and result.returncode != 0:
        raise SystemExit(f'remote failed ({result.returncode}): {script}\n{result.stderr}')
    return result.stdout


def keyvalues(text):
    out = {}
    for token in text.split():
        if '=' in token:
            key, value = token.split('=', 1)
            try:
                out[key] = float(value) if '.' in value else int(value)
            except ValueError:
                out[key] = value
    return out


def command(tool, xs, src, host, dst):
    ssh = ' '.join(['ssh', *SSH_OPTS, *SSH_CIPHER])
    target = f'{host}:{dst}/'
    if tool in ('xs', 'xs-z'):
        extra = ['-z'] if tool == 'xs-z' else []
        return [xs, '-a', *extra, '--rsync-path=~/.local/bin/zero-exec xs-rs', '-e', ssh, src + '/', target]
    if tool in ('rsync-a', 'rsync-az'):
        extra = ['-z'] if tool == 'rsync-az' else []
        return ['rsync', '-a', *extra, '--rsync-path=~/.local/bin/zero-exec rsync', '-e', ssh, src + '/', target]
    if tool == 'tar-zstd':
        inner = f'zstd -q -d | tar -C {shlex.quote(dst)} -xf -'
        far = f'~/.local/bin/zero-exec sh -c {shlex.quote(inner)}'
        pipeline = (f'tar -C {shlex.quote(src)} -cf - . | zstd -q -3 -T0 | '
                    f'{ssh} {shlex.quote(host)} {shlex.quote(far)}')
        return ['sh', '-c', pipeline]
    if tool == 'local-tar':
        inner = f'tar -C /dev/shm/xszero-src -cf - . | tar -C {shlex.quote(dst)} -xf -'
        return ['ssh', *SSH_OPTS, host, f'~/.local/bin/zero-exec sh -c {shlex.quote(inner)}']
    raise SystemExit(f'unknown tool {tool}')


def run_one(args, condition, corpus, src, tool, rep):
    dst = '~/xsbench/zero-dst'
    remote(args.host, f'rm -rf {dst} && mkdir -p {dst} && {HELPER} drop-caches >/dev/null && {HELPER} zero reset >/dev/null')
    dst_abs = remote(args.host, f'cd {dst} && pwd').strip()
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.monotonic()
    result = subprocess.run(command(tool, args.xs, src, args.host, dst_abs), capture_output=True, text=True)
    wall = time.monotonic() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    # No tool here syncs, so data can still be in the page cache when it exits; the card
    # has to take it all the same. settle_s is the flush that follows.
    remote(args.host, f'sync -f {dst}')
    settled = time.monotonic() - start
    # The sshd session leaves the run cgroup only when the connection closes.
    for _ in range(50):
        stats = keyvalues(remote(args.host, f'/usr/local/sbin/xsbench-helper zero stats'))
        if stats.get('procs', 0) == 0:
            break
        time.sleep(0.1)
    rusage = keyvalues(remote(args.host, 'cat ~/xsbench/zero.rusage 2>/dev/null || true', check=False))
    tree = remote(args.host, f'find {dst} -type f | wc -l; du -sb {dst} | cut -f1').split()
    record = {
        'condition': condition, 'corpus': corpus, 'tool': tool, 'rep': rep, 'wall_s': round(wall, 3),
        'settled_s': round(settled, 3),
        'exit': result.returncode, 'local_cpu_s': round((after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime), 3),
        'pi_cpu_s': round(stats.get('cpu_usage_usec', 0) / 1e6, 3),
        'pi_user_s': round(stats.get('cpu_user_usec', 0) / 1e6, 3),
        'pi_sys_s': round(stats.get('cpu_system_usec', 0) / 1e6, 3),
        'pi_cgroup_peak_mib': round(stats.get('memory_peak', 0) / 2**20, 1),
        'pi_oom_kill': stats.get('memory_events_oom_kill', 0),
        'pi_tree_maxrss_mib': round(rusage.get('maxrss_kib', 0) / 1024, 1),
        'pi_io_wbytes': stats.get('io_wbytes', 0), 'pi_io_wios': stats.get('io_wios', 0),
        'dst_files': int(tree[0]) if tree else None, 'dst_bytes': int(tree[1]) if len(tree) > 1 else None,
        'stderr': result.stderr[-400:],
    }
    with open(args.out, 'a') as out:
        out.write(json.dumps(record) + '\n')
    print(f"{condition:5} {corpus:8} {tool:9} rep{rep} {wall:7.1f}s settled={settled:.1f}s exit={result.returncode} "
          f"pi_cpu={record['pi_cpu_s']:.1f}s rss={record['pi_tree_maxrss_mib']}MiB cg={record['pi_cgroup_peak_mib']}MiB "
          f"files={record['dst_files']}", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('out')
    parser.add_argument('--host', required=True)
    parser.add_argument('--corpus', action='append', required=True)
    parser.add_argument('--reps', type=int, default=2)
    parser.add_argument('--conditions', default='wifi,cpu')
    parser.add_argument('--tools', default='xs,xs-z,rsync-a,rsync-az,tar-zstd')
    parser.add_argument('--xs', default='xs-rs')
    parser.add_argument('--profile', default='400 29 1500 23 18 2000 600')
    parser.add_argument('--wifi', default='40000 2 1')
    parser.add_argument('--seed', type=int, default=1)
    args = parser.parse_args()
    corpora = dict(item.split('=', 1) for item in args.corpus)
    rng = random.Random(args.seed)
    remote(args.host, f'{HELPER} wifi clear >/dev/null; {HELPER} zero clear >/dev/null')
    try:
        for condition in args.conditions.split(','):
            profile = args.profile.split()
            if condition == 'cpu':
                profile[3:] = ['0'] * 4
            remote(args.host, f'{HELPER} zero clear >/dev/null; {HELPER} zero set {" ".join(profile)} >/dev/null')
            if condition == 'wifi':
                remote(args.host, f'{HELPER} wifi set {args.wifi} 3600')
            tools = ['local-tar'] if condition == 'disk' else args.tools.split(',')
            for name, src in corpora.items():
                if condition == 'disk':
                    remote(args.host, 'rm -rf /dev/shm/xszero-src && mkdir -p /dev/shm/xszero-src')
                    subprocess.run(['rsync', '-a', src + '/', f'{args.host}:/dev/shm/xszero-src/'], check=True)
                for rep in range(1, args.reps + 1):
                    order = tools[:]
                    rng.shuffle(order)
                    for tool in order:
                        run_one(args, condition, name, src, tool, rep)
                if condition == 'disk':
                    remote(args.host, 'rm -rf /dev/shm/xszero-src')
            if condition == 'wifi':
                remote(args.host, f'{HELPER} wifi clear >/dev/null')
    finally:
        remote(args.host, f'{HELPER} wifi clear >/dev/null; {HELPER} zero clear >/dev/null; '
                          'rm -rf ~/xsbench/zero-dst /dev/shm/xszero-src', check=False)


if __name__ == '__main__':
    sys.exit(main())
