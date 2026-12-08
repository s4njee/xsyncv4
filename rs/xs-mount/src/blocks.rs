//! The block cache: fixed-size pieces of server files, in memory and on disk.
//!
//! A block is keyed by the identity of the file version it came from (device, inode, size,
//! modification and change times; see `Attrs::same_version`) and its index, so a changed
//! file never serves stale blocks: its new version has a new key.
//!
//! On disk each block is its own file, `DIR/FILEKEY/INDEX`, written to `DIR/tmp` and renamed
//! into place, with an 8-byte checksum after the data. Rename makes a block appear whole or
//! not at all; the checksum catches the rest (a block whose data never reached the disk
//! before a power cut), so a damaged block is dropped and fetched again rather than served.
//! The cache needs no index file: opening it scans the directory.
//!
//! Both tiers evict the least recently used blocks past their size limit. Blocks of
//! pinned files are never evicted from disk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use xs_fs::Attrs;

/// The size of a block: what one fetch reads from the server.
pub const BLOCK: u64 = 1 << 20;

/// Identifies one version of one server file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileKey(pub u64);

impl FileKey {
    /// FNV-1a over the fields that identify a version (stable across builds, unlike std's
    /// hasher, so the disk cache survives upgrades).
    pub fn of(attrs: &Attrs) -> FileKey {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let fields = [
            attrs.dev,
            attrs.ino,
            attrs.size,
            attrs.mtime.secs as u64,
            u64::from(attrs.mtime.nanos),
            attrs.ctime.secs as u64,
            u64::from(attrs.ctime.nanos),
        ];
        for field in fields {
            for byte in field.to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        FileKey(hash)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockKey {
    pub file: FileKey,
    pub index: u64,
}

/// How many bytes block `index` of a file of `size` bytes holds.
pub fn block_len(size: u64, index: u64) -> usize {
    size.saturating_sub(index * BLOCK).min(BLOCK) as usize
}

/// A 64-bit checksum of a block, fast enough to check on every disk read.
fn checksum(data: &[u8]) -> u64 {
    let mut hash = 0x9e37_79b9_7f4a_7c15u64 ^ data.len() as u64;
    let (words, rest) = data.as_chunks::<8>();
    for word in words {
        hash = (hash ^ u64::from_le_bytes(*word)).wrapping_mul(0xff51_afd7_ed55_8ccd).rotate_left(29);
    }
    for &byte in rest {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    }
    hash ^ (hash >> 32)
}

/// Least-recently-used bookkeeping shared by both tiers: a use counter per key, and the
/// keys in order of last use.
#[derive(Default)]
struct Lru {
    tick: u64,
    last_use: HashMap<BlockKey, (u64, u64)>,
    order: BTreeMap<u64, BlockKey>,
    bytes: u64,
}

impl Lru {
    fn touch(&mut self, key: BlockKey) -> bool {
        let Some(&(tick, size)) = self.last_use.get(&key) else { return false };
        self.order.remove(&tick);
        self.tick += 1;
        self.order.insert(self.tick, key);
        self.last_use.insert(key, (self.tick, size));
        true
    }

    fn insert(&mut self, key: BlockKey, size: u64) {
        self.remove(key);
        self.tick += 1;
        self.order.insert(self.tick, key);
        self.last_use.insert(key, (self.tick, size));
        self.bytes += size;
    }

    fn remove(&mut self, key: BlockKey) -> bool {
        match self.last_use.remove(&key) {
            Some((tick, size)) => {
                self.order.remove(&tick);
                self.bytes -= size;
                true
            }
            None => false,
        }
    }

    /// The least recently used key that `keep` does not protect.
    fn oldest(&self, keep: impl Fn(&BlockKey) -> bool) -> Option<BlockKey> {
        self.order.values().find(|key| !keep(key)).copied()
    }
}

type Blocks = HashMap<BlockKey, Arc<Vec<u8>>>;

/// Recently used blocks, in memory.
pub struct MemoryCache {
    limit: u64,
    state: Mutex<(Lru, Blocks)>,
}

impl MemoryCache {
    pub fn new(limit: u64) -> MemoryCache {
        MemoryCache { limit, state: Mutex::new((Lru::default(), HashMap::new())) }
    }

    pub fn get(&self, key: BlockKey) -> Option<Arc<Vec<u8>>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let block = state.1.get(&key).cloned()?;
        state.0.touch(key);
        Some(block)
    }

    pub fn contains(&self, key: BlockKey) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).1.contains_key(&key)
    }

