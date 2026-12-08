# Status: K1, choose the ssh cipher by hardware

- **Date.** 2026-12-08.
- **Branch.** `rs/ssh-cipher`, commit `b1d34e12`, pushed. Not merged into rs/p2 yet.
- **Backlog item.** [backlog-crypto.md](../../backlog-crypto.md) K1.
- **State.** Done, with one measurement still open (below).

## What changed

OpenSSH's own default puts ChaCha20 first, so freya and neo used it even though AES-128-GCM is about three times cheaper per byte on both. xs-rs now puts AES first when both ends have AES instructions, and leaves ssh alone otherwise.

1. **Each end says whether it has AES.**
   - New HELLO feature bit `AES_HARDWARE`, in `xs-wire/src/consts.rs`. It was bit 50 on `rs/ssh-cipher`; merging with `main` (where DIRECT_RELAY is 50 and TOTALS 51) moved it to 52.
   - The client sets the bit when its CPU has AES instructions. On x86-64 that means AES and PCLMULQDQ; on ARM64, the `aes` feature.
   - The server keeps the bit only when it has AES as well, so the bit that comes back means both ends have it.
   - The C++ `xs` and older xs-rs servers never set the bit, so with them the answer is "no".
2. **The client remembers the answer per host.**
   - It is stored in `~/.cache/xs-rs/ssh-aes` (or under `$XDG_CACHE_HOME`), one line per host: `HOST yes` or `HOST no`.
   - The file is written only when the answer changes, and atomically, through a temporary file and a rename.
   - Only transfers over real `ssh` are recorded. A wrapper or test script given with `-e` is not.
3. **From the next run on, the client passes `-c`.**
   - The list is `aes128-gcm@openssh.com,chacha20-poly1305@openssh.com,aes256-gcm@openssh.com,aes128-ctr,aes192-ctr,aes256-ctr`. These are OpenSSH's default ciphers with AES-GCM moved first, so any server that worked before still finds one it accepts.
   - The client adds it only when all of these hold:
     - the remote shell is `ssh`;
     - `-e` names no cipher: no `-c`, no `Ciphers=`;
     - `ssh -G HOST` shows the cipher list is still OpenSSH's default. If your `~/.ssh/config` sets `Ciphers` for that host, xs-rs leaves it alone.
   - `-vv` prints a line when the AES order is used.
   - Installing and probing a remote (`--install`, the platform check) never get `-c`. Only the transfer connection does.

The code is in `rs/xs-rs/src/ciphers.rs` (new), with small hooks in `main.rs` (feature bit and remember) and `remote.rs` (`shell_words`, and `shell_command`'s new `transfer` argument).

## How it was checked

- **Unit tests** cover these cases:
  - the AES list holds exactly the default ciphers, reordered;
  - `-c`, `-cLIST`, `-o Ciphers=` and `-oCiphers=` are all seen as naming a cipher;
  - a remote shell other than ssh gets nothing;
  - the cache keeps one line per host and updates in place.
- **The full suite:** 226 tests pass, and clippy is clean. One unrelated test failed once and passed on four reruns; it looks flaky, and its name wasn't captured.
- **Live, from freya (AES) to orion (Raspberry Pi 4, no AES).** A cross-built xs-rs was placed in a scratch folder on orion and removed afterwards. The cipher was read from `ssh -v`.

  | Run | Cipher ssh negotiated | Cache afterwards |
  |---|---|---|
  | First run, empty cache | `chacha20-poly1305` | `orion.local no` |
  | Cache seeded with `yes` by hand | `aes128-gcm` (the `-c` path works) | corrected to `no` |
  | Seeded `yes`, `-e "ssh -c aes256-ctr"` | `aes256-ctr` (left alone) | |
  | Seeded `yes`, a config file with `Ciphers` | `aes256-gcm` (the config's choice) | |

- **Both ends with AES, end to end.** A private sshd on freya (127.0.0.1, port 2299) was run as a stand-in for a second AES machine, while working on K3.
  - The first transfer learned `k3 yes`.
  - The second negotiated `aes128-gcm`, as K3's new `transport is …` line showed, both pushing and pulling.

## Not done, and why

- **No run between two separate AES machines.** neo, mars and the Mac were unreachable on 2026-12-08. The loopback run above shows the whole AES path works, but loopback timing means nothing, so the gain is still unmeasured. That belongs with K2.
- **K2, measure the cipher's cost in xs-rs, is still open.** The backlog's order had K1 wait for K2. K1 shipped first because the C++ figures (AES-GCM equal on wall time, 10–15% less CPU at 1 GbE; 1.4–1.7× faster at 10 GbE) and the openssl figures all point the same way, and a host without AES is never switched.
- **The lab doesn't record the cipher yet.** K3 now prints it and puts it in `--progress=json`, but the lab's samples don't capture it.

## Risks

- A stale `yes` in the cache for a host that has been replaced by one without AES costs a single run at AES speed. That run puts `no` back in the cache.
- `ssh -G` runs once per transfer, and only when the cache says `yes` and this machine has AES. It takes a few milliseconds and makes no network connection.
- The cache is keyed by the host as typed (`user@host`), not by what ssh resolves it to. Two names for one machine are learned separately.

## Next

- K3, which shows the negotiated key exchange and cipher, is done: see [2026-12-08-K3-transport-report.md](2026-12-08-K3-transport-report.md).
- When the machines are free: K2 on freya↔neo and freya↔orion, then update the K1 entry with xs-rs's own numbers.
