//! Reading files through the block cache.
//!
//! A read is cut into blocks. Each comes from the cache, or is fetched from the server in
//! one request, with the blocks of one read fetched in parallel. A block already being
//! fetched for one caller is waited for by the others, never fetched twice. When a file is
//! read sequentially, the next blocks are fetched ahead of it by background workers, the
//! window doubling with each sequential read up to a limit.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use xs_fs::{Attrs, Client, Error, Handle};

use crate::blocks::{block_len, BlockKey, BlockStore, FileKey, BLOCK};
use crate::link::Link;
use crate::status::*;

/// A file's version and data had changed on the server since the tree was read.
pub const STATUS_FILE_INVALID: NtStatus = 0xC000_0098u32 as i32;
/// The file was closed.
const STATUS_FILE_CLOSED: NtStatus = 0xC000_0128u32 as i32;

/// Why a fetch failed.
enum Failure {
    Client(Error),
    /// The file on the server is not the version the tree knows.
    Changed,
    /// The file was closed; read-ahead for it has nothing to do.
    FileClosed,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Failure {
        Failure::Client(error)
    }
}

/// The most blocks of one read fetched at once.
const PARALLEL_BLOCKS: usize = 16;

enum Remote {
    Unopened,
    /// A handle, valid in one generation of the link.
    Open(Handle, u64),
    Closed,
}

/// One version of one server file, as reads and read-ahead see it.
pub struct FileSource {
    pub key: FileKey,
    pub size: u64,
    pub server_path: Vec<u8>,
    attrs: Attrs,
    remote: Mutex<Remote>,
    /// Where the last read ended, and the read-ahead window in blocks.
    last_end: AtomicU64,
    window: AtomicU64,
}

impl FileSource {
    pub fn new(server_path: Vec<u8>, attrs: Attrs) -> FileSource {
        FileSource {
            key: FileKey::of(&attrs),
            size: attrs.size,
            server_path,
            attrs,
            remote: Mutex::new(Remote::Unopened),
            last_end: AtomicU64::new(0),
            window: AtomicU64::new(0),
        }
    }

    fn blocks(&self) -> u64 {
        self.size.div_ceil(BLOCK)
    }
}

/// Counters, for tests and diagnostics.
#[derive(Default)]
pub struct Stats {
    /// Blocks fetched from the server, and their bytes.
    pub fetched: AtomicU64,
    pub fetched_bytes: AtomicU64,
    /// Blocks served from the cache.
    pub hits: AtomicU64,
    /// Blocks queued for read-ahead.
    pub read_ahead: AtomicU64,
    /// Set when a file turned out to have changed on the server: the tree is stale.
    pub stale: AtomicBool,
}

struct Flight {
    result: Mutex<Option<Result<Arc<Vec<u8>>, NtStatus>>>,
    done: Condvar,
}

struct Inner {
    link: Link,
    store: BlockStore,
    flights: Mutex<HashMap<BlockKey, Arc<Flight>>>,
    stats: Stats,
}

pub struct Fetcher {
    inner: Arc<Inner>,
    queue: Option<SyncSender<(Arc<FileSource>, u64)>>,
    workers: Vec<JoinHandle<()>>,
    read_ahead: u64,
}

impl Fetcher {
    /// `read_ahead` is the largest window in blocks (0 turns read-ahead off); `workers`
    /// threads fetch ahead.
    pub fn new(link: Link, store: BlockStore, read_ahead: u64, workers: usize) -> Fetcher {
        let inner = Arc::new(Inner { link, store, flights: Mutex::new(HashMap::new()), stats: Stats::default() });
        let (queue, workers) = if read_ahead > 0 && workers > 0 {
            let (sender, receiver) = mpsc::sync_channel::<(Arc<FileSource>, u64)>(256);
            let receiver = Arc::new(Mutex::new(receiver));
            let workers = (0..workers)
                .filter_map(|n| {
                    let inner = inner.clone();
                    let receiver = receiver.clone();
                    std::thread::Builder::new()
                        .name(format!("xs-mount read-ahead {n}"))
                        .spawn(move || loop {
                            let job = receiver.lock().unwrap_or_else(|e| e.into_inner()).recv();
                            let Ok((source, index)) = job else { break };
                            if !matches!(*source.remote.lock().unwrap_or_else(|e| e.into_inner()), Remote::Closed) {
                                let _ = inner.block(&source, index);
                            }
                        })
                        .ok()
                })
                .collect();
            (Some(sender), workers)
        } else {
            (None, Vec::new())
        };
        Fetcher { inner, queue, workers, read_ahead }
    }

