//! The server: answers mount requests for one directory tree, read-only.
//!
//! The calling thread reads requests and queues them; a pool of workers answers them,
//! each reply written whole under one lock. Reads use positioned I/O on shared handles, so
//! any number of them can run at once on one file, and a slow seek holds up only its own
//! request.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use xs_wire::{read_frame, write_frame, Encoder, FrameError};

use crate::proto::{
    check_path, encode_entries, frame_type, join, reply_header, Attrs, ClientHello, Entry, Kind, Request, ServerHello, Status,
    Time, MAX_READ, VERSION, WALK_PAGE,
};

/// How to serve a tree.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub root: PathBuf,
    /// The volume label sent to clients; the root's last component when unset.
    pub label: Option<String>,
    /// Threads answering requests.
    pub workers: usize,
    /// Open handles allowed per connection.
    pub max_handles: usize,
}

impl ServeOptions {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), label: None, workers: 8, max_handles: 4096 }
    }
}

/// A failure the client is told about: a status and a message.
#[derive(Debug)]
struct Failure {
    status: Status,
    message: String,
}

impl Failure {
    fn new(status: Status, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        let status = match error.kind() {
            io::ErrorKind::NotFound => Status::NotFound,
            io::ErrorKind::PermissionDenied => Status::Access,
            io::ErrorKind::NotADirectory => Status::NotDir,
            io::ErrorKind::IsADirectory => Status::IsDir,
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidFilename => Status::Invalid,
            _ => Status::Io,
        };
        Failure::new(status, error.to_string())
    }
}

type Outcome = Result<(), Failure>;

struct Handles {
    next: u64,
    open: HashMap<u64, Arc<File>>,
}

struct State<W> {
    /// The canonical root: every path served resolves inside it.
    root: PathBuf,
    max_handles: usize,
    handles: Mutex<Handles>,
    output: Mutex<W>,
}

/// Serve until the client closes its end. The first frame must be the client's hello.
/// Errors are the connection's: a request that fails is answered and serving goes on.
pub fn serve<R: Read, W: Write + Send + 'static>(mut input: R, output: W, options: &ServeOptions) -> io::Result<()> {
    let output = Mutex::new(output);
    let hello = match read_frame(&mut input).map_err(frame_error)? {
        None => return Ok(()),
        Some(frame) if frame.kind == frame_type::HELLO => frame,
        Some(frame) => return fatal(&output, format!("protocol error: expected a hello, got frame {}", frame.kind)),
    };
    let hello = match ClientHello::decode(&hello.payload) {
        Ok(hello) => hello,
        Err(error) => return fatal(&output, format!("protocol error: bad hello: {error}")),
    };
    if hello.version != VERSION {
        return fatal(&output, format!("mount protocol version mismatch: client {}, server {VERSION}", hello.version));
    }
    let root = match fs::canonicalize(&options.root).and_then(|root| {
        if fs::metadata(&root)?.is_dir() {
            Ok(root)
        } else {
            Err(io::Error::new(io::ErrorKind::NotADirectory, "not a directory"))
        }
    }) {
        Ok(root) => root,
        Err(error) => return fatal(&output, format!("cannot serve {}: {error}", options.root.display())),
    };
    let label = options
        .label
        .clone()
        .unwrap_or_else(|| root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "/".to_string()));
    let server_hello = ServerHello { version: VERSION, features: 0, max_read: MAX_READ, label };
    send(&output, frame_type::HELLO, &server_hello.encode())?;

    let state = Arc::new(State {
        root,
        max_handles: options.max_handles.max(1),
        handles: Mutex::new(Handles { next: 1, open: HashMap::new() }),
        output,
    });
    let workers = options.workers.max(1);
    // Bounded, so a client that floods requests waits for the workers instead of filling
    // the server's memory.
    let (sender, receiver) = mpsc::sync_channel::<(u64, Request)>(workers * 4);
    let receiver = Arc::new(Mutex::new(receiver));
    let pool: Vec<_> = (0..workers)
        .map(|n| {
            let state = state.clone();
            let receiver = receiver.clone();
            std::thread::Builder::new().name(format!("xs-fs worker {n}")).spawn(move || loop {
                let job = receiver.lock().unwrap_or_else(|e| e.into_inner()).recv();
                match job {
                    Ok((id, request)) => state.answer(id, request),
                    Err(_) => break,
                }
            })
        })
        .collect::<io::Result<_>>()?;

    let result = (|| loop {
        let frame = match read_frame(&mut input).map_err(frame_error)? {
            None => return Ok(()),
            Some(frame) => frame,
        };
        if frame.kind != frame_type::REQUEST {
            return fatal(&state.output, format!("protocol error: unexpected frame {}", frame.kind));
        }
        match Request::decode(&frame.payload) {
            Ok(job) => {
                if sender.send(job).is_err() {
                    return Err(io::Error::other("every worker has stopped"));
                }
            }
            Err(bad) => match bad.id {
                Some(id) => {
                    // Failing to write means the client went away; the next read says so.
                    let _ = state.reply_failure(id, &Failure::new(bad.status, bad.message));
                }
                None => return fatal(&state.output, format!("protocol error: {}", bad.message)),
            },
        }
    })();
    drop(sender);
    for worker in pool {
        let _ = worker.join();
    }
    result
}

