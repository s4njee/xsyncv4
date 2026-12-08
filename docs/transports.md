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
| What iroh and QUIC are, and why they help | [iroh and QUIC](#iroh-and-quic) |
| Setting up a machine to receive over iroh | [Setting up iroh](#setting-up-iroh) |
| `iroh:` addresses | [Copying over iroh](#copying-over-iroh) |
| Who can connect, and what they can do | [Security](#security) |
| Several streams at once, and parallel TCP | [Going faster](#going-faster) |
| What has been measured | [Measurements](#measurements) |
| What it cannot do yet | [Limits](#limits) |
| Code, wire format and tests | [For developers](#for-developers) |

> [!NOTE]
> **Status.** `iroh:` addresses, `xs-helper` and data streams are on branch
> `features/f1-zfs-journal`, merged there from the `iroh` branch. None of it is in a release yet.
> `xs-helper` is not built by default (see [Setting up iroh](#setting-up-iroh)).

---

## At a glance

| Transport | Address | Use it when | Needs on the far side |
|---|---|---|---|
| Local | `SRC/ DST/` | Both ends are on this machine | Nothing |
| ssh | `host:PATH` | The usual case: you can already ssh to the machine | sshd and xs-rs |
| iroh | `iroh:ID/PATH` | No ssh login, no port forward or VPN, a laptop or machine behind NAT, a changing network | `xs-helper listen` and xs-rs |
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
- **`XS_HELPER_TCP=plain` is the exception:** file data goes unencrypted over TCP. Use it only
  on a network you trust. `aes` encrypts it (see below).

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
| `XS_HELPER_TCP=plain` or `aes`, with `XS_HELPER_TCP_ADDR=IP:PORT` | Carry each data stream on a TCP connection of its own to the listener's `--tcp-port`. `aes` seals each direction with AES-256-GCM, keyed per transfer over the iroh connection. Listings and requests stay on iroh |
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
| iroh control, 8 TCP data streams (`XS_HELPER_TCP`, plain or `aes`) | 380–383 MB/s | 710–718 MB/s |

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

---

## For developers

| Piece | Where |
|---|---|
| `iroh:` addresses | `parse_iroh` in `rs/xs-rs/src/cli.rs`; `helper_command` and `spawn_peer` in `rs/xs-rs/src/main.rs` |
| Data streams in xs-rs: pipes, the hello bit | `DataStreams` in `rs/xs-rs/src/main.rs` |
| Data streams: sending and receiving | `data_tx`, `finish_data` in `rs/xs-rs/src/transfer/sender.rs`; `data_reader` in `rs/xs-rs/src/transfer/receiver.rs` |
| The helper: keys, listener, connect, TCP streams | `rs/xs-helper/src/main.rs` (its header comment has the wire format) |
| The UDP prototype | `rs/xs-blast/` |
| Benchmarks | `rs/xs-helper/bench.sh`, `quic-bench.sh`, `tcp-bench.sh`, `linux-bench.sh`; `rs/xs-blast/compare.sh` |
| The media-source design that builds on this | `mc.md` |

**Feature bit.** `DATA_STREAMS` is `1 << 48`. It was `1 << 40` on the `iroh` branch, which
`DRY_RUN` took on `main`. It moved when that branch was merged, so an xs-rs built from the old
`iroh` branch does not agree on it with this one. xs-rs advertises it only when the transport
handed it data streams: `XS_DATA_STREAMS=N` on a client, or `XS_DATA_OUT_FDS` and
`XS_DATA_IN_FDS` from the helper on a server.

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
