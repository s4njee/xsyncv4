//! The mount protocol's messages (`docs/mount-protocol.md`): hellos, requests, replies,
//! attributes and status codes, on top of `xs-wire`'s frames, integers and strings.
//!
//! The client sends REQUEST frames, each with an ID it chose; the server answers each with
//! one REPLY carrying the same ID, or for WALK several, all but the last marked `More`.
//! Replies come in any order.

use std::fmt;

use xs_wire::{DecodeError, Decoder, Encoder};

/// The first bytes of each hello. Distinct from xs's `XSYNC\x01`, so neither side can take
/// the other protocol, or a shell's greeting, for this one.
pub const MAGIC: &[u8; 5] = b"XSFS\x01";
/// The protocol version both sides speak.
pub const VERSION: u64 = 1;
/// The most a READ returns; the server's hello says what it actually allows.
pub const MAX_READ: u32 = 4 << 20;
/// Entries in one WALK reply.
pub const WALK_PAGE: usize = 1024;

/// Frame types. They number their own space: a mount connection carries no xs frames.
pub mod frame_type {
    pub const HELLO: u8 = 1;
    pub const REQUEST: u8 = 2;
    pub const REPLY: u8 = 3;
    /// The server's last words: a string, then it closes the connection.
    pub const FATAL: u8 = 4;
}

/// Operation codes, the byte after a request's ID.
pub mod op {
    pub const PING: u8 = 1;
    pub const STATFS: u8 = 2;
    pub const STAT: u8 = 3;
    pub const READDIR: u8 = 4;
    pub const WALK: u8 = 5;
    pub const OPEN: u8 = 6;
    pub const READ: u8 = 7;
    pub const CLOSE: u8 = 8;
}

/// A reply's status byte: 0 and 1 are success, 16 and up are errors, whose body is a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Ok,
    /// A WALK page with more to follow under the same ID.
    More,
    NotFound,
    NotDir,
    IsDir,
    Access,
    BadHandle,
    Invalid,
    Io,
    TooMany,
    Unsupported,
}

impl Status {
    pub const ALL: [Status; 11] = [
        Status::Ok,
        Status::More,
        Status::NotFound,
        Status::NotDir,
        Status::IsDir,
        Status::Access,
        Status::BadHandle,
        Status::Invalid,
        Status::Io,
        Status::TooMany,
        Status::Unsupported,
    ];

    pub fn code(self) -> u8 {
        match self {
            Status::Ok => 0,
            Status::More => 1,
            Status::NotFound => 16,
            Status::NotDir => 17,
            Status::IsDir => 18,
            Status::Access => 19,
            Status::BadHandle => 20,
            Status::Invalid => 21,
            Status::Io => 22,
            Status::TooMany => 23,
            Status::Unsupported => 24,
        }
    }

    pub fn from_code(code: u8) -> Option<Status> {
        Status::ALL.into_iter().find(|status| status.code() == code)
    }

    pub fn is_error(self) -> bool {
        self.code() >= 16
    }

    /// A short description, for messages.
    pub fn describe(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::More => "more to follow",
            Status::NotFound => "not found",
            Status::NotDir => "not a directory",
            Status::IsDir => "is a directory",
            Status::Access => "access denied",
            Status::BadHandle => "bad handle",
            Status::Invalid => "invalid request",
            Status::Io => "I/O error",
            Status::TooMany => "too many open files",
            Status::Unsupported => "unsupported operation",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.describe())
    }
}

/// What an entry is. Devices, sockets and FIFOs are `Other`: listed, never opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    File,
    Dir,
    Other,
}

impl Kind {
    fn code(self) -> u8 {
        match self {
            Kind::File => 1,
            Kind::Dir => 2,
            Kind::Other => 3,
        }
    }

    fn from_code(code: u8) -> Result<Kind, DecodeError> {
        match code {
            1 => Ok(Kind::File),
            2 => Ok(Kind::Dir),
            3 => Ok(Kind::Other),
            other => Err(DecodeError::Invalid(format!("unknown entry kind {other}"))),
        }
    }
}

