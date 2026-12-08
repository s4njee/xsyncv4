//! The Windows side of `ffi`: the same functions, from the Win32 API and the standard
//! library. What Windows has no equivalent for (device nodes, FIFOs, owners by number,
//! directory-relative files) answers `Unsupported`, and the engine does without it.

use std::ffi::{c_int, c_void};
use std::fs::{File, FileTimes, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::IntoRawHandle;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Handle = *mut c_void;

const STD_INPUT_HANDLE: u32 = -10i32 as u32;
const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
const STD_ERROR_HANDLE: u32 = -12i32 as u32;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[repr(C)]
#[derive(Default)]
struct Coord {
    x: i16,
    y: i16,
}

#[repr(C)]
#[derive(Default)]
struct SmallRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

#[repr(C)]
#[derive(Default)]
struct ConsoleScreenBufferInfo {
    size: Coord,
    cursor: Coord,
    attributes: u16,
    window: SmallRect,
    maximum: Coord,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
#[derive(Default)]
struct SystemTimeParts {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(which: u32) -> Handle;
    fn SetStdHandle(which: u32, handle: Handle) -> i32;
    fn GetConsoleScreenBufferInfo(console: Handle, info: *mut ConsoleScreenBufferInfo) -> i32;
    fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
    fn SetConsoleMode(console: Handle, mode: u32) -> i32;
    fn FileTimeToSystemTime(time: *const FileTime, parts: *mut SystemTimeParts) -> i32;
    fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const SystemTimeParts, local: *mut SystemTimeParts) -> i32;
}

fn unsupported(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("{what} is not available on Windows"))
}

fn std_handle(fd: c_int) -> Option<Handle> {
    let which = match fd {
        0 => STD_INPUT_HANDLE,
        1 => STD_OUTPUT_HANDLE,
        2 => STD_ERROR_HANDLE,
        _ => return None,
    };
    // SAFETY: GetStdHandle only reads the process's standard handle table.
    let handle = unsafe { GetStdHandle(which) };
    (!handle.is_null() && handle as isize != -1).then_some(handle)
}

/// The console on standard stream `fd` (0, 1 or 2): (columns, rows) of its window.
pub fn terminal_size(fd: c_int) -> Option<(u16, u16)> {
    let handle = std_handle(fd)?;
    let mut info = ConsoleScreenBufferInfo::default();
    // SAFETY: the handle came from GetStdHandle and `info` is valid for writing.
    if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
        return None;
    }
    let columns = info.window.right - info.window.left + 1;
    let rows = info.window.bottom - info.window.top + 1;
    (columns > 0 && rows > 0).then_some((columns as u16, rows as u16))
}

