//! The mounted volume in Windows terms, independent of WinFsp: what each filesystem call
//! answers, so it can be tested anywhere. `winfsp.rs` only translates to and from C.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xs_fs::{Client, Error, Handle, Space};

use crate::info::{file_info, FileInfo};
use crate::names::{wide, WinName};
use crate::status::*;
use crate::tree::{Lookup, NodeId, Tree, ROOT};

/// `CreateOptions` bits WinFsp passes to Open.
pub const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
pub const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;

/// How long a STATFS answer is reused.
const SPACE_TTL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Mark names starting with a dot hidden, as Unix shells hide them.
    pub hide_dot_files: bool,
}

pub struct Volume {
    client: Arc<Client>,
    tree: Tree,
    label: String,
    options: Options,
    space: Mutex<Option<(Instant, Space)>>,
}

/// An open file or directory. The server handle is opened at the first read, so the many
/// opens Explorer makes just to read attributes cost no round trip.
pub struct OpenFile {
    pub node: NodeId,
    remote: Mutex<Option<Handle>>,
}

impl Volume {
    /// Walk the server's whole tree and build the volume from it.
    pub fn load(client: Client, options: Options) -> Result<Volume, Error> {
        let root = client.stat("")?;
        let mut entries = Vec::new();
        client.walk("", |page| entries.extend(page))?;
        let label = client.server().label.clone();
        Ok(Volume::new(client, Tree::from_walk(root, entries), label, options))
    }

    pub fn new(client: Client, tree: Tree, label: String, options: Options) -> Volume {
        Volume { client: Arc::new(client), tree, label, options, space: Mutex::new(None) }
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The label, cut to the 32 UTF-16 units a volume label holds.
    pub fn label(&self) -> WinName {
        let mut label = wide(&self.label);
        label.truncate(32);
        label
    }

    /// Total and available bytes. Asked again at most every few seconds; when the server
    /// cannot be reached, the last answer (or zero) stands.
    pub fn space(&self) -> Space {
        let mut cached = self.space.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((when, space)) = *cached {
            if when.elapsed() < SPACE_TTL {
                return space;
            }
        }
        match self.client.statfs() {
            Ok(space) => {
                *cached = Some((Instant::now(), space));
                space
            }
            Err(_) => cached.map(|(_, space)| space).unwrap_or_default(),
        }
    }

    pub fn lookup(&self, path: &[u16]) -> Result<NodeId, NtStatus> {
        match self.tree.lookup(path) {
            Lookup::Found(id) => Ok(id),
            Lookup::NotFound => Err(STATUS_OBJECT_NAME_NOT_FOUND),
            Lookup::PathNotFound => Err(STATUS_OBJECT_PATH_NOT_FOUND),
        }
    }

    pub fn info(&self, node: NodeId) -> FileInfo {
        let node = self.tree.node(node);
        file_info(&node.attrs, &node.name, self.options.hide_dot_files)
    }

    pub fn open(&self, path: &[u16], create_options: u32) -> Result<OpenFile, NtStatus> {
        let node = self.lookup(path)?;
        let is_dir = self.tree.node(node).is_dir();
        if create_options & FILE_DIRECTORY_FILE != 0 && !is_dir {
            return Err(STATUS_NOT_A_DIRECTORY);
        }
        if create_options & FILE_NON_DIRECTORY_FILE != 0 && is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        Ok(OpenFile { node, remote: Mutex::new(None) })
    }

    fn remote(&self, file: &OpenFile) -> Result<Handle, NtStatus> {
        let mut remote = file.remote.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = *remote {
            return Ok(handle);
        }
        let (handle, _) = self.client.open(&self.tree.node(file.node).server_path).map_err(|error| from_error(&error))?;
        *remote = Some(handle);
        Ok(handle)
    }

    /// Fill `buf` from `offset`, in requests no larger than the server allows. Short only at
    /// the end of the file; at or past it, `STATUS_END_OF_FILE`.
    pub fn read(&self, file: &OpenFile, offset: u64, buf: &mut [u8]) -> Result<usize, NtStatus> {
        let node = self.tree.node(file.node);
        if node.is_dir() {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        if offset >= node.attrs.size {
            return Err(STATUS_END_OF_FILE);
        }
        let handle = self.remote(file)?;
        let wanted = buf.len().min((node.attrs.size - offset).min(usize::MAX as u64) as usize);
        let step = self.client.server().max_read as usize;
        let mut filled = 0;
        while filled < wanted {
            let end = wanted.min(filled + step);
            let n = self
                .client
                .read_into(handle, offset + filled as u64, &mut buf[filled..end])
                .map_err(|error| from_error(&error))?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        Ok(filled)
    }

    /// Release a file. The server handle, if any, is closed; a failure is not reported,
    /// since Windows has already let go of the file.
    pub fn close(&self, file: OpenFile) {
        let remote = file.remote.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = remote {
            let _ = self.client.close(handle);
        }
    }

    /// A directory's entries after `marker` (all of them without one), each with its
    /// information: `.` and `..` first, except in the root, then the children in order.
    pub fn read_dir(&self, dir: &OpenFile, marker: Option<&[u16]>) -> Result<Vec<(WinName, FileInfo)>, NtStatus> {
        let node = self.tree.node(dir.node);
        if !node.is_dir() {
            return Err(STATUS_NOT_A_DIRECTORY);
        }
        let dot = wide(".");
        let dotdot = wide("..");
        let mut entries = Vec::new();
        if dir.node != ROOT {
            if marker.is_none() {
                entries.push((dot.clone(), self.info(dir.node)));
            }
            if marker.is_none() || marker == Some(&dot[..]) {
                entries.push((dotdot.clone(), self.info(node.parent)));
            }
        }
        let children = match marker {
            None => self.tree.children(dir.node),
            Some(marker) if marker == dot || marker == dotdot => self.tree.children(dir.node),
            Some(marker) => self.tree.children_after(dir.node, marker),
        };
        entries.extend(children.iter().map(|&id| (self.tree.node(id).name.clone(), self.info(id))));
        Ok(entries)
    }
}