/// A time as seconds since the Unix epoch and nanoseconds, as `stat` gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Time {
    pub secs: i64,
    pub nanos: u32,
}

impl Time {
    fn encode(&self, e: &mut Encoder) {
        e.svar(self.secs).var(u64::from(self.nanos));
    }

    fn decode(d: &mut Decoder) -> Result<Time, DecodeError> {
        let secs = d.svar()?;
        let nanos = d.var()?;
        if nanos >= 1_000_000_000 {
            return Err(DecodeError::Invalid(format!("nanoseconds out of range: {nanos}")));
        }
        Ok(Time { secs, nanos: nanos as u32 })
    }
}

/// An entry's attributes. Device, inode, size and the modification and change times
/// together identify one version of a file, which is what a cache validates against.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Attrs {
    pub kind: Kind,
    pub size: u64,
    /// Permission bits, `0o7777` at most.
    pub mode: u32,
    pub dev: u64,
    pub ino: u64,
    pub mtime: Time,
    pub atime: Time,
    /// The inode change time (Unix `ctime`), not a creation time.
    pub ctime: Time,
    /// The creation time, where the filesystem records one.
    pub btime: Option<Time>,
}

impl Attrs {
    pub fn encode(&self, e: &mut Encoder) {
        e.byte(self.kind.code()).var(self.size).var(u64::from(self.mode)).var(self.dev).var(self.ino);
        self.mtime.encode(e);
        self.atime.encode(e);
        self.ctime.encode(e);
        match self.btime {
            Some(btime) => {
                e.byte(1);
                btime.encode(e);
            }
            None => {
                e.byte(0);
            }
        }
    }

    pub fn decode(d: &mut Decoder) -> Result<Attrs, DecodeError> {
        let kind = Kind::from_code(d.byte()?)?;
        let size = d.var()?;
        let mode = d.var()?;
        if mode > 0o7777 {
            return Err(DecodeError::Invalid(format!("mode out of range: {mode:o}")));
        }
        let dev = d.var()?;
        let ino = d.var()?;
        let mtime = Time::decode(d)?;
        let atime = Time::decode(d)?;
        let ctime = Time::decode(d)?;
        let btime = match d.byte()? {
            0 => None,
            1 => Some(Time::decode(d)?),
            other => return Err(DecodeError::Invalid(format!("bad creation time flag {other}"))),
        };
        Ok(Attrs { kind, size, mode: mode as u32, dev, ino, mtime, atime, ctime, btime })
    }

    /// Whether `other` is the same version of the same file.
    pub fn same_version(&self, other: &Attrs) -> bool {
        (self.dev, self.ino, self.size, self.mtime, self.ctime) == (other.dev, other.ino, other.size, other.mtime, other.ctime)
    }
}

/// A listed entry. In READDIR `name` is one path component; in WALK it is the path relative
/// to the walked directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: Vec<u8>,
    pub attrs: Attrs,
}

pub fn encode_entries(e: &mut Encoder, entries: &[Entry]) {
    e.var(entries.len() as u64);
    for entry in entries {
        e.str(&entry.name);
        entry.attrs.encode(e);
    }
}

pub fn decode_entries(d: &mut Decoder) -> Result<Vec<Entry>, DecodeError> {
    let count = d.var()?;
    // Each entry takes at least 14 bytes, so a count beyond that is a lie, not a reason to
    // reserve memory.
    let mut entries = Vec::with_capacity(count.min(4096) as usize);
    for _ in 0..count {
        let name = d.str()?.to_vec();
        let attrs = Attrs::decode(d)?;
        entries.push(Entry { name, attrs });
    }
    Ok(entries)
}

/// Total, free and available (to the server's user) bytes of the served filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Space {
    pub total: u64,
    pub free: u64,
    pub avail: u64,
}

impl Space {
    pub fn encode(&self, e: &mut Encoder) {
        e.var(self.total).var(self.free).var(self.avail);
    }

    pub fn decode(d: &mut Decoder) -> Result<Space, DecodeError> {
        Ok(Space { total: d.var()?, free: d.var()?, avail: d.var()? })
    }
}

