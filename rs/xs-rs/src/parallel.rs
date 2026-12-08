//! Worker budget and the two small pools the transfer engine needs.
//!
//! `-j/--jobs` is the same integer HELLO option as the C++ engine's: zero means
//! the default budget, an explicit value above one also permits splitting one
//! large file into ranges (`fs.cpp:parallel_file_ranges`). The sender reads
//! ranges in parallel and the receiver writes them in parallel; a single file
//! stays serial unless the caller asked for `-jN` with N > 1, as the C++ does.

use std::fs::File;
use std::io;
use crate::os::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::ops::Range;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// The port's default worker budget when `-j` was not given.
pub const DEFAULT_JOBS: usize = 4;
/// A sender's default workers when `-j` was not given: more than the CPU budget, because a sender
/// mostly waits on opening and reading files. Eight readers read many small files 3-4x faster than
/// one on both Raspberry Pis in the compression study, and sixteen no faster than eight.
pub const DEFAULT_SENDER_JOBS: usize = 8;
/// `MAX_WORKERS` in `src/progress.h`.
pub const MAX_WORKERS: usize = 64;
/// The C++ sender uses this range size for remote transfers (`remote.cpp:1562`).
pub const RANGE_SPAN: u64 = 4 << 20;
/// A file this size or larger may be split across ranges (`fs.cpp:1765`).
pub const RANGE_MIN: u64 = 32 << 20;

/// The sending side's workers: `-j` when given, else `DEFAULT_SENDER_JOBS`.
pub fn sender_jobs(jobs: i64) -> usize {
    if jobs > 0 {
        (jobs as usize).min(MAX_WORKERS)
    } else {
        DEFAULT_SENDER_JOBS
    }
}

pub fn effective_jobs(jobs: i64) -> usize {
    if jobs > 0 {
        (jobs as usize).min(MAX_WORKERS)
    } else {
        DEFAULT_JOBS
    }
}

/// Whether an explicit `-jN` asks for range splitting. The C++ checks the raw
/// `g_opt.jobs <= 1`, so the default (zero) remains file-serial for one file.
pub fn explicit_ranges(jobs: i64) -> bool {
    jobs > 1
}

