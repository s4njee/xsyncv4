//! The client: one connection, shared by any number of threads.
//!
//! Each call registers itself under a fresh request ID, writes its request, and waits for
//! the reply with that ID. One reader thread hands every reply to its caller, so calls from
//! different threads are in flight together and finish in whatever order the server
//! answers. When the connection ends, every waiting call fails at once with the reason.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use xs_wire::{read_frame, write_frame, DecodeError, Decoder, FrameError};

use crate::proto::{
    decode_entries, decode_reply_header, frame_type, Attrs, ClientHello, Entry, Request, ServerHello, Space, Status, VERSION,
};

/// Why a call failed.
#[derive(Debug)]
pub enum Error {
    /// The server answered with an error status.
    Remote {
        status: Status,
        message: String,
    },
    /// The connection is gone; the text says why.
    Closed(String),
    /// The server said something this client cannot read.
    Protocol(String),
    Io(io::Error),
}

impl Error {
    /// The server's status, for a remote error.
    pub fn status(&self) -> Option<Status> {
        match self {
            Error::Remote { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Remote { message, .. } => f.write_str(message),
            Error::Closed(why) => write!(f, "connection closed: {why}"),
            Error::Protocol(why) => write!(f, "protocol error: {why}"),
            Error::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error)
    }
}

impl From<DecodeError> for Error {
    fn from(error: DecodeError) -> Self {
        Error::Protocol(error.to_string())
    }
}

impl From<FrameError> for Error {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::Io(error) => Error::Io(error),
            other => Error::Protocol(other.to_string()),
        }
    }
}

/// An open file on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Handle(pub u64);

struct Reply {
    status: Status,
    payload: Vec<u8>,
    /// Where the body starts in `payload`.
    start: usize,
}

impl Reply {
    fn body(&self) -> &[u8] {
        &self.payload[self.start..]
    }
}

#[derive(Default)]
struct Pending {
    waiters: HashMap<u64, mpsc::Sender<Reply>>,
    /// Set once the connection has ended: why.
    closed: Option<String>,
}

struct Shared {
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    pending: Mutex<Pending>,
    next_id: AtomicU64,
}

impl Shared {
    fn close(&self, why: String) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.closed.get_or_insert(why);
        // Dropping the senders wakes every waiting call.
        pending.waiters.clear();
    }

    fn closed_reason(&self) -> String {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.closed.clone().unwrap_or_else(|| "the connection ended".into())
    }
}

/// A connection to a mount server.
pub struct Client {
    shared: Arc<Shared>,
    server: ServerHello,
    reader: Mutex<Option<JoinHandle<()>>>,
    child: Mutex<Option<Child>>,
}

