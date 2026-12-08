//! xs-mount: a read-only Windows drive for a tree served by `xs-rs --serve-fs`.
//!
//! Everything Windows asks is answered by [`volume::Volume`] from a tree built from one
//! WALK of the server ([`tree`]), with names mapped as Cygwin and WSL map them
//! ([`names`]) and attributes as Windows expects them ([`info`]); reads go to the server.
//! Only [`winfsp`] is Windows-specific: it loads WinFsp and translates its callbacks.

pub mod blocks;
pub mod fetch;
pub mod info;
pub mod link;
pub mod names;
pub mod snapshot;
pub mod status;
pub mod tree;
pub mod volume;
#[cfg(windows)]
pub mod winfsp;

pub use volume::{Options, Volume};
