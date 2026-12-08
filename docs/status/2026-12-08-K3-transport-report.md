# Status: K3, report the negotiated key exchange and cipher

- **Date.** 2026-12-08.
- **Branch.** `rs/ssh-transport`, made from `rs/ssh-cipher` (K1). Committed, not pushed or merged.
- **Backlog item.** [backlog-crypto.md](../../backlog-crypto.md) K3.
- **State.** Done for the command line. The app protocol and the lab are not covered (below).

## What changed

Until now, nothing showed whether a transfer was post-quantum or which cipher carried it. xs-rs now says so.

- **`-v` and `--stats`.** After the `sent … received …` and `total size is …` lines, a new line:

  ```
  transport is ssh mlkem768x25519-sha256 (post-quantum), cipher aes128-gcm
  ```

  Other forms are `… curve25519-sha256 (classical), cipher chacha20-poly1305`, and `ssh, over an existing ControlMaster connection` when the run reused a connection and so had no key exchange of its own. `--log-file` totals get the same line.
- **`--progress=json`.** The final `complete` record has a new `transport` member:

  ```json
  "transport":{"kind":"ssh","kex":"mlkem768x25519-sha256","cipher":"aes128-gcm@openssh.com","post_quantum":true,"shared":false}
  ```

  It is `null` for local transfers, for remote shells other than ssh, and when the user quietened ssh.

## How it works

ssh prints the negotiated algorithms only in its debug log, so xs-rs reads that log. The code is in `rs/xs-rs/src/transport.rs` (new), with hooks in `remote.rs`, `main.rs` and `progress.rs`.

1. **One `ssh -G HOST` per transfer** (with `-e`'s options) resolves the user's configuration. K1's cipher check now uses the same lookup, so it is not run twice.
2. **ssh's log goes to xs-rs, not to the terminal.** When the resolved `loglevel` is ssh's default, INFO, xs-rs adds `-o LogLevel=DEBUG1 -E <fifo>`.
   - The FIFO sits in a new directory only this user can enter, under `$TMPDIR`.
   - It is deleted as soon as ssh has opened it.
   - The FIFO carries only ssh's own log. The remote program's stderr (per-file errors from the receiver, for example) and ssh's prompts (which use the terminal) don't go through xs-rs at all.
3. **A thread reads the log.**
   - It keeps `kex: algorithm:` and `kex: client->server cipher:`, and notes a ControlMaster session.
   - It drops what DEBUG1 adds: the `debug1:` lines, plus `Authenticated to`, `Transferred:` and `Bytes per second:`.
   - It passes everything else to stderr: host-key warnings, "connection refused", "permission denied".
4. **The user's own ssh settings win.**

   | User's setting | Behaviour |
   |---|---|
   | ssh's default log level | Debug lines are added and filtered out again |
   | Debug output requested (`-v` in `-e`, `LogLevel DEBUG*`) | Every line is shown, as before, and the transport is still recorded |
   | `-q`, `LogLevel QUIET`/`ERROR`, or `-E` in `-e` | Nothing is added, and the transport is unknown |

5. **On failure, xs-rs waits briefly for ssh's last lines.** It waits up to 300 ms, so ssh's own error prints before xs-rs's. On success it doesn't wait at all, as before.

### Why a FIFO and not a pipe

Two simpler designs failed:

- **Passing an inherited pipe (`-E /dev/fd/N`).** This was the first attempt. It doesn't work, because ssh closes every descriptor above stderr when it starts.
- **Piping all of ssh's stderr.** This was rejected. The client returns as soon as the remote says DONE, without waiting for ssh. Remote stderr still in flight at that point would be lost. It used to reach the terminal through the ssh process that was still running.

To make sure ssh can never block opening the FIFO, xs-rs opens the read end first, without blocking, and holds a write end of its own. It drops that write end at ssh's first line.

## How it was checked

- **Unit tests.**
  - The log level decides what is watched: INFO, DEBUG1/3, QUIET, ERROR, `-E`, and no `loglevel` line.
  - The key-exchange lines are kept and hidden.
  - ssh's default-level messages still pass: host-key warning, refused, unresolved, denied, and OpenSSH's own post-quantum warning.
  - ControlMaster and classical exchanges are named.
  - Config lookup goes by keyword.
- **The full suite:** 231 tests pass (226 before, plus 5 new), and clippy is clean.
- **Live, against a private sshd on freya.** It listened on 127.0.0.1:2299 with throwaway host and user keys, and was stopped afterwards. None of your machines was used.

  | Case | Result |
  |---|---|
  | First connection, new `known_hosts` | `Warning: Permanently added …` shown; no debug lines |
  | Push with `-v` | `transport is ssh mlkem768x25519-sha256 (post-quantum), cipher chacha20-poly1305` on the first run, `aes128-gcm` from the second (K1) |
  | Pull with `--stats` | transport line printed; file identical |
  | `--progress=json` | `transport` object in the `complete` record |
  | `-e "ssh -v"` | all 57 debug lines shown, and the transport still reported |
  | `-e "ssh -q"` | no transport line, nothing added |
  | Wrong port | `ssh: connect to host … Connection refused` shown, exit 255 |
  | Remote program writes to stderr | reaches the terminal unchanged |
  | Existing ControlMaster | `ssh, over an existing ControlMaster connection` |
  | xs-rs's own ssh becomes the ControlPersist master | master survives xs-rs's exit and serves the next run |
  | Leftovers | no FIFO directories left in `$TMPDIR` after any case |

## Not done, and why

- **The app protocol's connection events.** The backlog asks for these too, but the app protocol (`docs/app-protocol.md`) is implemented in the C++ `xs`, not in xs-rs. They can be added when xs-rs gains it.
- **The lab doesn't record it yet.** `benchmarks/lab` would need to read `transport` from `--progress=json` and keep it with each sample. That is a small change, but it touches the lab while your machines are running benchmarks.
- **The classical-exchange warning** belongs with K4 (`--require-pq`), which can now build on this: the same log shows when ssh refused a post-quantum exchange.
- **macOS isn't tested.** The FIFO code has a macOS branch (`O_NONBLOCK` differs), but it hasn't run on the Mac, which was unreachable.

## Risks

- **About 5 ms per remote transfer** for `ssh -G`. It makes no network connection.
- **Some DEBUG1 lines may be unknown to the filter.** If an OpenSSH release adds new VERBOSE-level messages without a prefix, they would appear on the user's terminal during a transfer. That is noisy but harmless. The three known ones are filtered.
- **A ControlPersist master started by xs-rs keeps logging at DEBUG1** into the FIFO after xs-rs exits. Its writes fail quietly, and it was shown to keep working.
- **A crash in a tiny window leaves an empty directory.** If xs-rs is killed between starting ssh and ssh opening its log (milliseconds), an empty `xs-rs-ssh-log.*` directory is left in `$TMPDIR`.

## Next

- **K4, `--require-pq`.** This is the next backlog item that needs no measuring. It passes post-quantum-only `KexAlgorithms` and turns ssh's refusal into a clear message, using K3's log reader.
- **When the machines are free:** K2 (measuring the cipher), and the lab change to record `transport` in each sample.
