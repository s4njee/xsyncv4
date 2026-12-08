//! xs-mount: a read-only Windows drive for a tree served by `xs-rs --serve-fs`.
//!
//! Everything Windows asks is answered by [`volume::Volume`] from a tree built from one
//! WALK of the server ([`tree`]), with names mapped as Cygwin and WSL map them
//! ([`names`]) and attributes as Windows expects them ([`info`]); reads go to the server.
//! [`app`] runs mounts for the console and the tray alike, with their settings from
//! [`config`] and [`settings`], logging to [`log`]; [`diagnose`] checks what they need.
//! Only `winfsp` (which loads WinFsp and translates its callbacks), `tray` and `win`
//! are Windows-specific.

pub mod app;
pub mod blocks;
pub mod config;
pub mod diagnose;
pub mod fetch;
pub mod icon;
pub mod info;
pub mod link;
pub mod log;
pub mod login;
pub mod names;
pub mod settings;
pub mod snapshot;
pub mod status;
#[cfg(windows)]
pub mod tray;
pub mod tree;
pub mod volume;
#[cfg(windows)]
pub mod win;
#[cfg(windows)]
pub mod winfsp;

pub use volume::{Options, Volume};