/// The client's hello: magic, version, feature bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHello {
    pub version: u64,
    pub features: u64,
}

impl ClientHello {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.raw(MAGIC).var(self.version).var(self.features);
        e.into_bytes()
    }

    pub fn decode(payload: &[u8]) -> Result<ClientHello, DecodeError> {
        let mut d = Decoder::new(payload);
        expect_magic(&mut d)?;
        let hello = ClientHello { version: d.var()?, features: d.var()? };
        finish(&d)?;
        Ok(hello)
    }
}

/// The server's hello: magic, version, feature bits, the largest READ it answers in full,
/// and a label for the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerHello {
    pub version: u64,
    pub features: u64,
    pub max_read: u32,
    pub label: String,
}

impl ServerHello {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.raw(MAGIC).var(self.version).var(self.features).var(u64::from(self.max_read)).str(&self.label);
        e.into_bytes()
    }

    pub fn decode(payload: &[u8]) -> Result<ServerHello, DecodeError> {
        let mut d = Decoder::new(payload);
        expect_magic(&mut d)?;
        let version = d.var()?;
        let features = d.var()?;
        let max_read = d.var()?;
        let max_read = u32::try_from(max_read)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| DecodeError::Invalid(format!("bad read size {max_read}")))?;
        let label = d.text()?;
        finish(&d)?;
        Ok(ServerHello { version, features, max_read, label })
    }
}

fn expect_magic(d: &mut Decoder) -> Result<(), DecodeError> {
    if d.raw(MAGIC.len())? != MAGIC {
        return Err(DecodeError::Invalid("not an xs mount hello".into()));
    }
    Ok(())
}

fn finish(d: &Decoder) -> Result<(), DecodeError> {
    if d.is_empty() {
        Ok(())
    } else {
        Err(DecodeError::Invalid("trailing bytes".into()))
    }
}

/// A request, without its ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Ping,
    Statfs,
    Stat { path: Vec<u8> },
    ReadDir { path: Vec<u8> },
    Walk { path: Vec<u8> },
    Open { path: Vec<u8> },
    Read { handle: u64, offset: u64, len: u32 },
    Close { handle: u64 },
}

/// A request that could not be decoded. With an ID the server answers it with `status`;
/// without one the stream is unusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadRequest {
    pub id: Option<u64>,
    pub status: Status,
    pub message: String,
}

impl Request {
    pub fn op(&self) -> u8 {
        match self {
            Request::Ping => op::PING,
            Request::Statfs => op::STATFS,
            Request::Stat { .. } => op::STAT,
            Request::ReadDir { .. } => op::READDIR,
            Request::Walk { .. } => op::WALK,
            Request::Open { .. } => op::OPEN,
            Request::Read { .. } => op::READ,
            Request::Close { .. } => op::CLOSE,
        }
    }

    pub fn encode(&self, id: u64) -> Vec<u8> {
        let mut e = Encoder::new();
        e.var(id).byte(self.op());
        match self {
            Request::Ping | Request::Statfs => {}
            Request::Stat { path } | Request::ReadDir { path } | Request::Walk { path } | Request::Open { path } => {
                e.str(path);
            }
            Request::Read { handle, offset, len } => {
                e.var(*handle).var(*offset).var(u64::from(*len));
            }
            Request::Close { handle } => {
                e.var(*handle);
            }
        }
        e.into_bytes()
    }

