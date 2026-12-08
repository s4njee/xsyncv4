# Transports: how xs-rs reaches the other machine

xs-rs runs a copy of itself on the other machine and talks to it over a pipe. This page is
about what carries that pipe: ssh (the default), or iroh and QUIC through `xs-helper`. It
also covers the faster experiments built on top of them.

You need to know how to use ssh keys and run a command on a server. You do not need to know
how xs works inside.

| Topic | Where |
|---|---|
| Which transport to use | [At a glance](#at-a-glance) |
| ssh, and what xs-rs runs on the far side | [ssh](#ssh) |
| File data on its own TCP connections, with ssh for the login (`--direct`) | [Direct TCP beside ssh](#direct-tcp-beside-ssh) |
| Copying from one server to another (`hostA:src/ hostB:dst/`) | [Between two hosts](#between-two-hosts) |
| What iroh and QUIC are, and why they help | [iroh and QUIC](#iroh-and-quic) |
| Setting up a machine to receive over iroh | [Setting up iroh](#setting-up-iroh) |
| `iroh:` addresses | [Copying over iroh](#copying-over-iroh) |
| Who can connect, and what they can do | [Security](#security) |
| Post-quantum key exchange, and requiring it (`--require-pq`) | [Post-quantum key exchange](#post-quantum-key-exchange) |
| Several streams at once, and parallel TCP | [Going faster](#going-faster) |
| What has been measured | [Measurements](#measurements) |
| What it cannot do yet | [Limits](#limits) |
| Code, wire format and tests | [For developers](#for-developers) |

> [!NOTE]
> **Status.** `iroh:` addresses, `xs-helper`, data streams, `--direct` and copying between two
> hosts are in `main`, merged from branch `features/f1-zfs-journal` on 2026-12-08. None of it is
> in a release yet.
> `xs-helper` is not built by default (see [Setting up iroh](#setting-up-iroh)).

---

## At a glance

| Transport | Address | Use it when | Needs on the far side |
|---|---|---|---|
| Local | `SRC/ DST/` | Both ends are on this machine | Nothing |
| ssh | `host:PATH` | The usual case: you can already ssh to the machine | sshd and xs-rs |
| ssh with `--direct` | `--direct host:PATH` | A fast network (10 Gb/s and up) where ssh's encryption is what limits the copy | sshd and xs-rs, and a TCP port the client can reach |
| iroh | `iroh:ID/PATH` | No ssh login, no port forward or VPN, a laptop or machine behind NAT, a changing network | `xs-helper listen` and xs-rs |
| Between two hosts | `hostA:PATH hostB:PATH` | Copying from one server to another, run from your own machine | sshd and xs-rs on both |
| rsync fallback | `host:PATH` | The far side has no xs-rs: xs-rs runs rsync for you | rsync |

ssh is the fastest and the most tested. Use iroh to reach a machine you otherwise could
not: one behind a home router, with no sshd, or that moves between networks.

---

## ssh

`xs-rs -a src/ host:dst/` runs `ssh host` with a command that starts xs-rs over there. The
first program it finds wins:

1. `xs-rs` on the far side's `PATH`;
2. `~/.local/bin/xs-rs` (where `xs-rs --install host` puts it);
3. what `$XSYNC_REMOTE_PATH` names;
4. the C++ `xs`, on `PATH` or in `~/.local/bin`.

If none is there, xs-rs falls back to rsync with the same options, unless `--no-fallback` or
`XSYNC_FALLBACK=0` says not to. `--rsync-path=PROGRAM` names the far side's program outright.

The ssh command is `-e COMMAND`, `$XSYNC_RSH`, `$RSYNC_RSH`, or plain `ssh`, as with rsync. Your
`~/.ssh/config` applies as usual: ports, keys, jump hosts, and `ControlMaster` to reuse one
login for many runs (see [watch.md](watch.md#over-ssh)).

---

## Direct TCP beside ssh

ssh encrypts everything it carries on one CPU core. On a gigabit network that is plenty. On a
10 Gb/s or faster link, that one core is often what limits the copy, however many cores
the two machines have.

`--direct` keeps ssh for the login and for everything except file contents. ssh still starts
xs-rs on the far side and carries the file lists, the requests and the progress. The file
contents go over separate TCP connections that xs-rs opens itself, one per sending worker.
Each connection is encrypted on its own core.

```bash
xs-rs -a --direct src/ host:dst/          # push
xs-rs -a --direct host:src/ dst/          # pull
xs-rs -a --direct --direct-port=7400 src/ host:dst/
```

### What happens

1. ssh starts xs-rs on the far side, as usual.
2. The far side listens on a TCP port at the address your ssh connection reached. It finds
   that address in `SSH_CONNECTION`, which sshd sets. The port is a random free one, or the
   one `--direct-port=N` names.
3. Inside ssh, it sends back that address, the port, and a random 256-bit key made for this
   transfer only.
4. Your side opens the connections: as many as the sending side has workers (`-j`, 8 by
   default), at most 16. On each one, the two ends prove they hold the key before any file
   data moves.
5. If every connection came up, the file data goes over them. If any did not, all of them
   are closed, xs-rs prints one line saying why, and the copy goes over ssh as it would have
   without `--direct`.

So `--direct` never makes a copy fail. At worst it costs a few seconds while a blocked
connection times out (3 s to connect, 5 s for the key check).

### What you need

- **xs-rs on both machines,** built with `--direct`. With an older xs-rs or the C++ `xs` on
  the far side you see `--direct: the server cannot offer it`, and the copy runs over ssh.
  The rsync fallback ignores `--direct`.
- **A TCP port your machine can reach on the far side.** A host firewall (`ufw`, `firewalld`,
  `nftables`) that drops unknown ports makes `--direct` fall back every time. To let it
  through, open one port and name it with `--direct-port`:

  ```bash
  sudo ufw allow from 192.168.1.0/24 to any port 7400 proto tcp
  xs-rs -a --direct --direct-port=7400 src/ host:dst/
  ```

  A fixed port serves one transfer at a time: a second run to the same machine while the
  first is still setting up finds the port taken and goes over ssh.
- **A route to the address sshd sees.** Over `ProxyJump`, a bastion or a port forward, sshd
  sees the jump host's side of the connection. Your machine usually cannot reach that
  address, so `--direct` falls back. The same happens behind NAT, when sshd is reached through
  a forwarded port.

### What you see

Nothing, when it works. `-vv` adds a line such as
`xs-rs: --direct: file data on 8 TCP connections to 192.168.1.219`. When it falls back, one
line says why and ends with `file data stays on ssh`:

| Message | Why |
|---|---|
| `--direct: the server cannot offer it ...` | The far side's xs-rs is older, or it was not started by sshd (no `SSH_CONNECTION`) |
| `--direct: cannot listen on ADDR:PORT: ...` (from the far side) | The `--direct-port` is in use, or the far side may not listen on it |
| `--direct: the server cannot listen for it` | Follows the line above |
| `--direct: no connection to ADDR:PORT: ...` | A firewall, NAT or a jump host is in the way |
| `--direct is for a remote host over ssh; ignored for ...` | A local copy or an `iroh:` address |

`--stats` and the progress rate count the bytes on the direct connections as well as on ssh.

### How safe it is

- **The key never crosses the network in the clear.** It travels inside ssh and is new for
  every transfer.
- **Every chunk of file data is sealed,** with AES-256-GCM when both machines have AES
  instructions, and with ChaCha20-Poly1305 when either lacks them (a Raspberry Pi 4 or
  older ARM board), where AES costs 2.5 times the CPU. `-vv` says which. Between two hosts
  it is ChaCha20-Poly1305, since your machine cannot see the receiving host's hardware. A changed,
  reordered, replayed or missing chunk stops the transfer with an error. A connection that someone cuts cannot pass
  for one that finished: each connection ends with a sealed end mark.
- **Only the connections that prove the key are used.** A port scanner, another program on
  that port, or a stranger who guesses the port is dropped. The port is open only while the
  connections are being set up, at most 10 seconds, and is then closed.
- **The key is kept out of crash dumps** on Linux while the transfer holds it, and wiped
  afterwards. Profiling the transfer with `perf` or `strace` needs `XS_DUMPABLE=1`.
- **What an observer still sees** is what they see with ssh: that the two machines talk, how
  much, and when. They now also see the extra connections and their port.

---

## Between two hosts

rsync refuses a copy whose source and destination are both on other machines. xs-rs runs it
from your machine:

```bash
xs-rs -a nas:/data/photos/ vps:/backup/photos/            # through your machine
xs-rs -a --direct nas:/data/photos/ vps:/backup/photos/   # from host to host, when it can
```

Use it when you can ssh to both servers but they have no login on each other. You would
otherwise have to copy each server's ssh key to the other or forward your ssh agent.

### What happens

1. xs-rs starts xs-rs on both hosts over ssh: a receiver on the destination's host (B), then a
   sender on the source's host (A). Each one runs as it would for an ordinary push or pull.
2. Your machine passes everything between them. Neither server can tell that the other end
   is not you.
3. B's file list output (`-v`, `-i`), progress, errors and `--stats` are printed on your
   machine, as for a push.

Without `--direct`, the file data goes A → your machine → B, over both ssh connections. That
is fine on a LAN or when your machine sits next to the servers. From a laptop on a home
connection, every byte goes down to the laptop and back up again.

With `--direct`, A listens as it would for `--direct` (at the address your ssh reached it on)
and B connects to it: the file data goes straight from A to B, sealed as in
[How safe it is](#how-safe-it-is). Only the file lists and requests still pass through your
machine. If B cannot reach that address, xs-rs says so in one line and the data goes
through your machine instead.

Since B connects out to A, `--direct` also works when only A accepts connections. Copying
from a public server down to a NAS behind a home router works; the other way round does not.

### What you need

- **ssh from your machine to both hosts,** and xs-rs on both. There is no rsync fallback
  here, since rsync cannot do this either. One ssh host and one `iroh:` address is refused.
  Two `iroh:` addresses go the same way as two ssh hosts, but that has not been tested yet.
- **All the sources on one host.** `hostA:x hostA:y hostB:dst/` works; sources on two hosts, or
  on your machine and a host, are refused.
- **For `--direct`, a route from B to the address your ssh reached A at.** If you reach A by
  a name that only works from your machine (an entry in your `/etc/hosts`, a VPN address, a
  `ProxyJump`), B probably cannot use it. Reach A by an address B can use too.

### What you see

| Message | Why |
|---|---|
| `--direct: from the receiving host, no connection to ADDR:PORT: ...; file data passes through this machine` | B cannot reach A at the address your ssh used: a firewall, NAT or a private address in between |
| `--direct: the sending host cannot offer it ...; file data passes through this machine` | A's xs-rs is older, or it was not started by sshd |
| `--direct: the receiving host's xs-rs cannot connect for it; ...` | B's xs-rs is older than this feature |
| `a copy to another host takes its sources from one host, or from this machine: not both` | Some sources are local and some remote |
| `the sources of a copy between two hosts must all be on one host` | Sources on two different hosts |
| `--journal and --watch run on the source's host: run them there, as a push` | `--journal` and `--watch` need the source on your machine |

`-vv` says where the file data goes: `file data passes through this machine`, or
`--direct: file data on 8 TCP connections from the receiving host to ADDR`.

In `--stats`, "Total bytes sent" and "received" count what passed through your machine, in
both directions. Without `--direct`, each is about the size of the copied data. With it, they
are only the lists and requests. The file counts and sizes are B's.

---

## iroh and QUIC

**QUIC** is the protocol under HTTP/3: an encrypted transport over UDP. Compared with TCP
under ssh:

- **TLS 1.3 is built in,** with no unencrypted mode.
- **One connection carries many independent streams.** A lost packet on one stream does not
  hold up the others.
- **A connection survives an address change.** A laptop moving from Wi-Fi to a phone hotspot
  keeps its transfer going (connection migration).
- **It runs over UDP,** which home routers let out by default and which can punch through NAT.

**iroh** ([iroh.computer](https://iroh.computer)) is a library, by n0, that connects machines
by public key instead of by address:

- **Every machine has an ID:** the public half of an ed25519 key pair, written as 64 hex
  characters. Dialing an ID reaches the one machine holding its secret key. TLS checks that
  key, so nobody in between can stand in for it.
- **Finding the machine.** Each machine publishes its ID with how to reach it (its relay
  server and addresses) through n0's DNS-based lookup. Peers look the ID up there.
- **Getting through NAT.** A connection starts through a **relay server**, which forwards
  encrypted packets it cannot read. Meanwhile both ends try to punch a direct UDP path
  through their routers, and move to it when they can. On most home networks that takes
  well under a second.

xs-rs uses n0's public relay and lookup servers (iroh's `N0` preset). They see each
machine's ID, its IP addresses, and how much traffic is relayed, but never what is inside.
Running your own relay is possible with iroh and not wired up here yet.

**Where QUIC is slow.** Every 1.2–1.5 KB packet is encrypted and handled one at a time in
user space, so the CPU, not the link, sets the speed on a fast LAN. Measured so far it is
well below ssh there (see [Measurements](#measurements)). Its gains are reach and robustness,
not LAN speed.

---

## Setting up iroh

Both machines need xs-rs and `xs-helper`, a separate program from the same source tree. It
is not built by default because iroh brings a few hundred crates:

```bash
cd rs
cargo build --release -p xs-rs -p xs-helper
install -m 755 target/release/xs-rs target/release/xs-helper ~/.local/bin/
```

**1. Each machine's ID.** The first run makes a key in `~/.config/xs-helper/secret.key`
(mode 0600) and prints its public ID. `XS_HELPER_KEY=FILE` uses another key file.

```bash
xs-helper id
```

**2. The receiving machine listens,** allowing the IDs that may connect:

```bash
xs-helper listen --allow ID_OF_YOUR_LAPTOP
```

For each connection it runs `xs-rs --server` as the user running the listener. Options:

| Option | Meaning |
|---|---|
| `--allow ID` | Accept this ID. Repeat for each machine |
| `--allow-any` | Accept any ID. Only for a test |
| `--program PATH` | The program to run (default `xs-rs` from `PATH`) |
| `--port N` | Listen on this UDP port, so peers on the LAN can be told where it is |
| `--tcp-port N` | Accept parallel TCP data streams here (see [Going faster](#going-faster)) |

To keep it running, use a systemd user service, say
`~/.config/systemd/user/xs-helper.service`:

```ini
[Unit]
Description=Accept xs-rs transfers over iroh
After=network-online.target

[Service]
ExecStart=%h/.local/bin/xs-helper listen --allow ID_OF_YOUR_LAPTOP --program %h/.local/bin/xs-rs
Restart=on-failure

[Install]
WantedBy=default.target
```

```bash
systemctl --user daemon-reload
systemctl --user enable --now xs-helper.service
loginctl enable-linger      # keep it running while you are logged out
```

No inbound port has to be opened. Both ends only send UDP out.

---

## Copying over iroh

Write the other machine as `iroh:ID` and then the path. A path after `/` starts in the
listener's home directory; after `:` it works as with ssh, so it may be absolute:

```bash
xs-rs -a --delete src/ iroh:8cce667a…d8/backups/src/     # ~/backups/src/ over there
xs-rs -a iroh:8cce667a…d8:/srv/photos/ photos/           # a pull, from an absolute path
```

Everything else is as with ssh: every option, pushes and pulls, `--dest-index`, and `--watch`
on a push. xs-rs runs `xs-helper connect ID` itself, so you give no `-e`. It finds
`xs-helper` in `$XS_HELPER`, next to xs-rs, or on `PATH`. There is no fallback to rsync.

On the client, these environment variables help:

| Variable | Effect |
|---|---|
| `XS_HELPER_VERBOSE=1` | Print the path as it changes (relay, then direct), and connection statistics at the end |
| `XS_HELPER_PEER_ADDR=IP:PORT` | The listener's address if you know it (its `--port`): the first packet goes straight there, no relay or lookup needed |
| `XS_HELPER_KEY=FILE` | Use this key instead of `~/.config/xs-helper/secret.key` |

With `XS_HELPER_VERBOSE=1` a run starts like this:

```text
xs-helper: path direct Ip(192.168.1.20:47123) rtt 1.67ms
```

---

## Security

- **Only the IDs you allow can connect.** An ID is a public key, so it is safe to paste into
  chat or a config file. The secret key never leaves `secret.key`.
- **An allowed peer can do what an ssh login could do with xs-rs:** read and write any path
  the listener's user can, nothing more. Run the listener as a user that can reach only what
  peers should see. There is no read-only or chroot mode yet (the media design in `mc.md` adds
  read-only exports).
- **The listener runs only its own `--program`,** with `--server` and xs-rs's `--chown=` as
  the only arguments it accepts. It ignores the program the client asks for.
- **Everything is encrypted with TLS 1.3,** relayed or direct. The relay sees only encrypted
  packets.
- **`XS_HELPER_TCP=plain-insecure` is the exception:** file data goes unencrypted over TCP.
  The name says so on purpose, and it is guarded:
  - both ends print a warning on every transfer that uses it;
  - the client refuses unless `XS_HELPER_TCP_ADDR` is a private address (10.x, 172.16–31.x,
    192.168.x, loopback, link-local, IPv6 `fd00::/8`), and the listener refuses data
    connections that come from anywhere else;
  - the old name, `XS_HELPER_TCP=plain`, is refused with a message naming the new one, so a
    setting left in a shell profile gets noticed.

  `aes` encrypts the data and was as fast in every measurement so far (see below).
- **`--direct` over ssh** has its own notes: [How safe it is](#how-safe-it-is).

### Post-quantum key exchange

Someone who records your traffic today could decrypt it years from now, if a large enough
quantum computer is ever built and the key exchange was classical (X25519, ECDH). A
*post-quantum* key exchange closes that gap. Each transport uses a hybrid: a classical
exchange and a post-quantum one together, so the session is safe if either holds.

| Transport | What it uses | Needs |
|---|---|---|
| ssh | `mlkem768x25519-sha256` (ML-KEM), or `sntrup761x25519-sha512` (NTRU Prime) | OpenSSH 10.0 or later uses ML-KEM by default; 9.0 to 9.9 use NTRU Prime. Both ends must have it |
| iroh (`xs-helper`) | `X25519MLKEM768` in TLS 1.3 | `xs-helper` from this branch on both ends. It offers X25519MLKEM768 first and falls back to X25519 with an older peer |
| `--direct` | The key comes inside ssh, so it is as safe as ssh's exchange. The data is sealed with AES-256, which quantum computers do not break | ssh as above |
| `XS_HELPER_TCP=aes` | The key comes inside the iroh connection | iroh as above |

**By default you get post-quantum when both ends support it,** and a classical exchange when
one does not. To refuse a classical exchange instead, add `--require-pq`:

```bash
xs-rs -a --require-pq src/ host:dst/          # ssh: fails if either end lacks a PQ exchange
xs-rs -a --require-pq src/ iroh:ID/dst/       # iroh: fails if the listener is older
xs-helper listen --allow ID --require-pq      # the listener refuses classical clients
```

- **Over ssh,** xs-rs asks your ssh which post-quantum exchanges it knows (`ssh -Q kex`) and
  passes only those: `-o KexAlgorithms=mlkem768x25519-sha256,sntrup761x25519-sha512`. A server
  without one of them fails to connect with ssh's own "no matching key exchange method" error.
  If your own ssh has none (older than OpenSSH 9.0), xs-rs stops before connecting. An
  `-o KexAlgorithms=` in your `-e` command comes first and wins.
- **With `-e` another program,** xs-rs cannot pass the requirement on, so it refuses. Set it in
  that program's own configuration and leave out `--require-pq`. `-e 'xs-helper connect'` is
  understood.
- **Over iroh,** `xs-helper` checks the exchange each connection agreed on as soon as the
  handshake is done, before any byte of the transfer crosses it. It closes a classical one
  with "a post-quantum key exchange is required".
- **The rsync fallback is off with `--require-pq`,** because rsync would start an ssh
  connection of its own without the requirement.
- **Through a jump host (`ProxyJump`),** the requirement covers the connection to the far
  machine, which is tunnelled end to end through the jump host's. The jump connection uses its
  own settings from `~/.ssh/config`.

**To see what you got:** over ssh, xs-rs says which key exchange and cipher the connection
used. `-v` prints it when the connection opens, `--stats` adds it at the end, and
`--progress=json` puts it in the `complete` record:

```text
xs-rs: transport: ssh, key exchange mlkem768x25519-sha256 (post-quantum), cipher chacha20-poly1305@openssh.com
```

For iroh, `XS_HELPER_VERBOSE=1` prints `xs-helper: key exchange with ID: X25519MLKEM768`.

How xs-rs finds out: ssh only says in its debug output, so xs-rs runs it with
`-o LogLevel=DEBUG1` and reads its error output. It keeps the lines about the key exchange and
hides ssh's other debug lines. Warnings, prompts and the remote's own messages still appear as
before. It leaves ssh alone, and reports nothing, when:

- your `-e` sets `-v`, `-q` or `-o LogLevel=`;
- `XS_TRANSPORT_REPORT=0` is set;
- the remote shell is not `ssh`.

A connection shared through `ControlMaster` made its key exchange earlier, so the report says
"over a shared connection" instead.

**What stays classical:** identities and signatures. ssh host keys and user keys, and iroh
IDs, are ed25519 (or RSA, ECDSA). A quantum computer could one day forge them, but only to
impersonate a machine at that time, not to read what was recorded before. xs-rs does not
use post-quantum signatures anywhere.

---

## Going faster

These are switches for experiments and benchmarks, not defaults.

**Data streams** (`XS_DATA_STREAMS=N` on the client, 1 to 64). File data goes over N extra
streams, one per sending worker, beside the stream that carries listings and requests. Each
stream is read, encrypted and written by its own thread on both ends. xs-rs and xs-helper
agree on it themselves (feature bit `DATA_STREAMS`). It never happens over ssh or with the
C++ xs.

```bash
XS_DATA_STREAMS=4 xs-rs -a src/ iroh:ID/dst/
```

On the helper, two more knobs decide what carries those streams:

| Variable (client) | Effect |
|---|---|
| `XS_HELPER_CONNECTIONS=K` | Spread the data streams over K more QUIC connections (up to 16), each with its own UDP socket and congestion control |
| `XS_HELPER_TCP=aes` (or `plain-insecure`), with `XS_HELPER_TCP_ADDR=IP:PORT` | Carry each data stream on a TCP connection of its own to the listener's `--tcp-port`. `aes` seals each direction with AES-256-GCM, keyed per transfer over the iroh connection. `plain-insecure` does not encrypt, and works only between private addresses. Listings and requests stay on iroh |
| `XS_APPLE_FAST=1` | macOS only: use the batched UDP send and receive calls (`sendmsg_x`) |

**xs-blast** (`rs/xs-blast`) is a separate prototype: a rate-based UDP transport, in the
manner of Aspera's FASP. It seals 64 KiB at a time and repairs losses with RaptorQ codes
instead of retransmitting. It carries one byte stream and is not yet joined to xs-rs. Its
README explains it.

---

## Measurements

All from the `iroh` branch's notes, on a Mac and a Linux machine ("mars") joined by a direct
cable, copying 8 files of 256 MiB with xs-rs. No Linux-to-Linux numbers are recorded yet.
`rs/xs-helper/linux-bench.sh` is written to produce them.

| Transport | Push | Pull |
|---|---|---|
| ssh | 365–374 MB/s | 396–693 MB/s |
| iroh, QUIC, 1–5 connections | 32–97 MB/s | 52–91 MB/s |
| iroh control, 8 TCP data streams (`XS_HELPER_TCP`, `plain-insecure` or `aes`) | 380–383 MB/s | 710–718 MB/s |

- **QUIC is CPU-bound:** about 33 µs of CPU per packet in iroh's UDP path on macOS, with no
  loss and no congestion limit. More connections or Apple's batched UDP calls did not change
  that much.
- **Parallel TCP, sealed or not, matched ssh on push and beat it on pull.** Sealing cost
  nothing measurable, since each stream is sealed on its own core where ssh seals on one.
  The push looked limited by mars's USB network adapter.
- **On the internet:** a first run copied a 94 MB project tree in 4 s. It started through n0's
  relay (205 ms round trip) and was on a direct path within a second.
- **On this machine (loopback):** a push, a pull and a 4-stream push of a 20 MB file and 200
  small files each finished in about 110 ms, over a direct path.

**`--direct` over ssh,** 2026-12-08, from freya (x86-64) to neo (aarch64) over a 1 Gb/s LAN,
4 files of 128 MiB, two runs of each:

| | Push | Pull |
|---|---|---|
| ssh | 107–113 MB/s | 107–108 MB/s |
| `--direct`, 8 connections | 113 MB/s | 113 MB/s |

Both fill the gigabit link, so this shows only that `--direct` works on a real network, through
a real sshd, at full speed. The gain is expected where ssh's one core is the limit: 10 Gb/s
and up. The helper's TCP streams above are the same idea and beat ssh on the pull there. No
10 Gb/s figure for `--direct` itself is recorded yet.

---

## Limits

- **`xs-helper` must be on both machines and a listener running** on the receiving one. It is
  not in the release builds yet.
- **Linux and macOS.** Windows is not supported.
- **No read-only or restricted mode:** an allowed peer has the listener user's access.
- **`xs-rs --install` works over ssh only,** not over iroh.
- **n0's public relay and lookup servers are used,** with no switch yet for your own.
- **QUIC through iroh is slower than ssh on a fast LAN.** For speed there, use ssh, or the
  helper's parallel TCP streams.
- **With the C++ `xs` as `--program`** it works, without data streams.
- **`--require-pq` needs ssh or `xs-helper` as the remote shell,** and turns off the rsync
  fallback. Identities and signatures stay classical (ed25519).
- **`--direct` needs a route from the client to the address sshd sees** (no jump host, no NAT
  in between) and xs-rs on both ends. Otherwise it falls back to ssh. It does nothing for
  `--list-only`, local copies or `iroh:` addresses.
- **Between two hosts,** both must be reached the same way (ssh or `iroh:`), with all the
  sources on one of them. `--journal`, `--watch` and the rsync fallback are not available.
  With an older xs-rs on the receiving host, `--stats` shows 0 for its file counts and sizes.
  It has been tested through a stand-in for ssh on one machine, not yet between two real hosts.

---

## For developers

| Piece | Where |
|---|---|
| `iroh:` addresses | `parse_iroh` in `rs/xs-rs/src/cli.rs`; `helper_command` and `spawn_peer` in `rs/xs-rs/src/main.rs` |
| Data streams in xs-rs: pipes, the hello bit | `DataStreams` in `rs/xs-rs/src/main.rs` |
| Data streams: sending and receiving | `data_tx`, `finish_data` in `rs/xs-rs/src/transfer/sender.rs`; `data_reader` in `rs/xs-rs/src/transfer/receiver.rs` |
| The helper: keys, listener, connect, TCP streams | `rs/xs-helper/src/main.rs` (its header comment has the wire format) |
| `--direct`: listening, the key check, sealed records | `rs/xs-rs/src/direct.rs` (its header comment has the wire format) |
| `--direct`: when it is asked for and settled | `serve_direct`, `request_direct` and `data_streams` in `rs/xs-rs/src/main.rs` |
| Post-quantum: ssh's `KexAlgorithms`, the helper's environment | `require_pq` in `rs/xs-rs/src/remote.rs`; `require_pq_of_helper` in `rs/xs-rs/src/main.rs` |
| Post-quantum in the helper: group order, the check after each handshake | `crypto_provider` and `KeyExchange` in `rs/xs-helper/src/main.rs`; its tests run two endpoints on loopback |
| `--require-pq` tests | `rs/xs-rs/tests/post_quantum.rs` (a fake `ssh` that answers `-Q kex`) |
| `--direct` tests | `rs/xs-rs/tests/direct.rs` (through `tests/fakessh.sh`, with `SSH_CONNECTION` set) and the unit tests in `direct.rs` |
| Between two hosts: starting both servers, passing frames, `--direct` from host to host | `rs/xs-rs/src/relay.rs`; `open_peer` and `configure_peer` (the client's half of the handshake, shared with ordinary runs) and `connect_for_relay` in `rs/xs-rs/src/main.rs` |
| Between-two-hosts tests | `rs/xs-rs/tests/between_hosts.rs` (fakessh for both hosts; one host in a network namespace of its own, `unshare -rn`, for the unreachable case) |
| The UDP prototype | `rs/xs-blast/` |
| Benchmarks | `rs/xs-helper/bench.sh`, `quic-bench.sh`, `tcp-bench.sh`, `linux-bench.sh`; `rs/xs-blast/compare.sh` |
| The media-source design that builds on this | `mc.md` |

**Feature bit.** `DATA_STREAMS` is `1 << 48`. It was `1 << 40` on the `iroh` branch, which
`DRY_RUN` took on `main`. It moved when that branch was merged, so an xs-rs built from the old
`iroh` branch does not agree on it with this one. xs-rs advertises it only when the transport
handed it data streams: `XS_DATA_STREAMS=N` on a client, or `XS_DATA_OUT_FDS` and
`XS_DATA_IN_FDS` from the helper on a server.

**`--direct` on the wire.** Feature bit `DIRECT_TCP` is `1 << 49`. A client sets it for
`--direct`. A server keeps it only when `SSH_CONNECTION` gives it an address. After the
configuration frames (not for a listing), the client sends `DIRECT_REQUEST` (66: streams, port).
The server answers `DIRECT_OFFER` (67: address, port, 32-byte key; port 0 declines). The client
then sends `DIRECT_DONE` (68: one byte, 1 if every connection came up). Each connection
carries a one-byte stream index in the clear, then records: a u32 little-endian length and an
AES-256-GCM record whose plaintext starts with its kind (data, end, hello, ack). The nonce is
the direction, the index and a counter. From there, DATA frames flow as with `DATA_STREAMS`,
one stream per sending worker. When both bits are negotiated and the direct connections came
up, they are used instead of the transport's pipes. The cipher is `ring`, pinned in
`rs/xs-rs/Cargo.toml`.

**Between two hosts on the wire.** Each server gets the HELLO it would get from an ordinary
client: the receiver one for a push, the sender one for a pull. Bits that only one end acts on
(progress acknowledgments, sparse, fsync, the dest index and so on) may differ between them.
All others must match, or the receiver is started again with the sender's set. The client
passes every frame on, except the receiver's OUTPUT, PROGRESS and TOTALS, which it keeps, and
non-fatal MSG frames, which it prints. A fatal MSG is printed and passed on without its text,
so the other server stops without printing it a second time. Two xs-rs-only bits go to the
receiver only. `TOTALS` (`1 << 51`) asks it to send its `--stats` counts in a TOTALS frame (70)
before DONE. `DIRECT_RELAY` (`1 << 50`, with `--direct`) makes it wait, after the configuration
frames, for DIRECT_CONNECT (69). That frame holds a u32 big-endian stream count, then the
sender's DIRECT_OFFER. The receiver connects as a `--direct` client would and answers
DIRECT_DONE: one byte, then the reason as text when it is 0. The client passes the byte on to
the sender as its own DIRECT_DONE. A sender that cannot offer is skipped: the receiver gets a
declined offer (port 0).

**Crypto libraries.** `xs-helper` and `xs-blast` use aws-lc-rs: iroh with its `tls-aws-lc-rs`
feature in place of `tls-ring`, and aws-lc-rs's `aead` for their own AES-256-GCM. aws-lc-rs has
the ML-KEM that rustls's ring provider lacks. It is C underneath, so building them needs a C
compiler (and cmake on some targets); `cargo zigbuild` covers the Linux cross builds. xs-rs
itself keeps `ring` for `--direct`, whose AES-GCM needs no key exchange of its own.
`cargo tree -i ring --target all` shows that only xs-rs pulls in ring.

**Data streams on the wire.** With the bit agreed, each sending worker puts its DATA frames on
its own stream. Listings, NEEDs, xattr value streams, any DATA block that uses one, and the end
markers stay on the control stream, in order. The receiver reads each data stream on a thread
of its own into the same queue. It waits for every stream to end before it settles DATA_END,
since no order is needed between streams: a file is asked for only after its listing arrived,
and its blocks may be applied in any order.

**The helper's protocol** (ALPN `xs-helper/4`). The client opens one bidirectional stream and
sends a header:

- the connection kind;
- the transfer's token;
- the number of data streams and extra connections, and how the data travels (QUIC, TCP, or
  sealed TCP with its key);
- the command.

After that comes xs's protocol, carried both ways. One-way streams carry the server's stderr
and exit status, and each data stream, tagged with its index. The client closes the connection
only after it has the server's output and exit status, so nothing in flight is lost.

**Tests.** `rs/xs-rs/tests/iroh.rs`:

- **Run always:** the refusals (`-e` with `iroh:`, an empty ID), and a missing `xs-helper`
  with no rsync fallback.
- **Ignored by default:** `a_transfer_over_iroh` starts a real listener on this machine and
  makes a push, a pull and a 4-stream push. It needs `cargo build --release -p xs-helper` and
  reaches n0's servers. Run it with `cargo test -p xs-rs --test iroh -- --ignored`.

Unit tests in `cli.rs` cover the address forms.