/// Let the console on standard error read the escape sequences progress lines use (Windows
/// Terminal does already; the older console window needs asking).
pub fn enable_escapes() {
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    let Some(handle) = std_handle(2) else { return };
    let mut mode = 0;
    // SAFETY: the handle came from GetStdHandle; both calls fail harmlessly on a non-console.
    unsafe {
        if GetConsoleMode(handle, &mut mode) != 0 {
            SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

/// `render`'s `%t`: local time as `%Y/%m/%d %H:%M:%S`, or `?` when it is not representable.
pub fn local_time(seconds: i64) -> String {
    let Some(ticks) = seconds.checked_add(11_644_473_600).and_then(|s| s.checked_mul(10_000_000)).filter(|&t| t >= 0) else {
        return "?".into();
    };
    let time = FileTime { low: ticks as u32, high: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SystemTimeParts::default(), SystemTimeParts::default());
    // SAFETY: both structures are valid for the call.
    if unsafe { FileTimeToSystemTime(&time, &mut utc) } == 0 {
        return "?".into();
    }
    // Windows ignores TZ; `TZ=UTC`, as scripts and tests set it on Unix, is honoured here.
    if std::env::var("TZ").is_ok_and(|zone| matches!(zone.as_str(), "UTC" | "UTC0" | "GMT" | "GMT0")) {
        local = utc;
    // SAFETY: both structures are valid for the call; a null zone means the current one.
    } else if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
        return "?".into();
    }
    format!("{:04}/{:02}/{:02} {:02}:{:02}:{:02}", local.year, local.month, local.day, local.hour, local.minute, local.second)
}

fn system_time(sec: i64, nsec: i64) -> SystemTime {
    let nsec = nsec.clamp(0, 999_999_999) as u32;
    if sec >= 0 {
        UNIX_EPOCH + Duration::new(sec as u64, nsec)
    } else {
        UNIX_EPOCH - Duration::from_secs(sec.unsigned_abs()) + Duration::from_nanos(u64::from(nsec))
    }
}

fn file_times(atime: Option<i64>, mtime: Option<(i64, i64)>) -> FileTimes {
    let mut times = FileTimes::new();
    if let Some(sec) = atime {
        times = times.set_accessed(system_time(sec, 0));
    }
    if let Some((sec, nsec)) = mtime {
        times = times.set_modified(system_time(sec, nsec));
    }
    times
}

/// Set the modification time (and leave the access time alone), optionally without
/// following a final symlink. Windows keeps times to 100 ns.
pub fn set_mtime(path: &Path, sec: i64, nsec: i64, nofollow: bool) -> io::Result<()> {
    set_times(path, None, Some((sec, nsec)), nofollow)
}

/// Set the access and/or modification time of a path, a directory included.
pub fn set_times(path: &Path, atime: Option<i64>, mtime: Option<(i64, i64)>, nofollow: bool) -> io::Result<()> {
    let flags = FILE_FLAG_BACKUP_SEMANTICS | if nofollow { FILE_FLAG_OPEN_REPARSE_POINT } else { 0 };
    let file = OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(flags).open(path)?;
    file.set_times(file_times(atime, mtime))
}

pub fn set_file_times(file: &File, atime: Option<i64>, mtime: Option<(i64, i64)>) -> io::Result<()> {
    file.set_times(file_times(atime, mtime))
}

pub fn make_node(_path: &Path, _kind: u8, _mode: u32, _rdev: u32) -> io::Result<()> {
    Err(unsupported("a device node or socket"))
}

pub fn make_fifo(_path: &Path, _mode: u32) -> io::Result<()> {
    Err(unsupported("a FIFO"))
}

/// Windows owners are SIDs, not numbers: no name is sent for a number, and none is mapped.
pub fn user_name(_id: u32) -> Option<Vec<u8>> {
    None
}

pub fn group_name(_id: u32) -> Option<Vec<u8>> {
    None
}

pub fn user_id(_name: &[u8]) -> Option<u32> {
    None
}

pub fn group_id(_name: &[u8]) -> Option<u32> {
    None
}

pub fn current_ids() -> (u32, u32) {
    (0, 0)
}

pub fn is_root() -> bool {
    false
}

/// Windows writes no core dumps of its own; nothing to do.
pub fn keep_secrets_out_of_dumps() {}

pub fn effective_uid() -> u32 {
    0
}

pub fn effective_gid() -> u32 {
    0
}

pub fn can_set_gid(_gid: u32) -> bool {
    false
}

/// Windows has no umask; new files get `0o644` and directories `0o755`, as under the
/// usual Unix one.
pub fn current_umask() -> u32 {
    0o022
}

/// Windows has no small per-process limit on open handles.
pub fn raise_open_files() -> u64 {
    16384
}

/// A read on a Windows pipe cannot wait with a timeout: report the input readable, so the
/// caller reads (and blocks) at once.
pub fn readable_within(_handle: crate::os::RawFd, _milliseconds: c_int) -> io::Result<bool> {
    Ok(true)
}

/// Point the process's standard output at `file`, which it keeps.
pub fn redirect_stdout(file: File) -> io::Result<()> {
    let handle = file.into_raw_handle();
    // SAFETY: the handle is open and is not closed after this: the process now owns it.
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, handle) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn make_pipe() -> io::Result<(File, File)> {
    Err(unsupported("XS_DATA_STREAMS"))
}

pub fn create_at(_dir: &File, _name: &[u8], _mode: u32) -> io::Result<File> {
    Err(unsupported("creating a file relative to a directory handle"))
}

pub fn rename_at(_dir: &File, _from: &[u8], _to: &[u8]) -> io::Result<()> {
    Err(unsupported("renaming relative to a directory handle"))
}

pub fn unlink_at(_dir: &File, _name: &[u8]) -> io::Result<()> {
    Err(unsupported("removing relative to a directory handle"))
}

pub fn fchown_fd(_handle: crate::os::RawFd, _uid: Option<u32>, _gid: Option<u32>) -> io::Result<()> {
    Err(unsupported("changing a file's owner by number"))
}

pub fn chown_path(_path: &Path, _uid: Option<u32>, _gid: Option<u32>, _nofollow: bool) -> io::Result<()> {
    Err(unsupported("changing a file's owner by number"))
}