    pub fn store(&self) -> &BlockStore {
        &self.inner.store
    }

    pub fn stats(&self) -> &Stats {
        &self.inner.stats
    }

    /// One block of a file, from the cache or the server.
    pub fn block(&self, source: &FileSource, index: u64) -> Result<Arc<Vec<u8>>, NtStatus> {
        self.inner.block(source, index)
    }

    /// Fill `buf` from `offset`; short only at the end of the file.
    pub fn read(&self, source: &Arc<FileSource>, offset: u64, buf: &mut [u8]) -> Result<usize, NtStatus> {
        if offset >= source.size {
            return Err(STATUS_END_OF_FILE);
        }
        let end = source.size.min(offset.saturating_add(buf.len() as u64));
        let first = offset / BLOCK;
        let last = (end - 1) / BLOCK;
        let indexes: Vec<u64> = (first..=last).collect();
        for group in indexes.chunks(PARALLEL_BLOCKS) {
            let blocks: Vec<Result<Arc<Vec<u8>>, NtStatus>> = if group.len() == 1 {
                vec![self.inner.block(source, group[0])]
            } else {
                std::thread::scope(|scope| {
                    let running: Vec<_> =
                        group.iter().map(|&index| scope.spawn(move || self.inner.block(source, index))).collect();
                    running.into_iter().map(|run| run.join().unwrap_or(Err(STATUS_UNEXPECTED_IO_ERROR))).collect()
                })
            };
            for (&index, block) in group.iter().zip(blocks) {
                let block = block?;
                let block_start = index * BLOCK;
                let from = offset.max(block_start);
                let to = end.min(block_start + block.len() as u64);
                if to <= from {
                    return Err(STATUS_FILE_INVALID);
                }
                let dest = (from - offset) as usize;
                buf[dest..dest + (to - from) as usize]
                    .copy_from_slice(&block[(from - block_start) as usize..(to - block_start) as usize]);
            }
        }
        self.read_ahead(source, offset, end, last);
        Ok((end - offset) as usize)
    }

