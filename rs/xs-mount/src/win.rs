//! The few Win32 calls the app needs outside WinFsp and the tray: local time, free space,
//! drive letters, the login entry in the registry, and opening files and folders.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::path::Path;
use std::ptr;

pub fn wide_z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[repr(C)]
#[derive(Default)]
pub struct SystemTime {
    pub year: u16,
    pub month: u16,
    pub day_of_week: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub milliseconds: u16,
}

pub const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
const RRF_RT_REG_SZ: u32 = 0x0000_0002;
const REG_SZ: u32 = 1;
const ERROR_FILE_NOT_FOUND: i32 = 2;
pub const SW_SHOWNORMAL: i32 = 1;
pub const MB_OK: u32 = 0;
pub const MB_ICONERROR: u32 = 0x10;
pub const MB_ICONINFORMATION: u32 = 0x40;

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(time: *mut SystemTime);
    fn GetDiskFreeSpaceExW(dir: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetLogicalDrives() -> u32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn RegSetKeyValueW(key: isize, subkey: *const u16, value: *const u16, kind: u32, data: *const c_void, size: u32) -> i32;
    fn RegDeleteKeyValueW(key: isize, subkey: *const u16, value: *const u16) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        window: *mut c_void,
        verb: *const u16,
        file: *const u16,
        parameters: *const u16,
        dir: *const u16,
        show: i32,
    ) -> *mut c_void;
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(window: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
}

pub fn local_time() -> SystemTime {
    let mut time = SystemTime::default();
    // SAFETY: fills the struct it is given.
    unsafe { GetLocalTime(&mut time) };
    time
}

/// Bytes free to this user, and the size, of the drive holding `dir`.
pub fn disk_space(dir: &Path) -> Option<(u64, u64)> {
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated path and three out-parameters.
    let ok = unsafe { GetDiskFreeSpaceExW(wide_path(dir).as_ptr(), &mut available, &mut total, &mut free) };
    (ok != 0).then_some((available, total))
}

/// The first drive letter not in use, from Z: down to D:, as WinFsp chooses.
pub fn free_drive_letter() -> Option<String> {
    // SAFETY: no arguments.
    let used = unsafe { GetLogicalDrives() };
    (3..26).rev().find(|&n| used & (1 << n) == 0).map(|n| format!("{}:", (b'A' + n as u8) as char))
}

/// A text value under HKEY_CURRENT_USER, or `None` if it is not there.
pub fn registry_text(subkey: &str, value: &str) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: NUL-terminated names and a buffer of the size given.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide_z(subkey).as_ptr(),
            wide_z(value).as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (status == 0).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

pub fn set_registry_text(subkey: &str, value: &str, data: &str) -> Result<(), String> {
    let data = wide_z(data);
    // SAFETY: NUL-terminated names and data, with the data's size in bytes.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            wide_z(subkey).as_ptr(),
            wide_z(value).as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("cannot write HKEY_CURRENT_USER\\{subkey}\\{value} (error {status})"))
    }
}

pub fn delete_registry_value(subkey: &str, value: &str) -> Result<(), String> {
    // SAFETY: NUL-terminated names.
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide_z(subkey).as_ptr(), wide_z(value).as_ptr()) };
    if status == 0 || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("cannot remove HKEY_CURRENT_USER\\{subkey}\\{value} (error {status})"))
    }
}

/// Open a file, folder or drive as Explorer would; `program` opens `target` with it instead.
pub fn open(target: &str, program: Option<&str>) -> Result<(), String> {
    let (file, parameters) = match program {
        Some(program) => (wide_z(program), Some(wide_z(&format!("\"{target}\"")))),
        None => (wide_z(target), None),
    };
    // SAFETY: NUL-terminated strings that outlive the call.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            wide_z("open").as_ptr(),
            file.as_ptr(),
            parameters.as_ref().map_or(ptr::null(), |p| p.as_ptr()),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success.
    if result as usize > 32 {
        Ok(())
    } else {
        Err(format!("cannot open {target} (error {})", result as usize))
    }
}

pub fn message_box(text: &str, kind: u32) {
    // SAFETY: NUL-terminated strings; no owner window.
    unsafe { MessageBoxW(ptr::null_mut(), wide_z(text).as_ptr(), wide_z("xs-mount").as_ptr(), kind) };
}