    pub fn decode(payload: &[u8]) -> Result<(u64, Request), BadRequest> {
        let mut d = Decoder::new(payload);
        let id = d.var().map_err(|error| BadRequest { id: None, status: Status::Invalid, message: error.to_string() })?;
        let invalid = |message: String| BadRequest { id: Some(id), status: Status::Invalid, message };
        let op = d.byte().map_err(|error| invalid(error.to_string()))?;
        let request = (|| -> Result<Option<Request>, DecodeError> {
            let request = match op {
                op::PING => Request::Ping,
                op::STATFS => Request::Statfs,
                op::STAT => Request::Stat { path: d.str()?.to_vec() },
                op::READDIR => Request::ReadDir { path: d.str()?.to_vec() },
                op::WALK => Request::Walk { path: d.str()?.to_vec() },
                op::OPEN => Request::Open { path: d.str()?.to_vec() },
                op::READ => {
                    let handle = d.var()?;
                    let offset = d.var()?;
                    let len = d.var()?;
                    let len = u32::try_from(len).map_err(|_| DecodeError::Invalid(format!("read length {len} too large")))?;
                    Request::Read { handle, offset, len }
                }
                op::CLOSE => Request::Close { handle: d.var()? },
                _ => return Ok(None),
            };
            finish(&d)?;
            Ok(Some(request))
        })()
        .map_err(|error| invalid(error.to_string()))?;
        match request {
            Some(request) => Ok((id, request)),
            None => Err(BadRequest { id: Some(id), status: Status::Unsupported, message: format!("unknown operation {op}") }),
        }
    }
}

/// The start of a REPLY payload: the request's ID and the status. The body follows.
pub fn reply_header(id: u64, status: Status) -> Encoder {
    let mut e = Encoder::new();
    e.var(id).byte(status.code());
    e
}

/// A REPLY payload's ID, status, and where its body starts.
pub fn decode_reply_header(payload: &[u8]) -> Result<(u64, Status, usize), DecodeError> {
    let mut d = Decoder::new(payload);
    let id = d.var()?;
    let code = d.byte()?;
    let status = Status::from_code(code).ok_or_else(|| DecodeError::Invalid(format!("unknown status {code}")))?;
    Ok((id, status, payload.len() - d.rest().len()))
}

