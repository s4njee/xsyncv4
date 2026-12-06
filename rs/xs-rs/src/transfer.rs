//! The transfer module root: the sender and receiver engines, the writer both send
//! through, and the helpers they share. The sender is `transfer::sender`, the receiver
//! `transfer::receiver`, the writer `transfer::outbox`, and the itemized output events
//! `transfer::event`.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use xs_wire::Frame;

use crate::protocol::{decode_err, msg_kind};

fn msg_code(frame: &Frame) -> io::Result<Option<i32>> {
    let message = xs_wire::Message::decode(&frame.payload).map_err(decode_err)?;
    if message.kind == msg_kind::FATAL {
        if !message.text.is_empty() {
            eprintln!("xs-rs: {}", message.text);
        }
        return Ok(Some(message.code as i32));
    }
    if message.kind == msg_kind::ERROR && !message.text.is_empty() {
        eprintln!("xs-rs: {}", message.text);
    }
    Ok(None)
}

static DRY_RUN_BYTES: AtomicU64 = AtomicU64::new(0);
static DRY_RUN_FILES: AtomicU64 = AtomicU64::new(0);
static DELETED: AtomicU64 = AtomicU64::new(0);

/// What the receiver counted as transferred: a pulling client's receiver records its own
/// totals, and a pushing client the receiver's latest progress acknowledgment (as the C++
/// client sets `xfer` from the acknowledged counts after a dry run's DONE).
pub(crate) fn record_totals(bytes: u64, files: u64) {
    DRY_RUN_BYTES.store(bytes, Ordering::Relaxed);
    DRY_RUN_FILES.store(files, Ordering::Relaxed);
}

/// Entries the receiver deleted (or would delete): its own count, or DONE's.
pub(crate) fn record_deleted(deleted: u64) {
    DELETED.store(deleted, Ordering::Relaxed);
}

/// What `record_deleted` last saw.
pub fn deleted() -> u64 {
    DELETED.load(Ordering::Relaxed)
}

/// The totals `record_totals` last saw: (bytes, files).
pub fn totals() -> (u64, u64) {
    (DRY_RUN_BYTES.load(Ordering::Relaxed), DRY_RUN_FILES.load(Ordering::Relaxed))
}

mod event;
mod file;
mod hardlink;
mod outbox;
mod receiver;
mod sender;

pub use receiver::run_receiver;
pub use sender::run_sender;
pub(crate) use file::abandon_temps;
