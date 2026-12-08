//! The client: one connection, shared by any number of threads.
//!
//! Each call registers itself under a fresh request ID, writes its request, and waits for
//! the reply with that ID. One reader thread hands every reply to its caller, so calls from
//! different threads are in flight together and finish in whatever order the server
//! answers. When the connection ends, every waiting call fails at once with the reason.
//!
//! A connection can also die without closing: a network that drops packets, a host that
//! went to sleep. `watch` starts a watchdog that ends the connection when a request has
//! waited `timeout` with nothing at all arriving, and pings when the connection is idle so
//! that this is noticed before anyone needs it.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// Each waiting call, and when its request was sent.
    waiters: HashMap<u64, (mpsc::Sender<Reply>, Instant)>,
    /// Set once the connection has ended: why.
    closed: Option<String>,
}

struct Shared {
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    pending: Mutex<Pending>,
    next_id: AtomicU64,
    /// Milliseconds since `start` at which the last frame arrived and the last request
    /// was sent.
    start: Instant,
    last_received: AtomicU64,
    last_sent: AtomicU64,
    /// The process at the other end, for `spawn`ed connections.
    child: Mutex<Option<Child>>,
    /// Ended by the watchdog: the reader may be stuck on a pipe that never closes.
    stalled: AtomicBool,
}

