# Status: K4, `--require-pq`

- **Date.** 2026-12-08.
- **Merge note.** On `xdo/pin`, this was merged with the `--require-pq` that `main` already had. `main`'s parts were kept: xs-helper support, `KexAlgorithms` built in `remote.rs`, and the rsync fallback turned off. The `-e` rewrite for rsync described in item 5 below was dropped. The check after HELLO, `XSYNC_REQUIRE_PQ`, the refusal message, the warning, and the `KexAlgorithms`-in-`-e` refusal were added on top.
- **Branch.** `rs/require-pq`, made from `rs/ssh-transport` (K3), which is made from `rs/ssh-cipher` (K1). Committed, not pushed or merged.
- **Backlog item.** [backlog-crypto.md](../../backlog-crypto.md) K4.
- **State.** Done. The per-host setting waits for personal defaults (P1-15); `~/.ssh/config` covers it meanwhile.

## What changed

A host running OpenSSH older than 9.0 silently falls back to a classical key exchange. Traffic recorded from that session could be decrypted later by a quantum computer. xs-rs can now refuse such hosts, and warns about them otherwise.

### `--require-pq`

Turn it on with `--require-pq` or `XSYNC_REQUIRE_PQ=1` (also `yes` or `true`). `--no-require-pq` overrides the environment.

1. **ssh is held to post-quantum exchanges.** xs-rs adds `-o KexAlgorithms=` with the hybrids the local ssh knows, read from `ssh -Q kex`, in this order:
   - `mlkem768x25519-sha256`
   - `sntrup761x25519-sha512`
   - `sntrup761x25519-sha512@openssh.com`
   - `mlkem768nistp256-sha256`
   - `mlkem1024nistp384-sha384`

   OpenSSH 9.0 to 9.8 know sntrup761 only by its `@openssh.com` name, so servers on those versions qualify, as the backlog's "9.0 or later" says. The `-o` comes after `-e`'s own words and before the host. On the command line it beats `~/.ssh/config`.
2. **ssh's refusal becomes a clear message.** K3's log reader sees ssh's `no matching key exchange method found. Their offer: …`. xs-rs then prints:

   ```
   xs-rs: old does not offer a post-quantum key exchange (OpenSSH 9.0 or later is needed there; it offers curve25519-sha256)
   ```

   It exits with code 4, xs-rs's existing "the peer does not support it" code. ssh's own line is still shown above it. Protocol markers such as `ext-info-s` and `kex-strict-…` are left out of the offer.
3. **The exchange is checked after HELLO.**
   - K3's record must show a post-quantum exchange, or xs-rs stops before any file data is sent.
   - This matters for ControlMaster. A connection that reuses an existing master runs over that master's key exchange, which `KexAlgorithms` cannot touch. In testing, a classical master was reused even with the flag. The check caught it, with a message saying to add `-o ControlPath=none` or close the master.
4. **Exit 4 before connecting** when the flag can't be enforced:
   - the remote shell isn't ssh;
   - `-e` sets `KexAlgorithms` itself (its `-o` would win);
   - the local ssh knows no post-quantum exchange;
   - ssh's log is quiet (`-q`, `LogLevel QUIET`, `-E`) and a ControlPath is configured, so a reused classical master couldn't be detected.
5. **The rsync fallback is held too.** When the remote has no xs-rs and xs-rs falls back to rsync, every `-e`/`--rsh` in the command line is replaced, including inside bundles like `-ae CMD` and `-azessh`. The replacement is the same remote shell plus `-o KexAlgorithms=…`. `--require-pq` itself isn't passed to rsync, which wouldn't know it.
6. **Installing and probing** (`--install`, the platform check) get the same `-o KexAlgorithms=…`.

### A warning without the flag

When K3 shows a classical exchange, xs-rs prints:

```
xs-rs: warning: HOST negotiated a classical key exchange (curve25519-sha256), which a future quantum computer could break from a recording; OpenSSH 9.0 or later on HOST fixes it, and --require-pq refuses such hosts
```

It stays quiet when ssh 10.1 or later has already printed its own `** WARNING: connection is not using a post-quantum key exchange algorithm.` That is the case on freya (10.6), so freya users see only ssh's warning. It also stays quiet with `WarnWeakCrypto no` (read from `ssh -G`), or with `-q` on xs-rs.

