# Keeping a copy in step with --watch

`--watch` turns one xs-rs command into a copy that keeps itself up to date. It copies the
source once in full, then keeps running: each time something in the source changes, it copies
just that, usually within a second or two. Typical uses:

- a working directory mirrored to another machine as you edit it;
- a camera, scanner or download folder drained to a NAS;
- a small server (a Raspberry Pi, say) kept as a live copy of one directory.

You need to know how to run xs-rs (or rsync) and, for the service section, the basics of
systemd. You do not need to know how xs-rs works inside.

| Topic | Where |
|---|---|
| A first try | [Using it](#using-it) |
| When a change gets copied | [When it copies](#when-it-copies) |
| Copying to another machine | [Over ssh](#over-ssh) |
| Running it all the time | [As a service](#as-a-service) |
| Stopping it, and what the exit codes mean | [Stopping it](#stopping-it) |
| What happens when a copy fails | [When a run fails](#when-a-run-fails) |
| What it cannot do | [Limits](#limits) |
| Code and tests | [For developers](#for-developers) |

> [!NOTE]
> **Status.** `--watch` is on branch `features/f1-zfs-journal` and not in a release yet. It
> is tested on Linux with local copies and with pushes through a stand-in for ssh. The tests
> cover dropped connections, a source directory that disappears, and the command-line checks.

---

## Using it

Add `--watch` to the copy you would run anyway. The source must be one directory, ending in
`/`:

```bash
xs-rs -a --delete --watch ~/Pictures/ /media/backup/pictures/
```

It prints what any run prints, then `xs-rs: watching /home/you/Pictures/ for changes
(Ctrl-C stops)`, and waits. Create, change, rename or delete something under `~/Pictures`
and it is copied to the backup a moment later. With `-v` each run also says what it looked
at:

```text
watch: listing 1 directory in full and walking 0 trees whole
a/new-photo.jpg
```

"Listing a directory in full" means comparing that one directory with the destination, as a
normal run does for every directory. A directory nothing happened in is not looked at at
all. That is what makes each run fast however large the source is. "Walking a tree whole"
means a new (or renamed) directory, copied with everything in it.

Every option you give applies to every run: `--delete`, filters, `-z`, `--bwlimit` and
the rest.

## When it copies

A run starts once the source has been quiet for one second. A burst of changes, like
unpacking an archive, becomes one run, not thousands. `--watch-delay=SECONDS` changes the
wait. It takes fractions (`--watch-delay=0.2`) and anything up to an hour.

A file that is still being written holds the run back until the program writing it closes
it, so a large download is copied once it is finished, not half-done. Something is still
copied at least once a minute, even if a file stays open or the source never goes quiet
(a log file, say). A file that changes after it was copied is copied again by the next run.

Some changes make the next run check everything, like a normal run:

- A file that has other hard links was changed. Its other names are in directories nobody
  saw change.
- The kernel dropped change events, because too many arrived at once (see
  [Limits](#limits)).
- The run before it failed (see [When a run fails](#when-a-run-fails)).

With `-v` such a run says `watch: checking everything`.

## Over ssh

```bash
xs-rs -a --delete --dest-index --watch ~/work/ nas:/tank/work/
```

Each run opens its own ssh connection, as a fresh xs-rs command would. That makes a dropped
connection harmless (the next run simply connects again), but every run pays for an ssh
login. Two things make that cheap:

- **Let ssh reuse one connection.** Add this to `~/.ssh/config` for the host, and every run
  after the first logs in instantly:

  ```text
  Host nas
      ControlMaster auto
      ControlPath ~/.ssh/cm-%r@%h:%p
      ControlPersist 10m
  ```

- **Add `--dest-index`.** Without it, each run reads the destination's copy of every
  directory it lists. With it, the remote xs-rs remembers its side between runs, and a
  directory nothing else touched costs one stat. Its one rule: nothing but xs-rs may change
  files in the destination. See [zfs.md](zfs.md#dest-index), which covers it in full (it
  works on any filesystem).

xs-rs must be installed on the other machine (`xs-rs --install nas`). Unlike a normal run,
`--watch` never falls back to rsync, which could not copy only the directories that changed.
Without xs-rs on the other side, the first run fails and says how to install it.

## As a service

To keep a copy in step all the time, run it under systemd as your own user. Save this as
`~/.config/systemd/user/xs-watch-pictures.service`:

```ini
[Unit]
Description=Keep the NAS copy of ~/Pictures up to date
After=network-online.target

[Service]
ExecStart=%h/.local/bin/xs-rs -a --delete --dest-index --watch %h/Pictures/ nas:/tank/pictures/
Restart=on-failure
RestartSec=30
# 20: stopped while a run was going.
SuccessExitStatus=20

[Install]
WantedBy=default.target
```

Then:

```bash
systemctl --user daemon-reload
systemctl --user enable --now xs-watch-pictures.service
journalctl --user -u xs-watch-pictures.service -f
```

To keep it running while you are logged out, run `loginctl enable-linger` once. The ssh
login must work without a password (a key, with an agent or no passphrase), since nobody is
there to type one.

## Stopping it

Ctrl-C, `kill`, or `systemctl stop` (SIGINT, SIGTERM or SIGHUP) stops it. It prints
`xs-rs: stopped watching` and exits with:

| Code | Meaning |
|---|---|
| 0 | Stopped while waiting for changes: everything seen so far was copied |
| 20 | Stopped during a run: that run was stopped cleanly, leaving no temporary files. Starting the watch again finishes it, since its first run checks everything |
| 23 | The source directory was deleted, moved or unmounted |
| 1, 2, 4 | Bad options, or a receiving side that cannot do what was asked: fix the command |
| anything else | The first run failed; nothing was watched |

`-q` silences its own messages, except the one that says why it stopped on its own.

## When a run fails

The first run must succeed. If it fails, `--watch` exits with that run's code, so a mistake
shows at once.

After that, a run that fails for a reason that may pass is tried again: a dropped connection,
a timeout, a full disk, an unreachable host. The retry checks everything, so nothing that
changed while it was failing is missed. It waits 2 seconds, then 4, 8, 16 and 32, and then
once a minute until a run works. Each failure is reported:

```text
xs-rs: watch: the run failed (code 255); checking everything in 2 s
```

A run that copies most things but not all (code 23, such as a file it may not read, or 24,
files that vanished while it ran) counts as done. It reports the files, as any run does. Those
files are tried again when they or their directory change again, or when you restart the
watch.

## Limits

- **Linux only, for now.** It uses inotify. On other systems (macOS, the BSDs) it prints a
  warning and checks everything once a minute instead. FSEvents on macOS is planned.
- **One watch per directory.** inotify needs one for every directory under the source.
  Linux limits how many each user may have: see yours with
  `sysctl fs.inotify.max_user_watches`. If the source has more directories than that, it
  says so, keeps the watches it has, and also checks everything once a minute. To raise the
  limit, as root:

  ```bash
  echo fs.inotify.max_user_watches=1048576 > /etc/sysctl.d/90-inotify.conf
  sysctl --system
  ```

  Each watch costs about 1 KiB of kernel memory. Directories your filters exclude are not
  watched.
- **Bursts beyond the kernel's queue** (`fs.inotify.max_queued_events`, often 16,384) are
  dropped by the kernel. xs-rs notices, checks everything once, and watches again.
- **Only changes made on this machine are seen.** A network filesystem (NFS, SMB) changed
  by another computer, or some FUSE filesystems, send no events. Watch on the machine that
  has the disk, or run normal copies on a timer.
- **The source must be local**: a local copy or a push, not a pull. Run it on the machine
  that has the source.
- **One source directory, ending in `/`.** It refuses several sources, `--relative`,
  `--files-from` and `--journal`.
- **Symlinks are not followed.** `-L` is refused, since changes inside where a link points
  would go unseen. Plain symlinks are copied as links, as usual.
- **The destination may not be inside the source.** Each run would set off the next.
- **With `-x`, other filesystems under the source are not watched,** as they are not copied.

---

## For developers

| Piece | Where |
|---|---|
| The watch loop, inotify, when a run starts, retries | `rs/xs-rs/src/watch.rs` |
| A run limited to some directories (shared with `--journal`) | `scan::build_partial` in `rs/xs-rs/src/scan.rs`, chosen in `run_sender` (`rs/xs-rs/src/transfer/sender.rs`) |
| Stopping the run in progress on a signal | `stop_watching` in `rs/xs-rs/src/signals.rs` |
| Options | `--watch`, `--watch-delay` and the internal `--watch-child[=FILE]` in `rs/xs-rs/src/cli.rs` |

**Each run is a child process**: the same program (`/proc/self/exe`) with the user's
arguments, after `--watch-child` and, for every run after the first, `--no-progress`. A
child with `--watch-child` does not watch. With `=FILE` it reads the directories to list from
FILE, a temporary file of records (`c` or `w`, a path relative to the source, a NUL), and
lists only those. A child starts with fresh state: counters, error code, temporary-file
registry, log file, connection. Nothing changes on the wire.

**Events to directories.** Each inotify event names a watched directory and an entry in it.
An entry created, deleted, moved, written or given new attributes puts its directory in the
batch to list in full. A directory created or moved in is walked whole and watched. A
directory moved away stops being watched. An event on a watched directory itself (its
attributes) lists its parent. A changed per-directory filter file (`dir-merge`, `.cvsignore`
with `-C`) walks its directory whole and refreshes the watches below. An event on an
excluded entry is ignored.

**Tests.** `rs/xs-rs/tests/watch.rs` starts real watches with `--watch-delay=0.2`. It covers
local copies and pushes, creates, writes, deletes, renames and chmods. It checks that an
untouched directory is not listed, that a hard-linked file sets off a full run, and that
excluded directories set off nothing. It also covers a dropped connection followed by a full
run, the source disappearing, and the command-line checks. Unit tests in `watch.rs` cover the
batch file, exit-code handling, and inotify overflow and moved directories.