impl Shared {
    fn close(&self, why: String) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.closed.get_or_insert(why);
        // Dropping the senders wakes every waiting call.
        pending.waiters.clear();
    }

    fn millis(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn kill_child(&self) {
        if let Some(child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = child.kill();
        }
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
            start: Instant::now(),
            last_received: AtomicU64::new(0),
            last_sent: AtomicU64::new(0),
            child: Mutex::new(None),
            stalled: AtomicBool::new(false),
        });
        let thread_shared = shared.clone();
        let handle =
            std::thread::Builder::new().name("xs-fs reader".into()).spawn(move || read_replies(reader, &thread_shared))?;
        Ok(Client { shared, server, reader: Mutex::new(Some(handle)) })
    }

    /// Start `command` (such as `ssh host xs-rs --serve-fs /path`) and connect through its
    /// standard input and output. Its standard error is left to the caller's. When the
    /// connection cannot be made, the error says what the command's exit status suggests:
    /// a login ssh refused, or no server program on the host.
    pub fn spawn(mut command: Command) -> Result<Client, Error> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let program = command.get_program().to_string_lossy().into_owned();
        let mut child = command.spawn().map_err(|error| Error::Closed(spawn_failure(&program, &error)))?;
        let stdin = child.stdin.take().expect("stdin was piped");
        let stdout = child.stdout.take().expect("stdout was piped");
        match Client::connect(stdout, stdin) {
            Ok(client) => {
                *client.shared.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
                Ok(client)
            }
            Err(error) => {
                // The other end has hung up, so the process is on its way out: its status
                // says why.
                let deadline = Instant::now() + Duration::from_secs(3);
                let status = loop {
                    match child.try_wait() {
                        Ok(Some(status)) => break Some(status),
                        Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break None;
                        }
                    }
                };
                // With a hint, the hint is the news: the early hang-up is how it showed.
                match status.and_then(|status| status.code()).and_then(|code| exit_hint(&program, code)) {
                    Some(hint) => Err(Error::Closed(hint)),
                    None => Err(error),
                }
            }
        }
    }

    /// Start a watchdog: when a request has been waiting `timeout` and nothing has arrived
    /// for as long, the connection is ended (and a spawned process killed), failing every
    /// waiting call. After `idle` with no request sent, a ping is sent, so a dead connection
    /// is found while idle. The watchdog stops when the connection ends.
    pub fn watch(&self, timeout: Duration, idle: Duration) {
        let shared = self.shared.clone();
        let timeout = timeout.as_millis() as u64;
        let idle = idle.as_millis() as u64;
        let tick = Duration::from_millis((timeout / 4).clamp(10, 500));
        let _ = std::thread::Builder::new().name("xs-fs watchdog".into()).spawn(move || loop {
            std::thread::sleep(tick);
            let now = shared.millis();
            let oldest = {
                let pending = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
                if pending.closed.is_some() {
                    return;
                }
                pending.waiters.values().map(|(_, sent)| *sent).min()
            };
            let quiet = now.saturating_sub(shared.last_received.load(Ordering::Relaxed));
            let waited = oldest.map(|sent| sent.elapsed().as_millis() as u64);
            if waited.is_some_and(|waited| waited >= timeout) && quiet >= timeout {
                shared.stalled.store(true, Ordering::Relaxed);
                shared.close(format!("no reply from the server in {} s", timeout / 1000));
                shared.kill_child();
                return;
            }
            if oldest.is_none() && now.saturating_sub(shared.last_sent.load(Ordering::Relaxed)) >= idle {
                // Sent and forgotten: the reply goes to a dropped receiver.
                let _ = Client::send_on(&shared, &Request::Ping);
            }
        });
    }

    /// Why the connection ended, once it has.
    pub fn closed(&self) -> Option<String> {
        self.shared.pending.lock().unwrap_or_else(|e| e.into_inner()).closed.clone()
    }

    /// The server's hello: its read limit and volume label.
    pub fn server(&self) -> &ServerHello {
        &self.server
    }

    /// Send a request and return the channel its replies arrive on.
    fn send(&self, request: &Request) -> Result<(u64, mpsc::Receiver<Reply>), Error> {
        Client::send_on(&self.shared, request)
    }

    fn send_on(shared: &Shared, request: &Request) -> Result<(u64, mpsc::Receiver<Reply>), Error> {
        let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        {
            let mut pending = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(why) = &pending.closed {
                return Err(Error::Closed(why.clone()));
            }
            pending.waiters.insert(id, (sender, Instant::now()));
        }
        shared.last_sent.store(shared.millis(), Ordering::Relaxed);
        let written = {
            let mut writer = shared.writer.lock().unwrap_or_else(|e| e.into_inner());
            match writer.as_mut() {
                Some(writer) => write_frame(writer, frame_type::REQUEST, &request.encode(id)).and_then(|()| writer.flush()),
                None => Err(io::Error::new(io::ErrorKind::NotConnected, "the client was shut down")),
            }
        };
        if let Err(error) = written {
            shared.pending.lock().unwrap_or_else(|e| e.into_inner()).waiters.remove(&id);
            shared.close(error.to_string());
            return Err(Error::Closed(shared.closed_reason()));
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
    /// waiting fail. Dropping the client does the same. A spawned process that has not
    /// gone within two seconds (a dead network keeps ssh waiting) is killed.
    pub fn shutdown(&self) {
        self.shared.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
        let has_child = self.shared.child.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if let Some(reader) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !reader.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if !reader.is_finished() {
                self.shared.kill_child();
            }
            // Without a process to kill, a reader on a stalled pipe may never return: leave it.
            if has_child || !self.shared.stalled.load(Ordering::Relaxed) || reader.is_finished() {
                let _ = reader.join();
            }
        }
        self.shared.close("the client was shut down".into());
        if let Some(mut child) = self.shared.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.wait();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Why `program` could not be started.
fn spawn_failure(program: &str, error: &io::Error) -> String {
    if error.kind() != io::ErrorKind::NotFound {
        return format!("cannot run {program}: {error}");
    }
    if is_ssh(program) && cfg!(windows) {
        format!("{program} was not found: add the OpenSSH client (Settings > System > Optional features), or give -e")
    } else {
        format!("{program} was not found")
    }
}

/// Whether the program is ssh, by its file name.
pub fn is_ssh(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    name == "ssh" || name == "ssh.exe"
}

/// What an exit status means when the connection failed before the server's hello.
fn exit_hint(program: &str, code: i32) -> Option<String> {
    match code {
        255 if is_ssh(program) => Some(
            "ssh could not connect or log in (its message is above); the login must not ask for a password: \
             check that `ssh HOST true` runs on its own"
                .into(),
        ),
        127 => Some(
            "the server program was not found on the host: install xs-rs there (`xs-rs --install HOST`) or give --server-cmd"
                .into(),
        ),
        126 => Some("the server program on the host could not be run".into()),
        _ => None,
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
        shared.last_received.store(shared.millis(), Ordering::Relaxed);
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
        let waiter = if status == Status::More {
            pending.waiters.get_mut(&id).map(|(waiter, sent)| {
                // A WALK page restarts the clock: the reply is coming.
                *sent = Instant::now();
                waiter.clone()
            })
        } else {
            pending.waiters.remove(&id).map(|(waiter, _)| waiter)
        };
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
