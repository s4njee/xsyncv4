//! Server attributes as Windows file information: times, attribute bits, sizes, IDs.

use xs_fs::{Attrs, Kind, Time};

pub const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// The cluster size the volume reports; allocation sizes are rounded up to it.
pub const CLUSTER: u64 = 4096;

/// Seconds from 1601-01-01 (the FILETIME epoch) to 1970-01-01.
const EPOCH_GAP: i64 = 11_644_473_600;

/// What WinFsp's `FSP_FSCTL_FILE_INFO` carries, in portable form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileInfo {
    pub attributes: u32,
    pub allocation_size: u64,
    pub file_size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    pub index_number: u64,
}

/// A Unix time as a FILETIME: 100 ns ticks since 1601. Times before 1601 become 0.
pub fn filetime(time: Time) -> u64 {
    let secs = time.secs.saturating_add(EPOCH_GAP);
    if secs < 0 {
        return 0;
    }
    (secs as u64).saturating_mul(10_000_000).saturating_add(u64::from(time.nanos / 100))
}

/// A file ID for Windows from the server's device and inode: the inode, with the device
/// mixed into the high bits, so files on different server filesystems rarely collide.
pub fn index_number(attrs: &Attrs) -> u64 {
    attrs.ino ^ attrs.dev.rotate_right(16)
}

/// The Windows view of a node. Files are read-only, because the volume is; directories
/// are not marked, since Explorer reads that bit on folders as "customised". Names starting
/// with a dot are hidden when `hide_dot_files` is set.
pub fn file_info(attrs: &Attrs, name: &[u16], hide_dot_files: bool) -> FileInfo {
    let mut attributes = match attrs.kind {
        Kind::Dir => FILE_ATTRIBUTE_DIRECTORY,
        _ => FILE_ATTRIBUTE_READONLY,
    };
    if hide_dot_files && name.first() == Some(&u16::from(b'.')) {
        attributes |= FILE_ATTRIBUTE_HIDDEN;
    }
    let size = if attrs.kind == Kind::File { attrs.size } else { 0 };
    FileInfo {
        attributes,
        allocation_size: size.div_ceil(CLUSTER) * CLUSTER,
        file_size: size,
        creation_time: filetime(attrs.btime.unwrap_or(attrs.mtime)),
        last_access_time: filetime(attrs.atime),
        last_write_time: filetime(attrs.mtime),
        change_time: filetime(attrs.ctime),
        index_number: index_number(attrs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(kind: Kind) -> Attrs {
        Attrs {
            kind,
            size: 5000,
            mode: 0o644,
            dev: 0x42,
            ino: 7,
            mtime: Time { secs: 1_765_065_600, nanos: 123_456_789 },
            atime: Time { secs: 0, nanos: 0 },
            ctime: Time { secs: 1, nanos: 99 },
            btime: None,
        }
    }

    #[test]
    fn filetimes_count_100ns_from_1601() {
        assert_eq!(filetime(Time { secs: 0, nanos: 0 }), 116_444_736_000_000_000);
        assert_eq!(filetime(Time { secs: 0, nanos: 199 }), 116_444_736_000_000_001);
        assert_eq!(filetime(Time { secs: -EPOCH_GAP, nanos: 0 }), 0);
        assert_eq!(filetime(Time { secs: i64::MIN, nanos: 0 }), 0);
        assert_eq!(filetime(Time { secs: i64::MAX, nanos: 0 }), u64::MAX);
    }

    #[test]
    fn files_are_read_only_and_rounded_up_to_clusters() {
        let info = file_info(&attrs(Kind::File), &[u16::from(b'a')], true);
        assert_eq!(info.attributes, FILE_ATTRIBUTE_READONLY);
        assert_eq!((info.file_size, info.allocation_size), (5000, 8192));
        assert_eq!(info.creation_time, info.last_write_time, "no birth time: the modification time");
        assert_eq!(info.change_time, filetime(Time { secs: 1, nanos: 99 }));
        let born = Attrs { btime: Some(Time { secs: 5, nanos: 0 }), ..attrs(Kind::File) };
        assert_eq!(file_info(&born, &[], false).creation_time, filetime(Time { secs: 5, nanos: 0 }));
    }

    #[test]
    fn directories_and_hidden_names() {
        let dir = file_info(&attrs(Kind::Dir), &[u16::from(b'.'), u16::from(b'g')], true);
        assert_eq!(dir.attributes, FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_HIDDEN);
        assert_eq!((dir.file_size, dir.allocation_size), (0, 0));
        let shown = file_info(&attrs(Kind::File), &[u16::from(b'.')], false);
        assert_eq!(shown.attributes, FILE_ATTRIBUTE_READONLY);
    }

    #[test]
    fn index_numbers_mix_the_device_in() {
        let a = attrs(Kind::File);
        let b = Attrs { dev: 0x43, ..a.clone() };
        assert_ne!(index_number(&a), index_number(&b));
        assert_eq!(index_number(&Attrs { dev: 0, ..a.clone() }), 7);
    }
}