    pub fn put(&self, key: BlockKey, block: Arc<Vec<u8>>) {
        if self.limit == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (lru, blocks) = &mut *state;
        lru.insert(key, block.len() as u64);
        blocks.insert(key, block);
        while lru.bytes > self.limit {
            let Some(oldest) = lru.oldest(|_| false) else { break };
            lru.remove(oldest);
            blocks.remove(&oldest);
        }
    }

    pub fn forget(&self, file: FileKey) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (lru, blocks) = &mut *state;
        blocks.retain(|key, _| {
            let keep = key.file != file;
            if !keep {
                lru.remove(*key);
            }
            keep
        });
    }

    pub fn bytes(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).0.bytes
    }
}

/// Blocks on disk, kept across mounts.
pub struct DiskCache {
    dir: PathBuf,
    limit: u64,
    state: Mutex<DiskState>,
    temp: AtomicU64,
}

#[derive(Default)]
struct DiskState {
    lru: Lru,
    pinned: HashSet<FileKey>,
}

fn block_path(dir: &Path, key: BlockKey) -> PathBuf {
    dir.join(format!("{:016x}", key.file.0)).join(format!("{:x}", key.index))
}

impl DiskCache {
    /// Open (or create) the cache in `dir`, holding at most `limit` bytes. Existing blocks
    /// are found by scanning; the oldest by modification time count as least recently used.
    /// Half-written temporary files from an earlier run are removed.
    pub fn open(dir: impl Into<PathBuf>, limit: u64) -> io::Result<DiskCache> {
        let dir = dir.into();
        let _ = fs::remove_dir_all(dir.join("tmp"));
        fs::create_dir_all(dir.join("tmp"))?;
        let mut found = Vec::new();
        for file_dir in fs::read_dir(&dir)? {
            let file_dir = file_dir?;
            let name = file_dir.file_name();
            let Some(file) = name.to_str().and_then(|name| u64::from_str_radix(name, 16).ok()) else { continue };
            if name.len() != 16 || !file_dir.file_type()?.is_dir() {
                continue;
            }
            for block in fs::read_dir(file_dir.path())? {
                let block = block?;
                let Some(index) = block.file_name().to_str().and_then(|name| u64::from_str_radix(name, 16).ok()) else {
                    continue;
                };
                let metadata = block.metadata()?;
                found.push((metadata.modified().ok(), BlockKey { file: FileKey(file), index }, metadata.len()));
            }
        }
        found.sort_by_key(|(modified, key, _)| (*modified, *key));
        let mut state = DiskState::default();
        for (_, key, size) in found {
            state.lru.insert(key, size);
        }
        let cache = DiskCache { dir, limit, state: Mutex::new(state), temp: AtomicU64::new(0) };
        cache.evict();
        Ok(cache)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The most bytes kept.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// The block, if it is on disk, of the expected length and intact. A damaged block is
    /// removed.
    pub fn get(&self, key: BlockKey, expected_len: usize) -> Option<Vec<u8>> {
        if !self.state.lock().unwrap_or_else(|e| e.into_inner()).lru.touch(key) {
            return None;
        }
        let path = block_path(&self.dir, key);
        let mut data = fs::read(&path).ok();
        let good = data.as_mut().is_some_and(|data| {
            data.len() == expected_len + 8 && {
                let stored = u64::from_le_bytes(data[expected_len..].try_into().expect("8 bytes"));
                data.truncate(expected_len);
                checksum(data) == stored
            }
        });
        if good {
            data
        } else {
            self.remove(key);
            None
        }
    }

    pub fn contains(&self, key: BlockKey) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).lru.last_use.contains_key(&key)
    }

    /// Store a block, then evict down to the limit.
    pub fn put(&self, key: BlockKey, data: &[u8]) -> io::Result<()> {
        let temp = self.dir.join("tmp").join(format!("{}-{}", std::process::id(), self.temp.fetch_add(1, Ordering::Relaxed)));
        let written = (|| {
            let mut file = fs::File::create(&temp)?;
            file.write_all(data)?;
            file.write_all(&checksum(data).to_le_bytes())?;
            drop(file);
            let path = block_path(&self.dir, key);
            fs::create_dir_all(path.parent().expect("a block has a directory"))?;
            fs::rename(&temp, &path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temp);
            return written;
        }
        self.state.lock().unwrap_or_else(|e| e.into_inner()).lru.insert(key, data.len() as u64 + 8);
        self.evict();
        Ok(())
    }

    fn remove(&self, key: BlockKey) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).lru.remove(key);
        let path = block_path(&self.dir, key);
        let _ = fs::remove_file(&path);
        if let Some(parent) = path.parent() {
            // Succeeds only once the directory is empty.
            let _ = fs::remove_dir(parent);
        }
    }

    fn evict(&self) {
        loop {
            let victim = {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.lru.bytes <= self.limit {
                    return;
                }
                match state.lru.oldest(|key| state.pinned.contains(&key.file)) {
                    Some(victim) => victim,
                    None => return,
                }
            };
            self.remove(victim);
        }
    }

    /// Drop every block of a file version (one that changed on the server).
    pub fn forget(&self, file: FileKey) {
        let keys: Vec<BlockKey> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.lru.last_use.keys().filter(|key| key.file == file).copied().collect()
        };
        for key in keys {
            self.remove(key);
        }
    }

    /// Keep these files' blocks however full the cache gets, and only these (replacing
    /// earlier pins).
    pub fn set_pinned(&self, files: impl IntoIterator<Item = FileKey>) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pinned = files.into_iter().collect();
        self.evict();
    }

    pub fn bytes(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).lru.bytes
    }
}

