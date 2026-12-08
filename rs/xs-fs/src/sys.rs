//! The served filesystem's size, from `statvfs`, declared here as xs-rs declares its libc
//! calls (no libc crate). Platforms without a layout below report zeros.

use std::io;
use std::path::Path;

use crate::proto::Space;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct StatVfs {
    bsize: u64,
    frsize: u64,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    files: u64,
    ffree: u64,
    favail: u64,
    fsid: u64,
    flag: u64,
    namemax: u64,
    spare: [i32; 6],
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct StatVfs {
    bsize: u64,
    frsize: u64,
    blocks: u32,
    bfree: u32,
    bavail: u32,
    files: u32,
    ffree: u32,
    favail: u32,
    fsid: u64,
    flag: u64,
    namemax: u64,
}

#[cfg(any(all(target_os = "linux", target_pointer_width = "64"), target_os = "macos"))]
pub fn space(path: &Path) -> io::Result<Space> {
    use std::ffi::{c_char, c_int, CString};
    use std::os::unix::ffi::OsStrExt;

    extern "C" {
        fn statvfs(path: *const c_char, buf: *mut StatVfs) -> c_int;
    }
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut buf = StatVfs::default();
    // SAFETY: `path` is NUL-terminated and `buf` is a writable struct of statvfs's layout.
    if unsafe { statvfs(path.as_ptr(), &mut buf) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // The block counts are 32 bits wide on macOS and 64 on Linux.
    fn wide(count: impl Into<u64>) -> u64 {
        count.into()
    }
    let unit = buf.frsize.max(1);
    Ok(Space {
        total: wide(buf.blocks).saturating_mul(unit),
        free: wide(buf.bfree).saturating_mul(unit),
        avail: wide(buf.bavail).saturating_mul(unit),
    })
}

#[cfg(not(any(all(target_os = "linux", target_pointer_width = "64"), target_os = "macos")))]
pub fn space(_path: &Path) -> io::Result<Space> {
    Ok(Space::default())
}
