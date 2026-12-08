//! The mounted volume in Windows terms, independent of WinFsp: what each filesystem call
//! answers, so it can be tested anywhere. `winfsp.rs` only translates to and from C.
//!
//! Metadata comes from a tree built from one WALK, replaced whole by [`Volume::refresh`].
//! An open file keeps the tree it was opened in, so a refresh never changes a file under
//! a program reading it. Data goes through the block cache ([`crate::fetch`]); the server
//! is reached through a [`Link`] that reconnects. With a disk cache, each walk is saved
//! beside it ([`crate::snapshot`]), and a volume loaded while the server is away starts
//! from that copy.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use xs_fs::{Attrs, Client, Error, Space};

use crate::blocks::{BlockKey, BlockStore, DiskCache, FileKey, BLOCK};
use crate::fetch::{Fetcher, FileSource};
use crate::info::{file_info, FileInfo};
use crate::link::Link;
use crate::names::{wide, WinName};
use crate::snapshot::{self, Listing};
use crate::status::*;
use crate::tree::{Lookup, NodeId, Tree, ROOT};

/// `CreateOptions` bits WinFsp passes to Open.
pub const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
pub const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;

/// How long a STATFS answer is reused.
const SPACE_TTL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct Options {
    /// Mark names starting with a dot hidden, as Unix shells hide them.
    pub hide_dot_files: bool,
    /// Bytes of recently read blocks kept in memory.
    pub memory_cache: u64,
    /// A directory for the disk cache and its size limit in bytes; `None` for no disk cache.
    pub disk_cache: Option<(PathBuf, u64)>,
    /// The largest read-ahead window, in 1 MiB blocks; 0 turns read-ahead off.
    pub read_ahead: u64,
    /// Threads fetching ahead (and filling pins).
    pub workers: usize,
    /// Server paths (relative, `/`-separated) whose files are kept on disk in full.
    pub pins: Vec<Vec<u8>>,
}

impl Default for Options {
    fn default() -> Self {
        Options { hide_dot_files: false, memory_cache: 256 << 20, disk_cache: None, read_ahead: 16, workers: 4, pins: Vec::new() }
    }
}

pub struct Volume {
    link: Link,
    tree: RwLock<Arc<Tree>>,
    fetcher: Fetcher,
    label: String,
    options: Options,
    space: Mutex<Option<(Instant, Space)>>,
    /// Loaded from the saved copy of the tree, the server being away.
    from_snapshot: bool,
}

/// An open file or directory, in the tree it was opened in. A file's server handle is
/// opened at its first uncached read, so the many opens Explorer makes just to read
/// attributes cost no round trip.
pub struct OpenFile {
    tree: Arc<Tree>,
    pub node: NodeId,
    source: Option<Arc<FileSource>>,
}

/// What a refresh found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Refresh {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
}

/// Where filling the pins stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinProgress {
    pub files: usize,
    pub bytes: u64,
    pub cached_bytes: u64,
    pub failed_blocks: u64,
}

fn walk(client: &Client) -> Result<Listing, Error> {
    let root = client.stat("")?;
    let mut entries = Vec::new();
    client.walk("", |page| entries.extend(page))?;
    Ok(Listing { label: client.server().label.clone(), root, entries })
}

impl Volume {
    /// Walk the server's whole tree and build the volume from it. If the server cannot be
    /// reached and the disk cache holds a saved walk, build it from that instead, marked
    /// stale so the first connection refreshes it.
    pub fn load(link: impl Into<Link>, options: Options) -> Result<Volume, Error> {
        let link = link.into();
        let dir = options.disk_cache.as_ref().map(|(dir, _)| dir.clone());
        let (listing, from_snapshot) = match link.current().and_then(|(client, _)| walk(&client)) {
            Ok(listing) => (listing, false),
            Err(error) => match dir.as_deref().and_then(snapshot::load) {
                Some(listing) => (listing, true),
                None => return Err(error),
            },
        };
        let label = listing.label.clone();
        let mut volume = Volume::new(link, Tree::from_walk(listing.root.clone(), listing.entries.clone()), label, options)?;
        volume.from_snapshot = from_snapshot;
        if from_snapshot {
            volume.fetcher.stats().stale.store(true, Ordering::Relaxed);
        } else {
            volume.save(&listing);
        }
        Ok(volume)
    }

    pub fn new(link: impl Into<Link>, tree: Tree, label: String, options: Options) -> std::io::Result<Volume> {
        let link = link.into();
        let disk = match &options.disk_cache {
            Some((dir, limit)) => Some(DiskCache::open(dir, *limit)?),
            None => None,
        };
        let store = BlockStore::new(options.memory_cache, disk);
        let fetcher = Fetcher::new(link.clone(), store, options.read_ahead, options.workers);
        let volume = Volume {
            link,
            tree: RwLock::new(Arc::new(tree)),
            fetcher,
            label,
            options,
            space: Mutex::new(None),
            from_snapshot: false,
        };
        volume.update_pins();
        Ok(volume)
    }

