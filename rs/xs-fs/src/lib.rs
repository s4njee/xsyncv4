//! The xs mount protocol (`docs/mount-protocol.md`): a read-only remote filesystem.
//!
//! A server (`xs-rs --serve-fs ROOT`, or `xs-fs serve ROOT`) answers requests for one
//! directory tree on its standard input and output, usually through ssh. The client library
//! is portable, so the Windows filesystem (`xs-mount`) and the `xs-fs` tool share it.

pub mod bench;
pub mod client;
pub mod proto;
#[cfg(unix)]
pub mod server;
#[cfg(unix)]
mod sys;
pub mod target;

pub use client::{Client, Error, Handle};
pub use proto::{Attrs, Entry, Kind, ServerHello, Space, Status, Time};