fn read_at(file: &File, offset: u64, want: usize) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; want];
    let mut done = 0usize;
    while done < want {
        match file.read_at(&mut buffer[done..], offset + done as u64) {
            Ok(0) => break,
            Ok(count) => done += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    buffer.truncate(done);
    Ok(buffer)
}

/// Read `total` bytes from `path` in `span`-sized ranges using up to `jobs`
/// workers, passing each completed range to `emit` on the calling thread.
/// Returns false if any range came up short; the emitted ranges are padded so
/// the peer sees a complete, well-formed attempt and the END marks failure.
pub fn read_ranges<F>(path: &Path, total: u64, jobs: usize, span: u64, mut emit: F) -> io::Result<bool>
where
    F: FnMut(u64, Vec<u8>) -> io::Result<()>,
{
    if total == 0 {
        return Ok(true);
    }
    let ranges = total.div_ceil(span) as usize;
    let workers = jobs.clamp(1, ranges.max(1));
    let next = AtomicUsize::new(0);
    let (tx, rx) = channel::<(u64, Vec<u8>, bool)>();
    std::thread::scope(|scope| -> io::Result<bool> {
        for _ in 0..workers {
            let tx = tx.clone();
            let next = &next;
            scope.spawn(move || {
                let file = crate::scan::open_source(path);
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= ranges {
                        break;
                    }
                    let offset = index as u64 * span;
                    let want = (total - offset).min(span) as usize;
                    let (mut bytes, complete) = match file.as_ref() {
                        Ok(file) => match read_at(file, offset, want) {
                            Ok(bytes) => {
                                let complete = bytes.len() == want;
                                (bytes, complete)
                            }
                            Err(_) => (Vec::new(), false),
                        },
                        Err(_) => (Vec::new(), false),
                    };
                    bytes.resize(want, 0);
                    if tx.send((offset, bytes, complete)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut complete = true;
        for _ in 0..ranges {
            let (offset, bytes, ok) = rx.recv().map_err(|_| io::Error::other("a range worker stopped"))?;
            complete &= ok;
            emit(offset, bytes)?;
        }
        Ok(complete)
    })
}

pub struct WriteJob {
    fd: Fd,
    /// A DATA frame's records, and where in them this write's bytes are.
    records: Arc<Vec<u8>>,
    bytes: Range<usize>,
    offset: i64,
    key: (u32, u32, u32),
    end: i64,
}

pub struct WriteDone {
    pub key: (u32, u32, u32),
    pub start: i64,
    pub end: i64,
    pub result: io::Result<()>,
}

/// An open output, shared with the writers by its descriptor (a handle on Windows). The
/// receiver keeps the file open until every write queued for it is done.
#[derive(Clone, Copy)]
pub struct Fd(isize);

impl Fd {
    pub fn of(file: &File) -> Fd {
        #[cfg(unix)]
        let raw = std::os::unix::io::AsRawFd::as_raw_fd(file) as isize;
        #[cfg(windows)]
        let raw = std::os::windows::io::AsRawHandle::as_raw_handle(file) as isize;
        Fd(raw)
    }

    fn with<R>(self, use_file: impl FnOnce(&File) -> R) -> R {
        // SAFETY: the descriptor is open for as long as a write is queued on it (see above),
        // and ManuallyDrop keeps this borrowed File from closing it.
        #[cfg(unix)]
        let file = unsafe { <File as std::os::unix::io::FromRawFd>::from_raw_fd(self.0 as i32) };
        #[cfg(windows)]
        let file = unsafe { <File as std::os::windows::io::FromRawHandle>::from_raw_handle(self.0 as _) };
        use_file(&std::mem::ManuallyDrop::new(file))
    }
}

fn write_at(fd: Fd, bytes: &[u8], offset: i64) -> io::Result<()> {
    fd.with(|file| {
        if crate::sparse::enabled() {
            return crate::sparse::write_runs(bytes, offset as u64, |run, at| file.write_all_at(run, at));
        }
        file.write_all_at(bytes, offset as u64)
    })
}

/// A pool of receiving writers. Files are only published after every queued
/// write has completed, so the event loop can keep parsing DATA frames while
/// several ranges of one file are written at once.
pub struct WritePool {
    jobs: Vec<Sender<WriteJob>>,
    done: Receiver<WriteDone>,
    workers: Vec<JoinHandle<()>>,
    next: usize,
}

impl WritePool {
    pub fn new(count: usize) -> Self {
        let count = count.clamp(1, MAX_WORKERS);
        let (done_tx, done) = channel();
        let mut jobs = Vec::with_capacity(count);
        let mut workers = Vec::with_capacity(count);
        for _ in 0..count {
            let (tx, rx) = channel::<WriteJob>();
            jobs.push(tx);
            let done_tx = done_tx.clone();
            workers.push(std::thread::spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = write_at(job.fd, &job.records[job.bytes.clone()], job.offset);
                    let _ = done_tx.send(WriteDone { key: job.key, start: job.offset, end: job.end, result });
                }
            }));
        }
        Self { jobs, done, workers, next: 0 }
    }

    pub fn submit(&mut self, fd: Fd, records: Arc<Vec<u8>>, bytes: Range<usize>, offset: i64, end: i64, key: (u32, u32, u32)) {
        let index = self.next % self.jobs.len();
        self.next = self.next.wrapping_add(1);
        let _ = self.jobs[index].send(WriteJob { fd, records, bytes, offset, key, end });
    }

    pub fn try_done(&self) -> Option<WriteDone> {
        self.done.try_recv().ok()
    }

    pub fn recv_done(&self) -> Option<WriteDone> {
        self.done.recv().ok()
    }
}

impl Drop for WritePool {
    fn drop(&mut self) {
        self.jobs.clear();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