fn frame_error(error: FrameError) -> io::Error {
    match error {
        FrameError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

fn send<W: Write>(output: &Mutex<W>, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut output = output.lock().unwrap_or_else(|e| e.into_inner());
    write_frame(&mut *output, kind, payload)?;
    output.flush()
}

/// A reason the server stopped that it has already sent to the client in a FATAL frame.
#[derive(Debug)]
struct Reported(String);

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Reported {}

/// Whether `serve` already told the client this error, so a server run through ssh need
/// not print it a second time on the same terminal.
pub fn was_reported(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Reported>())
}

/// Tell the client why the server is stopping, then stop with the same message.
fn fatal<W: Write>(output: &Mutex<W>, message: String) -> io::Result<()> {
    let mut e = Encoder::new();
    e.str(&message);
    let _ = send(output, frame_type::FATAL, &e.bytes);
    Err(io::Error::new(io::ErrorKind::InvalidData, Reported(message)))
}

impl<W: Write> State<W> {
    fn answer(&self, id: u64, request: Request) {
        let outcome = match request {
            Request::Ping => self.reply(id, Status::Ok, &[]),
            Request::Statfs => self.statfs(id),
            Request::Stat { path } => self.stat(id, &path),
            Request::ReadDir { path } => self.read_dir(id, &path),
            Request::Walk { path } => self.walk(id, &path),
            Request::Open { path } => self.open(id, &path),
            Request::Read { handle, offset, len } => self.read(id, handle, offset, len),
            Request::Close { handle } => self.close(id, handle),
        };
        if let Err(failure) = outcome {
            let _ = self.reply_failure(id, &failure);
        }
    }

    /// Writes a reply. A write error is the connection failing, which the reading thread
    /// notices; it is not the request's failure, so it is not reported back as one.
    fn reply(&self, id: u64, status: Status, body: &[u8]) -> Outcome {
        let mut e = reply_header(id, status);
        e.raw(body);
        let _ = send(&self.output, frame_type::REPLY, &e.bytes);
        Ok(())
    }

    fn reply_failure(&self, id: u64, failure: &Failure) -> io::Result<()> {
        let mut e = reply_header(id, failure.status);
        e.str(&failure.message);
        send(&self.output, frame_type::REPLY, &e.bytes)
    }

    /// The local path of a protocol path, refused unless it stays inside the root once
    /// symlinks are followed.
    fn resolve(&self, path: &[u8]) -> Result<PathBuf, Failure> {
        check_path(path).map_err(|message| Failure::new(Status::Invalid, message))?;
        if path.is_empty() {
            return Ok(self.root.clone());
        }
        let local = self.root.join(Path::new(std::ffi::OsStr::from_bytes(path)));
        let resolved = fs::canonicalize(&local)?;
        if !resolved.starts_with(&self.root) {
            return Err(Failure::new(Status::Access, format!("{} leads outside the served tree", String::from_utf8_lossy(path))));
        }
        Ok(resolved)
    }

    /// The attributes of a directory entry: its own, or for a symlink its target's when
    /// the target is inside the root. `None` for a link that dangles or leads out.
    fn entry_attrs(&self, path: &Path) -> Option<(fs::Metadata, Attrs)> {
        let metadata = fs::symlink_metadata(path).ok()?;
        let metadata = if metadata.file_type().is_symlink() {
            let target = fs::canonicalize(path).ok()?;
            if !target.starts_with(&self.root) {
                return None;
            }
            fs::metadata(&target).ok()?
        } else {
            metadata
        };
        let attrs = attrs(&metadata);
        Some((metadata, attrs))
    }

    fn statfs(&self, id: u64) -> Outcome {
        let space = crate::sys::space(&self.root)?;
        let mut e = Encoder::new();
        space.encode(&mut e);
        self.reply(id, Status::Ok, &e.bytes)
    }

    fn stat(&self, id: u64, path: &[u8]) -> Outcome {
        let local = self.resolve(path)?;
        let mut e = Encoder::new();
        attrs(&fs::metadata(local)?).encode(&mut e);
        self.reply(id, Status::Ok, &e.bytes)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<(Entry, fs::Metadata)>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if let Some((metadata, attrs)) = self.entry_attrs(&entry.path()) {
                entries.push((Entry { name: entry.file_name().as_bytes().to_vec(), attrs }, metadata));
            }
        }
        entries.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        Ok(entries)
    }

    fn read_dir(&self, id: u64, path: &[u8]) -> Outcome {
        let local = self.resolve(path)?;
        if !fs::metadata(&local)?.is_dir() {
            return Err(Failure::new(Status::NotDir, format!("{} is not a directory", String::from_utf8_lossy(path))));
        }
        let entries: Vec<Entry> = self.list(&local)?.into_iter().map(|(entry, _)| entry).collect();
        let mut e = Encoder::new();
        encode_entries(&mut e, &entries);
        self.reply(id, Status::Ok, &e.bytes)
    }

    /// Every entry below `path`, depth first, in pages. A directory reached twice (through
    /// a symlink) is listed but not entered again; one that cannot be read is listed empty.
    fn walk(&self, id: u64, path: &[u8]) -> Outcome {
        let local = self.resolve(path)?;
        let top = fs::metadata(&local)?;
        if !top.is_dir() {
            return Err(Failure::new(Status::NotDir, format!("{} is not a directory", String::from_utf8_lossy(path))));
        }
        let mut seen = HashSet::from([(top.dev(), top.ino())]);
        let mut stack = vec![(local, Vec::new())];
        let mut page = Vec::with_capacity(WALK_PAGE);
        while let Some((dir, relative)) = stack.pop() {
            let Ok(entries) = self.list(&dir) else { continue };
            let mut subdirs = Vec::new();
            for (entry, metadata) in entries {
                let name = join(&relative, &entry.name);
                if metadata.is_dir() && seen.insert((metadata.dev(), metadata.ino())) {
                    subdirs.push((dir.join(std::ffi::OsStr::from_bytes(&entry.name)), name.clone()));
                }
                page.push(Entry { name, attrs: entry.attrs });
                if page.len() == WALK_PAGE {
                    let mut e = Encoder::new();
                    encode_entries(&mut e, &page);
                    self.reply(id, Status::More, &e.bytes)?;
                    page.clear();
                }
            }
            // Reversed onto the stack, so subdirectories are entered in name order.
            stack.extend(subdirs.into_iter().rev());
        }
        let mut e = Encoder::new();
        encode_entries(&mut e, &page);
        self.reply(id, Status::Ok, &e.bytes)
    }

    fn open(&self, id: u64, path: &[u8]) -> Outcome {
        let local = self.resolve(path)?;
        let metadata = fs::metadata(&local)?;
        if metadata.is_dir() {
            return Err(Failure::new(Status::IsDir, format!("{} is a directory", String::from_utf8_lossy(path))));
        }
        if !metadata.is_file() {
            return Err(Failure::new(Status::Invalid, format!("{} is not a regular file", String::from_utf8_lossy(path))));
        }
        let file = File::open(&local)?;
        // The open file's own attributes: the path may have been replaced since the stat.
        let attrs = attrs(&file.metadata()?);
        let handle = {
            let mut handles = self.handles.lock().unwrap_or_else(|e| e.into_inner());
            if handles.open.len() >= self.max_handles {
                return Err(Failure::new(Status::TooMany, format!("{} files are already open", handles.open.len())));
            }
            let handle = handles.next;
            handles.next += 1;
            handles.open.insert(handle, Arc::new(file));
            handle
        };
        let mut e = Encoder::new();
        e.var(handle);
        attrs.encode(&mut e);
        self.reply(id, Status::Ok, &e.bytes)
    }

    fn file(&self, handle: u64) -> Result<Arc<File>, Failure> {
        let handles = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        handles.open.get(&handle).cloned().ok_or_else(|| Failure::new(Status::BadHandle, format!("no open handle {handle}")))
    }

    fn read(&self, id: u64, handle: u64, offset: u64, len: u32) -> Outcome {
        let file = self.file(handle)?;
        let len = len.min(MAX_READ) as usize;
        // The reply is built in place: header, then the file's bytes read straight after it.
        let mut payload = reply_header(id, Status::Ok).into_bytes();
        let start = payload.len();
        payload.resize(start + len, 0);
        let mut filled = 0;
        while filled < len {
            match file.read_at(&mut payload[start + filled..], offset + filled as u64) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        payload.truncate(start + filled);
        let _ = send(&self.output, frame_type::REPLY, &payload);
        Ok(())
    }

    fn close(&self, id: u64, handle: u64) -> Outcome {
        let removed = self.handles.lock().unwrap_or_else(|e| e.into_inner()).open.remove(&handle);
        match removed {
            Some(_) => self.reply(id, Status::Ok, &[]),
            None => Err(Failure::new(Status::BadHandle, format!("no open handle {handle}"))),
        }
    }
}

fn time(secs: i64, nanos: i64) -> Time {
    Time { secs, nanos: nanos.clamp(0, 999_999_999) as u32 }
}

/// The protocol's attributes of a file's metadata.
pub fn attrs(metadata: &fs::Metadata) -> Attrs {
    let kind = if metadata.is_file() {
        Kind::File
    } else if metadata.is_dir() {
        Kind::Dir
    } else {
        Kind::Other
    };
    let btime = metadata.created().ok().map(|created| match created.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => Time { secs: after.as_secs() as i64, nanos: after.subsec_nanos() },
        Err(before) => {
            let before = before.duration();
            if before.subsec_nanos() == 0 {
                Time { secs: -(before.as_secs() as i64), nanos: 0 }
            } else {
                Time { secs: -(before.as_secs() as i64) - 1, nanos: 1_000_000_000 - before.subsec_nanos() }
            }
        }
    });
    Attrs {
        kind,
        size: if kind == Kind::File { metadata.size() } else { 0 },
        mode: metadata.mode() & 0o7777,
        dev: metadata.dev(),
        ino: metadata.ino(),
        mtime: time(metadata.mtime(), metadata.mtime_nsec()),
        atime: time(metadata.atime(), metadata.atime_nsec()),
        ctime: time(metadata.ctime(), metadata.ctime_nsec()),
        btime,
    }
}