    /// After a read of `offset..end`: if it continued the previous one, grow the window and
    /// queue the blocks after `last` that are neither cached nor being fetched.
    fn read_ahead(&self, source: &Arc<FileSource>, offset: u64, end: u64, last: u64) {
        let Some(queue) = &self.queue else { return };
        let previous = source.last_end.swap(end, Ordering::Relaxed);
        let window = if offset == previous {
            let grown = (source.window.load(Ordering::Relaxed) * 2).clamp(2, self.read_ahead);
            source.window.store(grown, Ordering::Relaxed);
            grown
        } else {
            source.window.store(0, Ordering::Relaxed);
            return;
        };
        for index in last + 1..=(last + window).min(source.blocks().saturating_sub(1)) {
            let key = BlockKey { file: source.key, index };
            if self.inner.store.contains(key) || self.inner.flights.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&key) {
                continue;
            }
            if queue.try_send((source.clone(), index)).is_err() {
                break;
            }
            self.inner.stats.read_ahead.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Release the file's server handle; queued read-ahead for it is dropped.
    pub fn close(&self, source: &FileSource) {
        let previous = std::mem::replace(&mut *source.remote.lock().unwrap_or_else(|e| e.into_inner()), Remote::Closed);
        if let Remote::Open(handle, generation) = previous {
            if let Some((client, current)) = self.inner.link.now() {
                if current == generation {
                    let _ = client.close(handle);
                }
            }
        }
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.queue.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Inner {
    /// The file's server handle in the link's current generation: opened (again, after a
    /// reconnect) by path, and checked to still be the version the tree knows.
    fn handle(&self, source: &FileSource) -> Result<(Arc<Client>, Handle), Failure> {
        let (client, generation) = self.link.current()?;
        let mut remote = source.remote.lock().unwrap_or_else(|e| e.into_inner());
        match *remote {
            Remote::Open(handle, opened) if opened == generation => Ok((client, handle)),
            Remote::Closed => Err(Failure::FileClosed),
            _ => {
                let (handle, attrs) = client.open(&source.server_path)?;
                if !attrs.same_version(&source.attrs) {
                    // Its blocks would be filed under the old version's key.
                    let _ = client.close(handle);
                    self.stats.stale.store(true, Ordering::Relaxed);
                    return Err(Failure::Changed);
                }
                *remote = Remote::Open(handle, generation);
                Ok((client, handle))
            }
        }
    }

    fn block(&self, source: &FileSource, index: u64) -> Result<Arc<Vec<u8>>, NtStatus> {
        let key = BlockKey { file: source.key, index };
        let len = block_len(source.size, index);
        if let Some(block) = self.store.get(key, len) {
            self.stats.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(block);
        }
        let (flight, mine) = {
            let mut flights = self.flights.lock().unwrap_or_else(|e| e.into_inner());
            match flights.get(&key) {
                Some(flight) => (flight.clone(), false),
                // A fetch that finished since the miss above stored its block before
                // leaving the map, so it is found now rather than fetched twice.
                None if self.store.contains(key) => {
                    drop(flights);
                    if let Some(block) = self.store.get(key, len) {
                        self.stats.hits.fetch_add(1, Ordering::Relaxed);
                        return Ok(block);
                    }
                    return self.fetch(source, index, len).inspect(|block| self.store.put(key, block.clone()));
                }
                None => {
                    let flight = Arc::new(Flight { result: Mutex::new(None), done: Condvar::new() });
                    flights.insert(key, flight.clone());
                    (flight, true)
                }
            }
        };
        if !mine {
            let mut result = flight.result.lock().unwrap_or_else(|e| e.into_inner());
            while result.is_none() {
                result = flight.done.wait(result).unwrap_or_else(|e| e.into_inner());
            }
            match result.clone().expect("set before notifying") {
                Ok(block) => return Ok(block),
                // The fetch failed for its caller, perhaps only because that caller's
                // copy of the file was closed: try with this one.
                Err(_) => {
                    drop(result);
                    return self.fetch(source, index, len).inspect(|block| self.store.put(key, block.clone()));
                }
            }
        }
        let result = self.fetch(source, index, len);
        if let Ok(block) = &result {
            self.store.put(key, block.clone());
        }
        *flight.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
        flight.done.notify_all();
        self.flights.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        result
    }

    /// One block from the server. A connection lost during the fetch is waited for (within
    /// the link's grace period) and the fetch made once more on the new one.
    fn fetch(&self, source: &FileSource, index: u64, len: usize) -> Result<Arc<Vec<u8>>, NtStatus> {
        let mut retried = false;
        loop {
            match self.fetch_once(source, index, len) {
                Err(Failure::Client(Error::Closed(_))) if !retried => retried = true,
                Err(Failure::Client(error)) => return Err(from_error(&error)),
                Err(Failure::Changed) => return Err(STATUS_FILE_INVALID),
                Err(Failure::FileClosed) => return Err(STATUS_FILE_CLOSED),
                Ok(block) => {
                    self.stats.fetched.fetch_add(1, Ordering::Relaxed);
                    self.stats.fetched_bytes.fetch_add(len as u64, Ordering::Relaxed);
                    return Ok(block);
                }
            }
        }
    }

    fn fetch_once(&self, source: &FileSource, index: u64, len: usize) -> Result<Arc<Vec<u8>>, Failure> {
        let (client, handle) = self.handle(source)?;
        let mut data = vec![0u8; len];
        let mut filled = 0;
        while filled < len {
            let n = client.read_into(handle, index * BLOCK + filled as u64, &mut data[filled..])?;
            if n == 0 {
                // Shorter than it was: the file changed under the tree.
                self.stats.stale.store(true, Ordering::Relaxed);
                return Err(Failure::Changed);
            }
            filled += n;
        }
        Ok(Arc::new(data))
    }
}
