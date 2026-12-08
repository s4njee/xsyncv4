# The xs mount protocol, version 1

A read-only remote filesystem: a client asks a server about one directory tree
and reads its files by range. It is what the Windows drive (`xs-mount`, see
[backlog-mount.md](../backlog-mount.md)) speaks. The reference implementation
is the `xs-fs` crate in `rs/xs-fs`: `proto.rs` (messages), `server.rs` and
`client.rs`.

## Transport

One byte stream each way: the standard input and output of a server process.
Usually the client runs it through ssh:

```sh
ssh HOST xs-rs --serve-fs /mnt/raid6/roms     # on hosts with xs-rs
ssh HOST xs-fs serve /mnt/raid6/roms          # the standalone tool
```

Both take `--label NAME` (the volume label, by default the root's last
component) and `--workers N` (threads answering requests, by default 8). The
server exits 0 when the client closes its end, 2 after a protocol error, and
12 after an I/O error. A reason the server sent to the client in a FATAL frame
is not printed again on its standard error.

The `xs-fs` tool is a client for shells and tests:

```sh
xs-fs raid:/mnt/raid6/roms ls PS2
xs-fs raid:/mnt/raid6/roms tree | tail -1
xs-fs raid:/mnt/raid6/roms cat "wii/Game.rvz" 0 1M | xxd | head
xs-fs raid:/mnt/raid6/roms bench "wii/Game.rvz" 8 1M
```

## Frames and values

Frames are xs's (`xs-wire`): a 5-byte header, the payload length as a
little-endian `u32` and a type byte, then the payload, at most 1 GiB. Inside
payloads, `var` is unsigned LEB128, `svar` is zigzag LEB128, `str` is a `var`
length and the bytes, and `byte` is one byte.

| Type | Name | Sent by |
|---|---|---|
| 1 | HELLO | both, once, first |
| 2 | REQUEST | client |
| 3 | REPLY | server |
| 4 | FATAL | server, last: a `str` saying why it is stopping |

Any other frame type is a protocol error: the server answers it with FATAL and
stops; the client fails every call.

## Handshake

The client speaks first:

```
client HELLO: "XSFS\x01" (5 bytes)  var version  var features
server HELLO: "XSFS\x01"  var version  var features  var max_read  str label
```

The magic differs from xs's own `XSYNC\x01`, so neither protocol can be taken
for the other, nor a shell's banner for either. Version 1 is the only version;
a server given another answers FATAL `mount protocol version mismatch: client
N, server 1`. No feature bits are defined; each side sends 0 and ignores bits
it does not know. `max_read` is the most one READ returns (4 MiB) and is never
0. `label` is UTF-8.

A server that cannot serve its root (missing, not a directory, unreadable)
answers the hello with FATAL `cannot serve ROOT: REASON`.

## Requests and replies

```
REQUEST: var id  byte op  arguments
REPLY:   var id  byte status  body
```

The client picks each ID; IDs in flight at once must differ. Requests are
answered in any order, possibly concurrently: a slow read does not delay
others. Every request gets exactly one REPLY with status `Ok` or an error,
except WALK, which may first get replies with status `More` under the same ID.

| Status | Code | Body |
|---|---|---|
| Ok | 0 | the operation's result |
| More | 1 | a WALK page; more replies follow |
| NotFound | 16 | `str` message |
| NotDir | 17 | `str` message |
| IsDir | 18 | `str` message |
| Access | 19 | `str` message |
| BadHandle | 20 | `str` message |
| Invalid | 21 | `str` message |
| Io | 22 | `str` message |
| TooMany | 23 | `str` message |
| Unsupported | 24 | `str` message |

A request whose ID can be read but whose operation is unknown gets
`Unsupported`, so a newer client can probe an older server. One whose
arguments are truncated or followed by extra bytes gets `Invalid`. A request
without a readable ID ends the connection with FATAL.

## Operations

| Op | Name | Arguments | Ok body |
|---|---|---|---|
| 1 | PING | none | empty |
| 2 | STATFS | none | `var total  var free  var avail` (bytes) |
| 3 | STAT | `str path` | attributes |
| 4 | READDIR | `str path` | entries |
| 5 | WALK | `str path` | entries (one page) |
| 6 | OPEN | `str path` | `var handle`, attributes |
| 7 | READ | `var handle  var offset  var len` | the bytes |
| 8 | CLOSE | `var handle` | empty |

- **STAT** follows symlinks.
- **READDIR** lists a directory's entries, sorted by name bytes, without `.`
  and `..`. `NotDir` if the path is not a directory.
- **WALK** lists every entry below a directory, each named by its path relative
  to it: depth first, each directory's entries in name order, then its
  subdirectories in name order. Pages hold at most 1,024 entries; the last has
  status `Ok` (and may be empty). A directory reached a second time (through a
  symlink) is listed but not entered again; one that cannot be read is listed
  with no entries below it.
- **OPEN** opens a regular file: `IsDir` for a directory, `Invalid` for anything
  else. The attributes are the opened file's, read after opening. A handle
  stays valid until CLOSE or the end of the connection, and keeps reading the
  file it opened even if the path is replaced. A connection holds at most 4,096
  handles; beyond that, `TooMany`.
- **READ** returns up to `len` bytes at `offset`, at most `max_read`. Fewer
  only at the end of the file; none at or past it. The body is the bytes
  themselves, with no length prefix.
- **CLOSE** frees a handle; `BadHandle` for one not open.

## Attributes and entries

```
attributes: byte kind  var size  var mode  var dev  var ino
            time mtime  time atime  time ctime  byte has_btime  [time btime]
time:       svar seconds since 1970-01-01 UTC  var nanoseconds (< 1e9)
entries:    var count, then count times: str name  attributes
```

- `kind`: 1 file, 2 directory, 3 other (device, socket, FIFO: listed, never
  opened).
- `size`: bytes for a file, 0 otherwise.
- `mode`: the permission bits, at most `0o7777`.
- `dev` and `ino` identify the file on the server. Together with `size`,
  `mtime` and `ctime` they identify one version of it: a client cache keeps
  blocks only while these match.
- `ctime` is the inode change time. `btime`, the creation time, is present
  when the filesystem records it.

## Paths

A path is bytes, relative to the served root, with `/` between components; the
empty path is the root. Names are the server's bytes, not necessarily UTF-8.
Refused with `Invalid`: a leading or trailing `/`, an empty component, a `.` or
`..` component, and NUL.

Symlinks are followed only to targets inside the root. A path that resolves
outside it gets `Access`; such links, and links that point nowhere, are left
out of listings. The server never writes, renames or deletes anything.