/// Memory in front of an optional disk cache.
pub struct BlockStore {
    pub memory: MemoryCache,
    pub disk: Option<DiskCache>,
}

impl BlockStore {
    pub fn new(memory_limit: u64, disk: Option<DiskCache>) -> BlockStore {
        BlockStore { memory: MemoryCache::new(memory_limit), disk }
    }

    /// A block from memory, else from disk (then kept in memory too).
    pub fn get(&self, key: BlockKey, expected_len: usize) -> Option<Arc<Vec<u8>>> {
        if let Some(block) = self.memory.get(key) {
            return Some(block);
        }
        let block = Arc::new(self.disk.as_ref()?.get(key, expected_len)?);
        self.memory.put(key, block.clone());
        Some(block)
    }

    pub fn contains(&self, key: BlockKey) -> bool {
        self.memory.contains(key) || self.disk.as_ref().is_some_and(|disk| disk.contains(key))
    }

    /// Keep a fetched block. A disk write that fails (a full disk) only costs the cache.
    pub fn put(&self, key: BlockKey, block: Arc<Vec<u8>>) {
        if let Some(disk) = &self.disk {
            let _ = disk.put(key, &block);
        }
        self.memory.put(key, block);
    }

    pub fn forget(&self, file: FileKey) {
        self.memory.forget(file);
        if let Some(disk) = &self.disk {
            disk.forget(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xs_fs::{Kind, Time};

    fn temp(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("xs-mount-blocks-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn key(file: u64, index: u64) -> BlockKey {
        BlockKey { file: FileKey(file), index }
    }

    #[test]
    fn file_keys_change_with_the_version() {
        let attrs = Attrs {
            kind: Kind::File,
            size: 10,
            mode: 0o644,
            dev: 1,
            ino: 2,
            mtime: Time { secs: 3, nanos: 4 },
            atime: Time { secs: 5, nanos: 6 },
            ctime: Time { secs: 7, nanos: 8 },
            btime: None,
        };
        let same = Attrs { atime: Time { secs: 99, nanos: 0 }, mode: 0o600, ..attrs.clone() };
        assert_eq!(FileKey::of(&attrs), FileKey::of(&same), "access time and mode do not matter");
        for changed in [
            Attrs { size: 11, ..attrs.clone() },
            Attrs { mtime: Time { secs: 3, nanos: 5 }, ..attrs.clone() },
            Attrs { ctime: Time { secs: 8, nanos: 8 }, ..attrs.clone() },
            Attrs { ino: 3, ..attrs.clone() },
        ] {
            assert_ne!(FileKey::of(&attrs), FileKey::of(&changed));
        }
        assert_eq!(FileKey::of(&attrs), FileKey(FileKey::of(&attrs).0), "stable");
    }

    #[test]
    fn block_lengths_end_with_the_file() {
        assert_eq!(block_len(0, 0), 0);
        assert_eq!(block_len(BLOCK * 2 + 5, 0), BLOCK as usize);
        assert_eq!(block_len(BLOCK * 2 + 5, 2), 5);
        assert_eq!(block_len(BLOCK * 2, 2), 0);
    }

    #[test]
    fn memory_evicts_the_least_recently_used() {
        let memory = MemoryCache::new(300);
        for i in 0..3 {
            memory.put(key(1, i), Arc::new(vec![i as u8; 100]));
        }
        assert!(memory.get(key(1, 0)).is_some(), "touch block 0");
        memory.put(key(1, 3), Arc::new(vec![3; 100]));
        assert!(memory.contains(key(1, 0)));
        assert!(!memory.contains(key(1, 1)), "the least recently used went");
        assert_eq!(memory.bytes(), 300);
        memory.forget(FileKey(1));
        assert_eq!(memory.bytes(), 0);
        assert!(MemoryCache::new(0).get(key(1, 0)).is_none());
    }

    #[test]
    fn disk_blocks_survive_reopening_and_damage_is_caught() {
        let dir = temp("persist");
        let cache = DiskCache::open(&dir, 1 << 30).unwrap();
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        cache.put(key(0xabc, 7), &data).unwrap();
        assert_eq!(cache.get(key(0xabc, 7), 1000).unwrap(), data);
        assert!(cache.get(key(0xabc, 7), 999).is_none(), "the wrong length is refused");
        assert!(!cache.contains(key(0xabc, 7)), "and removed");
        cache.put(key(0xabc, 7), &data).unwrap();
        cache.put(key(0xabc, 8), &data[..10]).unwrap();
        drop(cache);
        // A leftover temporary file, as a crash would leave.
        fs::write(dir.join("tmp/123-0"), b"partial").unwrap();
        let cache = DiskCache::open(&dir, 1 << 30).unwrap();
        assert_eq!(fs::read_dir(dir.join("tmp")).unwrap().count(), 0);
        assert_eq!(cache.bytes(), 1008 + 18);
        assert_eq!(cache.get(key(0xabc, 8), 10).unwrap(), &data[..10]);
        // Zeros where the data should be: the checksum no longer matches.
        let path = block_path(&dir, key(0xabc, 7));
        let mut bytes = fs::read(&path).unwrap();
        bytes[..1000].fill(0);
        fs::write(&path, bytes).unwrap();
        assert!(cache.get(key(0xabc, 7), 1000).is_none());
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn disk_eviction_spares_pinned_files() {
        let dir = temp("evict");
        let cache = DiskCache::open(&dir, 3 * 108).unwrap();
        cache.set_pinned([FileKey(1)]);
        for i in 0..2 {
            cache.put(key(1, i), &[1; 100]).unwrap();
        }
        for i in 0..3 {
            cache.put(key(2, i), &[2; 100]).unwrap();
        }
        assert!(cache.contains(key(1, 0)) && cache.contains(key(1, 1)), "pinned blocks stay");
        assert!(cache.contains(key(2, 2)) && !cache.contains(key(2, 0)) && !cache.contains(key(2, 1)));
        assert_eq!(cache.bytes(), 3 * 108);
        cache.set_pinned([]);
        cache.put(key(3, 0), &[3; 100]).unwrap();
        assert!(!cache.contains(key(1, 0)), "unpinned, the oldest goes first");
        cache.forget(FileKey(1));
        assert!(!dir.join(format!("{:016x}", 1)).exists(), "an emptied file directory is removed");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_store_fills_memory_from_disk() {
        let dir = temp("store");
        let store = BlockStore::new(1 << 20, Some(DiskCache::open(&dir, 1 << 30).unwrap()));
        store.put(key(5, 0), Arc::new(vec![9; 50]));
        store.memory.forget(FileKey(5));
        assert!(store.contains(key(5, 0)), "still on disk");
        assert_eq!(*store.get(key(5, 0), 50).unwrap(), vec![9; 50]);
        assert!(store.memory.contains(key(5, 0)), "back in memory");
        store.forget(FileKey(5));
        assert!(!store.contains(key(5, 0)));
        let _ = fs::remove_dir_all(dir);
    }
}