impl Client {
    /// Say hello over `reader` and `writer` (the server's output and input), then start the
    /// reader thread.
    pub fn connect<R, W>(reader: R, writer: W) -> Result<Client, Error>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let mut reader = BufReader::with_capacity(1 << 20, reader);
        let mut writer = BufWriter::with_capacity(64 << 10, writer);
        write_frame(&mut writer, frame_type::HELLO, &ClientHello { version: VERSION, features: 0 }.encode())?;
        writer.flush()?;
        let frame =
            read_frame(&mut reader)?.ok_or_else(|| Error::Closed("the server closed the connection before its hello".into()))?;
        let server = match frame.kind {
            frame_type::HELLO => ServerHello::decode(&frame.payload)?,
            frame_type::FATAL => return Err(Error::Closed(fatal_text(&frame.payload))),
            other => return Err(Error::Protocol(format!("expected the server's hello, got frame {other}"))),
        };
        if server.version != VERSION {
            return Err(Error::Protocol(format!("mount protocol version mismatch: client {VERSION}, server {}", server.version)));
        }
        let shared = Arc::new(Shared {
            writer: Mutex::new(Some(Box::new(writer))),
            pending: Mutex::new(Pending::default()),
            next_id: AtomicU64::new(1),
        });
        let thread_shared = shared.clone();
        let handle =
            std::thread::Builder::new().name("xs-fs reader".into()).spawn(move || read_replies(reader, &thread_shared))?;
        Ok(Client { shared, server, reader: Mutex::new(Some(handle)), child: Mutex::new(None) })
    }

    /// Start `command` (such as `ssh host xs-rs --serve-fs /path`) and connect through its
    /// standard input and output. Its standard error is left to the caller's.
    pub fn spawn(mut command: Command) -> Result<Client, Error> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().expect("stdin was piped");
        let stdout = child.stdout.take().expect("stdout was piped");
        match Client::connect(stdout, stdin) {
            Ok(client) => {
                *client.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
                Ok(client)
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    /// The server's hello: its read limit and volume label.
    pub fn server(&self) -> &ServerHello {
        &self.server
    }

    /// Send a request and return the channel its replies arrive on.
    fn send(&self, request: &Request) -> Result<(u64, mpsc::Receiver<Reply>), Error> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = self.shared.pending.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(why) = &pending.closed {
                return Err(Error::Closed(why.clone()));
            }
            pending.waiters.insert(id, sender);
        }
        let written = {
            let mut writer = self.shared.writer.lock().unwrap_or_else(|e| e.into_inner());
            match writer.as_mut() {
                Some(writer) => write_frame(writer, frame_type::REQUEST, &request.encode(id)).and_then(|()| writer.flush()),
                None => Err(io::Error::new(io::ErrorKind::NotConnected, "the client was shut down")),
            }
        };
        if let Err(error) = written {
            self.shared.pending.lock().unwrap_or_else(|e| e.into_inner()).waiters.remove(&id);
            self.shared.close(error.to_string());
            return Err(Error::Closed(self.shared.closed_reason()));
        }
        Ok((id, receiver))
    }

    fn receive(&self, receiver: &mpsc::Receiver<Reply>) -> Result<Reply, Error> {
        let reply = receiver.recv().map_err(|_| Error::Closed(self.shared.closed_reason()))?;
        if reply.status.is_error() {
            let message = Decoder::new(reply.body()).text().unwrap_or_else(|_| reply.status.describe().to_string());
            return Err(Error::Remote { status: reply.status, message });
        }
        Ok(reply)
    }

    fn call(&self, request: &Request) -> Result<Reply, Error> {
        let (_, receiver) = self.send(request)?;
        self.receive(&receiver)
    }

    /// One round trip; returns how long it took.
    pub fn ping(&self) -> Result<Duration, Error> {
        let start = Instant::now();
        self.call(&Request::Ping)?;
        Ok(start.elapsed())
    }

    /// The served filesystem's size and free space.
    pub fn statfs(&self) -> Result<Space, Error> {
        let reply = self.call(&Request::Statfs)?;
        let mut d = Decoder::new(reply.body());
        Ok(Space::decode(&mut d)?)
    }

    /// The attributes of `path` (relative to the served root; empty for the root).
    pub fn stat(&self, path: impl AsRef<[u8]>) -> Result<Attrs, Error> {
        let reply = self.call(&Request::Stat { path: path.as_ref().to_vec() })?;
        let mut d = Decoder::new(reply.body());
        Ok(Attrs::decode(&mut d)?)
    }

    /// A directory's entries, sorted by name, with their attributes.
    pub fn read_dir(&self, path: impl AsRef<[u8]>) -> Result<Vec<Entry>, Error> {
        let reply = self.call(&Request::ReadDir { path: path.as_ref().to_vec() })?;
        let mut d = Decoder::new(reply.body());
        Ok(decode_entries(&mut d)?)
    }

    /// Every entry below `path`, each named by its path relative to `path`, depth first in
    /// name order, handed to `each` a page at a time as pages arrive.
    pub fn walk(&self, path: impl AsRef<[u8]>, mut each: impl FnMut(Vec<Entry>)) -> Result<(), Error> {
        let (_, receiver) = self.send(&Request::Walk { path: path.as_ref().to_vec() })?;
        loop {
            let reply = self.receive(&receiver)?;
            let mut d = Decoder::new(reply.body());
            each(decode_entries(&mut d)?);
            if reply.status == Status::Ok {
                return Ok(());
            }
        }
    }

    /// Open a regular file for reading.
    pub fn open(&self, path: impl AsRef<[u8]>) -> Result<(Handle, Attrs), Error> {
        let reply = self.call(&Request::Open { path: path.as_ref().to_vec() })?;
        let mut d = Decoder::new(reply.body());
        let handle = Handle(d.var()?);
        Ok((handle, Attrs::decode(&mut d)?))
    }

    /// Up to `len` bytes at `offset`; fewer only at the end of the file, or when `len` is
    /// over the server's limit.
    pub fn read(&self, handle: Handle, offset: u64, len: u32) -> Result<Vec<u8>, Error> {
        let mut reply = self.call(&Request::Read { handle: handle.0, offset, len })?;
        reply.payload.drain(..reply.start);
        Ok(reply.payload)
    }

    /// Fill as much of `buf` as one read gives; returns the count.
    pub fn read_into(&self, handle: Handle, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let reply = self.call(&Request::Read { handle: handle.0, offset, len })?;
        let body = reply.body();
        let n = body.len().min(buf.len());
        buf[..n].copy_from_slice(&body[..n]);
        Ok(n)
    }

    pub fn close(&self, handle: Handle) -> Result<(), Error> {
        self.call(&Request::Close { handle: handle.0 }).map(drop)
    }

    /// Close the connection: the server sees the end of its input and exits. Calls still
    /// waiting fail. Dropping the client does the same.
    pub fn shutdown(&self) {
        self.shared.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(reader) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = reader.join();
        }
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.wait();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn fatal_text(payload: &[u8]) -> String {
    Decoder::new(payload).text().unwrap_or_else(|_| "the server stopped".into())
}

fn read_replies(mut reader: impl Read, shared: &Shared) {
    let why = loop {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break "the server closed the connection".to_string(),
            Err(error) => break Error::from(error).to_string(),
        };
        match frame.kind {
            frame_type::REPLY => {}
            frame_type::FATAL => break fatal_text(&frame.payload),
            other => break format!("protocol error: unexpected frame {other}"),
        }
        let (id, status, start) = match decode_reply_header(&frame.payload) {
            Ok(header) => header,
            Err(error) => break format!("protocol error: bad reply: {error}"),
        };
        let mut pending = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
        let waiter = if status == Status::More { pending.waiters.get(&id).cloned() } else { pending.waiters.remove(&id) };
        drop(pending);
        match waiter {
            // A caller that gave up has dropped its receiver; its reply is discarded.
            Some(waiter) => {
                let _ = waiter.send(Reply { status, payload: frame.payload, start });
            }
            None => break format!("protocol error: reply to unknown request {id}"),
        }
    };
    shared.close(why);
}