    /// Keep the walk beside the disk cache, for mounting with the server away.
    fn save(&self, listing: &Listing) {
        if let Some((dir, _)) = &self.options.disk_cache {
            if let Err(error) = snapshot::save(dir, listing) {
                eprintln!("xs-mount: could not save the tree in {}: {error}", dir.display());
            }
        }
    }

    /// Whether the tree came from the saved copy rather than the server.
    pub fn from_snapshot(&self) -> bool {
        self.from_snapshot
    }

    /// The current tree.
    pub fn tree(&self) -> Arc<Tree> {
        self.tree.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The connection to the server.
    pub fn link(&self) -> &Link {
        &self.link
    }

    /// The label as the server gave it.
    pub fn label_text(&self) -> &str {
        &self.label
    }

    pub fn fetcher(&self) -> &Fetcher {
        &self.fetcher
    }

    /// The label, cut to the 32 UTF-16 units a volume label holds.
    pub fn label(&self) -> WinName {
        let mut label = wide(&self.label);
        label.truncate(32);
        label
    }

    /// Total and available bytes. Asked again at most every few seconds, without waiting
    /// for a connection; when the server cannot be reached, the last answer (or zero)
    /// stands.
    pub fn space(&self) -> Space {
        let mut cached = self.space.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((when, space)) = *cached {
            if when.elapsed() < SPACE_TTL {
                return space;
            }
        }
        match self.link.now().ok_or(()).and_then(|(client, _)| client.statfs().map_err(drop)) {
            Ok(space) => {
                *cached = Some((Instant::now(), space));
                space
            }
            Err(_) => cached.map(|(_, space)| space).unwrap_or_default(),
        }
    }

    fn find(tree: &Tree, path: &[u16]) -> Result<NodeId, NtStatus> {
        match tree.lookup(path) {
            Lookup::Found(id) => Ok(id),
            Lookup::NotFound => Err(STATUS_OBJECT_NAME_NOT_FOUND),
            Lookup::PathNotFound => Err(STATUS_OBJECT_PATH_NOT_FOUND),
        }
    }

    fn info_in(&self, tree: &Tree, node: NodeId) -> FileInfo {
        let node = tree.node(node);
        file_info(&node.attrs, &node.name, self.options.hide_dot_files)
    }

    /// The information of the entry at `path`, in the current tree.
    pub fn stat(&self, path: &[u16]) -> Result<FileInfo, NtStatus> {
        let tree = self.tree();
        let node = Self::find(&tree, path)?;
        Ok(self.info_in(&tree, node))
    }

    /// An open file's information, from the tree it was opened in.
    pub fn file_info(&self, file: &OpenFile) -> FileInfo {
        self.info_in(&file.tree, file.node)
    }

    /// The tree an open file belongs to.
    pub fn file_tree<'a>(&self, file: &'a OpenFile) -> &'a Tree {
        &file.tree
    }

    pub fn open(&self, path: &[u16], create_options: u32) -> Result<OpenFile, NtStatus> {
        let tree = self.tree();
        let node = Self::find(&tree, path)?;
        let entry = tree.node(node);
        let is_dir = entry.is_dir();
        if create_options & FILE_DIRECTORY_FILE != 0 && !is_dir {
            return Err(STATUS_NOT_A_DIRECTORY);
        }
        if create_options & FILE_NON_DIRECTORY_FILE != 0 && is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let source = (!is_dir).then(|| Arc::new(FileSource::new(entry.server_path.clone(), entry.attrs.clone())));
        Ok(OpenFile { tree, node, source })
    }

    /// Fill `buf` from `offset`. Short only at the end of the file; at or past it,
    /// `STATUS_END_OF_FILE`.
    pub fn read(&self, file: &OpenFile, offset: u64, buf: &mut [u8]) -> Result<usize, NtStatus> {
        match &file.source {
            Some(source) => self.fetcher.read(source, offset, buf),
            None => Err(STATUS_FILE_IS_A_DIRECTORY),
        }
    }

    /// Release a file. The server handle, if any, is closed; a failure is not reported,
    /// since Windows has already let go of the file.
    pub fn close(&self, file: OpenFile) {
        if let Some(source) = &file.source {
            self.fetcher.close(source);
        }
    }

    /// A directory's entries after `marker` (all of them without one), each with its
    /// information: `.` and `..` first, except in the root, then the children in order.
    pub fn read_dir(&self, dir: &OpenFile, marker: Option<&[u16]>) -> Result<Vec<(WinName, FileInfo)>, NtStatus> {
        let tree = &dir.tree;
        let node = tree.node(dir.node);
        if !node.is_dir() {
            return Err(STATUS_NOT_A_DIRECTORY);
        }
        let dot = wide(".");
        let dotdot = wide("..");
        let mut entries = Vec::new();
        if dir.node != ROOT {
            if marker.is_none() {
                entries.push((dot.clone(), self.info_in(tree, dir.node)));
            }
            if marker.is_none() || marker == Some(&dot[..]) {
                entries.push((dotdot.clone(), self.info_in(tree, node.parent)));
            }
        }
        let children = match marker {
            None => tree.children(dir.node),
            Some(marker) if marker == dot || marker == dotdot => tree.children(dir.node),
            Some(marker) => tree.children_after(dir.node, marker),
        };
        entries.extend(children.iter().map(|&id| (tree.node(id).name.clone(), self.info_in(tree, id))));
        Ok(entries)
    }

    /// Whether a read found a file changed since the tree was read, so a refresh is due.
    pub fn is_stale(&self) -> bool {
        self.fetcher.stats().stale.load(Ordering::Relaxed)
    }

    /// Read the tree again and put it in place. Blocks of files that changed or went away
    /// are dropped from the cache. On failure the old tree stays.
    pub fn refresh(&self) -> Result<Refresh, Error> {
        self.fetcher.stats().stale.store(false, Ordering::Relaxed);
        let listing = match self.link.current().and_then(|(client, _)| walk(&client)) {
            Ok(listing) => listing,
            Err(error) => {
                self.fetcher.stats().stale.store(true, Ordering::Relaxed);
                return Err(error);
            }
        };
        let new = Tree::from_walk(listing.root.clone(), listing.entries.clone());
        let old = self.tree();
        let files = |tree: &Tree| -> HashMap<Vec<u8>, Attrs> {
            (1..tree.len())
                .map(|id| tree.node(id))
                .filter(|node| !node.is_dir())
                .map(|node| (node.server_path.clone(), node.attrs.clone()))
                .collect()
        };
        let (before, after) = (files(&old), files(&new));
        let mut report = Refresh::default();
        for (path, attrs) in &before {
            match after.get(path) {
                Some(now) if now.same_version(attrs) => {}
                Some(_) => {
                    report.changed += 1;
                    self.fetcher.store().forget(FileKey::of(attrs));
                }
                None => {
                    report.removed += 1;
                    self.fetcher.store().forget(FileKey::of(attrs));
                }
            }
        }
        report.added = after.keys().filter(|path| !before.contains_key(*path)).count();
        *self.tree.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(new);
        self.update_pins();
        self.save(&listing);
        Ok(report)
    }

    /// The files under the pinned paths, in the current tree.
    fn pinned_files(&self) -> Vec<(Vec<u8>, Attrs)> {
        let tree = self.tree();
        let pinned = |path: &[u8]| {
            self.options.pins.iter().any(|pin| {
                pin.is_empty() || path == pin.as_slice() || (path.starts_with(pin) && path.get(pin.len()) == Some(&b'/'))
            })
        };
        (1..tree.len())
            .map(|id| tree.node(id))
            .filter(|node| !node.is_dir() && pinned(&node.server_path))
            .map(|node| (node.server_path.clone(), node.attrs.clone()))
            .collect()
    }

    fn update_pins(&self) {
        if let Some(disk) = &self.fetcher.store().disk {
            disk.set_pinned(self.pinned_files().iter().map(|(_, attrs)| FileKey::of(attrs)).collect::<HashSet<_>>());
        }
    }

    /// Fetch every block of the pinned files that is not yet on disk, `workers` at a
    /// time, calling `progress` as blocks arrive. Without a disk cache, nothing to do.
    pub fn fill_pins(&self, mut progress: impl FnMut(PinProgress)) -> PinProgress {
        let mut state = PinProgress::default();
        let Some(disk) = &self.fetcher.store().disk else { return state };
        let files: Vec<Arc<FileSource>> =
            self.pinned_files().into_iter().map(|(path, attrs)| Arc::new(FileSource::new(path, attrs))).collect();
        state.files = files.len();
        let mut missing = Vec::new();
        for source in &files {
            state.bytes += source.size;
            for index in 0..source.size.div_ceil(BLOCK) {
                let len = crate::blocks::block_len(source.size, index) as u64;
                if disk.contains(BlockKey { file: source.key, index }) {
                    state.cached_bytes += len;
                } else {
                    missing.push((source.clone(), index, len));
                }
            }
        }
        progress(state);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..self.options.workers.max(1) {
                let sender = sender.clone();
                let (missing, next) = (&missing, &next);
                scope.spawn(move || {
                    while let Some((source, index, len)) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let ok = self.fetcher.block(source, *index).is_ok();
                        if sender.send((*len, ok)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            for (len, ok) in receiver {
                if ok {
                    state.cached_bytes += len;
                } else {
                    state.failed_blocks += 1;
                }
                progress(state);
            }
        });
        for source in &files {
            self.fetcher.close(source);
        }
        state
    }
}