/// Checks a path as the protocol carries it: relative, `/`-separated, the empty path for the
/// root; no empty, `.` or `..` components and no NUL.
pub fn check_path(path: &[u8]) -> Result<(), String> {
    if path.is_empty() {
        return Ok(());
    }
    if path.contains(&0) {
        return Err("path contains NUL".into());
    }
    for component in path.split(|&b| b == b'/') {
        match component {
            b"" => return Err(format!("path {:?} has an empty component", String::from_utf8_lossy(path))),
            b"." | b".." => {
                return Err(format!(
                    "path {:?} has a {:?} component",
                    String::from_utf8_lossy(path),
                    String::from_utf8_lossy(component)
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

/// `parent/name`, or `name` under the root.
pub fn join(parent: &[u8], name: &[u8]) -> Vec<u8> {
    if parent.is_empty() {
        name.to_vec()
    } else {
        [parent, b"/", name].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs() -> Attrs {
        Attrs {
            kind: Kind::File,
            size: 27 << 30,
            mode: 0o644,
            dev: 66306,
            ino: 1 << 40,
            mtime: Time { secs: 1_765_000_000, nanos: 123_456_789 },
            atime: Time { secs: -1, nanos: 999_999_999 },
            ctime: Time { secs: 0, nanos: 0 },
            btime: Some(Time { secs: 1_600_000_000, nanos: 5 }),
        }
    }

    #[test]
    fn attributes_round_trip() {
        for btime in [Some(Time { secs: 7, nanos: 8 }), None] {
            let attrs = Attrs { btime, ..attrs() };
            let mut e = Encoder::new();
            attrs.encode(&mut e);
            let mut d = Decoder::new(&e.bytes);
            assert_eq!(Attrs::decode(&mut d).unwrap(), attrs);
            assert!(d.is_empty());
        }
    }

    #[test]
    fn attributes_refuse_out_of_range_values() {
        let mut e = Encoder::new();
        attrs().encode(&mut e);
        let mut bad_kind = e.bytes.clone();
        bad_kind[0] = 9;
        assert!(Attrs::decode(&mut Decoder::new(&bad_kind)).is_err());
        let mut e = Encoder::new();
        Attrs { mode: 0o10000, ..attrs() }.encode(&mut e);
        assert!(Attrs::decode(&mut Decoder::new(&e.bytes)).is_err());
        // Every prefix is truncated, never a panic.
        let mut e = Encoder::new();
        attrs().encode(&mut e);
        for len in 0..e.bytes.len() {
            assert!(Attrs::decode(&mut Decoder::new(&e.bytes[..len])).is_err(), "{len}");
        }
    }

    #[test]
    fn requests_round_trip() {
        let requests = [
            Request::Ping,
            Request::Statfs,
            Request::Stat { path: b"PS2/Game.iso".to_vec() },
            Request::ReadDir { path: Vec::new() },
            Request::Walk { path: b"wii".to_vec() },
            Request::Open { path: b"a/\xff\xfe".to_vec() },
            Request::Read { handle: 3, offset: 1 << 35, len: MAX_READ },
            Request::Close { handle: u64::MAX },
        ];
        for (id, request) in requests.into_iter().enumerate() {
            let payload = request.encode(id as u64 * 1000);
            assert_eq!(Request::decode(&payload).unwrap(), (id as u64 * 1000, request));
        }
    }

    #[test]
    fn bad_requests_keep_their_id_when_they_have_one() {
        assert_eq!(Request::decode(&[]).unwrap_err().id, None);
        let unknown = Request::decode(&[7, 99]).unwrap_err();
        assert_eq!((unknown.id, unknown.status), (Some(7), Status::Unsupported));
        let mut trailing = Request::Ping.encode(5);
        trailing.push(0);
        let trailing = Request::decode(&trailing).unwrap_err();
        assert_eq!((trailing.id, trailing.status), (Some(5), Status::Invalid));
        let truncated = Request::decode(&[5, op::STAT, 9, b'a']).unwrap_err();
        assert_eq!((truncated.id, truncated.status), (Some(5), Status::Invalid));
    }

    #[test]
    fn hellos_round_trip_and_check_the_magic() {
        let client = ClientHello { version: VERSION, features: 0 };
        assert_eq!(ClientHello::decode(&client.encode()).unwrap(), client);
        let server = ServerHello { version: VERSION, features: 3, max_read: MAX_READ, label: "roms".into() };
        assert_eq!(ServerHello::decode(&server.encode()).unwrap(), server);
        let mut xs_hello = b"XSYNC\x01".to_vec();
        xs_hello.extend([4, 0]);
        assert!(ClientHello::decode(&xs_hello).is_err());
        let zero_read = ServerHello { max_read: 0, ..server };
        assert!(ServerHello::decode(&zero_read.encode()).is_err());
    }

    #[test]
    fn statuses_round_trip() {
        for status in Status::ALL {
            assert_eq!(Status::from_code(status.code()), Some(status));
            let mut header = reply_header(42, status);
            header.str("body");
            let (id, decoded, start) = decode_reply_header(&header.bytes).unwrap();
            assert_eq!((id, decoded), (42, status));
            assert_eq!(&header.bytes[start..], b"\x04body");
        }
        assert_eq!(Status::from_code(2), None);
    }

    #[test]
    fn entries_round_trip() {
        let entries = vec![Entry { name: b"a".to_vec(), attrs: attrs() }, Entry { name: b"b/c".to_vec(), attrs: attrs() }];
        let mut e = Encoder::new();
        encode_entries(&mut e, &entries);
        assert_eq!(decode_entries(&mut Decoder::new(&e.bytes)).unwrap(), entries);
        // A count far beyond the payload fails as truncated, without reserving for it.
        let mut e = Encoder::new();
        e.var(u64::MAX);
        assert!(decode_entries(&mut Decoder::new(&e.bytes)).is_err());
    }

    #[test]
    fn paths_are_relative_and_plain() {
        for good in [&b""[..], b"a", b"a/b", b"a/.b/c..", b"\xff"] {
            assert!(check_path(good).is_ok(), "{good:?}");
        }
        for bad in [&b"/a"[..], b"a/", b"a//b", b".", b"..", b"a/../b", b"a/./b", b"a\0b"] {
            assert!(check_path(bad).is_err(), "{bad:?}");
        }
        assert_eq!(join(b"", b"x"), b"x");
        assert_eq!(join(b"a/b", b"x"), b"a/b/x");
    }
}
