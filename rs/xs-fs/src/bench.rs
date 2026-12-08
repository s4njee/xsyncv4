//! Reading a file as fast as the connection allows: the throughput check of `xs-fs bench`
//! and `xs-mount --diagnose`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{Client, Error};

/// What a read took.
#[derive(Debug, Clone, Copy)]
pub struct Bench {
    pub bytes: u64,
    pub took: Duration,
    /// The mean time from asking for a chunk to having it.
    pub mean_request: Duration,
}

impl Bench {
    pub fn mib_per_second(&self) -> f64 {
        self.bytes as f64 / f64::from(1u32 << 20) / self.took.as_secs_f64().max(1e-9)
    }
}

/// Read the first `limit` bytes of `path` (all of it if smaller) in chunks of `chunk`
/// bytes, with `depth` requests in flight, each thread taking the next chunk in turn.
pub fn read_file(client: &Arc<Client>, path: &[u8], depth: usize, chunk: u32, limit: u64) -> Result<Bench, Error> {
    let (handle, attrs) = client.open(path)?;
    let end = attrs.size.min(limit);
    let next = Arc::new(AtomicU64::new(0));
    let start = Instant::now();
    let workers: Vec<_> = (0..depth.max(1))
        .map(|_| {
            let client = client.clone();
            let next = next.clone();
            std::thread::spawn(move || -> Result<(u64, Duration, u64), Error> {
                let (mut bytes, mut waited, mut requests) = (0u64, Duration::ZERO, 0u64);
                loop {
                    let offset = next.fetch_add(u64::from(chunk), Ordering::Relaxed);
                    if offset >= end {
                        return Ok((bytes, waited, requests));
                    }
                    let asked = Instant::now();
                    let len = (end - offset).min(u64::from(chunk)) as u32;
                    bytes += client.read(handle, offset, len)?.len() as u64;
                    waited += asked.elapsed();
                    requests += 1;
                }
            })
        })
        .collect();
    let (mut bytes, mut waited, mut requests) = (0u64, Duration::ZERO, 0u64);
    let mut failed = None;
    for worker in workers {
        match worker.join() {
            Ok(Ok((b, w, r))) => {
                bytes += b;
                waited += w;
                requests += r;
            }
            Ok(Err(error)) => failed = failed.or(Some(error)),
            Err(_) => failed = failed.or(Some(Error::Protocol("a reader thread panicked".into()))),
        }
    }
    let took = start.elapsed();
    let _ = client.close(handle);
    if let Some(error) = failed {
        return Err(error);
    }
    if bytes != end {
        return Err(Error::Protocol(format!("read {bytes} bytes of {end}")));
    }
    Ok(Bench { bytes, took, mean_request: waited / requests.max(1) as u32 })
}