### Per host

The backlog asked for a per-host setting in the personal defaults (P1-15), but xs-rs doesn't have personal defaults yet. Until it does, this does the same job, and ssh enforces it for xs-rs, rsync and everything else:

```
Host nas
  KexAlgorithms mlkem768x25519-sha256,sntrup761x25519-sha512,sntrup761x25519-sha512@openssh.com
```

## How it was checked

- **Unit tests:**
  - the PQ list follows what the local ssh knows, for OpenSSH 9.6 and 10.6 output, and an empty list when it knows none;
  - refusal for a non-ssh shell, for `KexAlgorithms` in `-e` (`-o`, `-oKEX…`, any case), and for a quiet log with a ControlPath;
  - the refused offer and ssh's own warning are recorded;
  - the warning is suppressed by `WarnWeakCrypto no`, by ssh's own warning, and for post-quantum exchanges;
  - the rsync fallback's `-e` is replaced in every spelling.
- **The full suite:** 236 tests pass (231 before, plus 5 new), and clippy is clean.
- **Live, on freya only.** Two private sshds on 127.0.0.1 with throwaway keys: port 2299 left at its defaults (post-quantum), and port 2300 limited to `KexAlgorithms curve25519-sha256`, standing in for an old NAS. Both were stopped afterwards, and none of your machines was used.

  | Case | Result |
  |---|---|
  | `--require-pq`, post-quantum host | transfers; `mlkem768x25519-sha256` |
  | `--require-pq`, classical host, push and pull | ssh's line, then "old does not offer a post-quantum key exchange …", exit 4 |
  | `XSYNC_REQUIRE_PQ=1`, classical host | same, exit 4 |
  | `XSYNC_REQUIRE_PQ=1 --no-require-pq` | transfers |
  | No flag, classical host | transfers; ssh 10.6's own three-line warning, not a second one from xs-rs |
  | No flag, classical host, `WarnWeakCrypto=no` | transfers, no warning |
  | `KexAlgorithms` in `-e` | refused before connecting, exit 4 |
  | Remote shell not ssh | refused before connecting, exit 4 |
  | `-q`, post-quantum host | transfers (ssh enforces `KexAlgorithms`) |
  | `-q`, classical host | ssh fails silently, exit 255 (the user asked ssh for silence) |
  | Reused classical ControlMaster, `--require-pq` | refused after HELLO, before any file data, exit 4 |
  | Same, with `-q` | refused before connecting, exit 4 |
  | Same, no flag | transfers, with no warning (see below) |

## Not done, and why

- **No per-host setting in xs-rs's own config.** That needs P1-15, personal defaults, which xs-rs doesn't have. `~/.ssh/config` does the job for now.
- **The rsync fallback wasn't run live.** On freya the remote always finds `~/.local/bin/xs-rs`, so the fallback never triggers, and testing it with `--install` would have overwritten your installed copy. Its argument rewriting is covered by unit tests.
- **`--install` with the flag wasn't run** either, for the same reason.
- **No warning for a reused ControlMaster connection without the flag.** Its exchange can't be seen, so there's nothing to warn about. With the flag, it's refused.
- **The direct and iroh transports.** K4 in the backlog also applies to `--direct` and iroh on `features/f1-zfs-journal`. That's assigned to the session working there.

## Risks

- **An unknown future hybrid could be wrongly refused.** If an OpenSSH release adds a new hybrid with a name other than `mlkem…` or `sntrup…`, `--require-pq` wouldn't list or accept it until `PQ_KEX` and `post_quantum()` are updated. Hosts would still connect through the existing ones.
- **One more `ssh -Q kex` per remote run with the flag.** A few milliseconds, with no connection.
- **A classical master is refused after HELLO.** The remote xs-rs has already started by then, but no file data has moved.

## Next

Of the backlog's first group, K39 (guarding the plain-text mode) lives on `features/f1-zfs-journal`, and K2 and K37 are measurements. The next items that need no machines are K7, a per-transfer seed for XXH3, and K22, SHA-256 in process.
