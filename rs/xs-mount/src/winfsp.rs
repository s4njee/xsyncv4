//! WinFsp: the C structures and calls xs-mount uses, and the callbacks that answer them
//! from a [`Volume`].
//!
//! The declarations follow WinFsp 2.x's `winfsp.h` and `fsctl.h`, checked against their
//! static size assertions below. The DLL is loaded at run time, as WinFsp's own `FspLoad`
//! does: from the DLL search path, else from the install directory in the registry. So
//! building needs no WinFsp SDK, and a machine without WinFsp gets a clear message.
//!
//! The volume is read-only: every call that would change something answers
//! `STATUS_MEDIA_WRITE_PROTECTED`, and the volume says so to Windows.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};

use crate::info::{FileInfo, CLUSTER};
use crate::status::*;
use crate::volume::{OpenFile, Volume};

type Pwstr = *mut u16;
type Boolean = u8;
type Psd = *mut c_void;

#[repr(C)]
struct VolumeParams {
    version: u16,
    sector_size: u16,
    sectors_per_allocation_unit: u16,
    max_component_length: u16,
    volume_creation_time: u64,
    volume_serial_number: u32,
    transact_timeout: u32,
    irp_timeout: u32,
    irp_capacity: u32,
    file_info_timeout: u32,
    /// The V0 bitfield, least significant bit first.
    flags: u32,
    prefix: [u16; 192],
    file_system_name: [u16; 16],
    /// The V1 bitfield.
    flags_v1: u32,
    volume_info_timeout: u32,
    dir_info_timeout: u32,
    security_timeout: u32,
    stream_info_timeout: u32,
    ea_timeout: u32,
    fsext_control_code: u32,
    reserved32: [u32; 1],
    reserved64: [u64; 2],
}

// Bits of `VolumeParams::flags`, in the header's order.
const CASE_PRESERVED_NAMES: u32 = 1 << 1;
const UNICODE_ON_DISK: u32 = 1 << 2;
const PERSISTENT_ACLS: u32 = 1 << 3;
const READ_ONLY_VOLUME: u32 = 1 << 9;
const POST_CLEANUP_WHEN_MODIFIED_ONLY: u32 = 1 << 10;
const UM_FILE_CONTEXT_IS_USER_CONTEXT2: u32 = 1 << 16;
// Bits of `VolumeParams::flags_v1`.
const VOLUME_INFO_TIMEOUT_VALID: u32 = 1 << 0;
const DIR_INFO_TIMEOUT_VALID: u32 = 1 << 1;

#[repr(C)]
struct VolumeInfo {
    total_size: u64,
    free_size: u64,
    volume_label_length: u16,
    volume_label: [u16; 32],
}

#[repr(C)]
#[derive(Default)]
struct FspFileInfo {
    file_attributes: u32,
    reparse_tag: u32,
    allocation_size: u64,
    file_size: u64,
    creation_time: u64,
    last_access_time: u64,
    last_write_time: u64,
    change_time: u64,
    index_number: u64,
    hard_links: u32,
    ea_size: u32,
}

/// `FSP_FSCTL_DIR_INFO` without its trailing name, which follows it in memory.
#[repr(C)]
struct DirInfo {
    size: u16,
    file_info: FspFileInfo,
    next_offset_or_padding: [u8; 24],
}

const _: () = assert!(std::mem::size_of::<VolumeParams>() == 504);
const _: () = assert!(std::mem::size_of::<VolumeInfo>() == 88);
const _: () = assert!(std::mem::size_of::<FspFileInfo>() == 72);
const _: () = assert!(std::mem::size_of::<DirInfo>() == 104);

/// The start of `FSP_FILE_SYSTEM`: only `UserContext` is read.
#[repr(C)]
struct FileSystem {
    version: u16,
    user_context: *mut c_void,
}

type Fs = *mut FileSystem;
type Slot = Option<unsafe extern "C" fn()>;

/// `FSP_FILE_SYSTEM_INTERFACE`: 64 function pointers, the unused ones null.
#[repr(C)]
struct Interface {
    get_volume_info: Option<unsafe extern "C" fn(Fs, *mut VolumeInfo) -> NtStatus>,
    set_volume_label: Option<unsafe extern "C" fn(Fs, Pwstr, *mut VolumeInfo) -> NtStatus>,
    get_security_by_name: Option<unsafe extern "C" fn(Fs, Pwstr, *mut u32, Psd, *mut usize) -> NtStatus>,
    create: Option<unsafe extern "C" fn(Fs, Pwstr, u32, u32, u32, Psd, u64, *mut *mut c_void, *mut FspFileInfo) -> NtStatus>,
    open: Option<unsafe extern "C" fn(Fs, Pwstr, u32, u32, *mut *mut c_void, *mut FspFileInfo) -> NtStatus>,
    overwrite: Option<unsafe extern "C" fn(Fs, *mut c_void, u32, Boolean, u64, *mut FspFileInfo) -> NtStatus>,
    cleanup: Option<unsafe extern "C" fn(Fs, *mut c_void, Pwstr, u32)>,
    close: Option<unsafe extern "C" fn(Fs, *mut c_void)>,
    read: Option<unsafe extern "C" fn(Fs, *mut c_void, *mut c_void, u64, u32, *mut u32) -> NtStatus>,
    write: Option<
        unsafe extern "C" fn(Fs, *mut c_void, *mut c_void, u64, u32, Boolean, Boolean, *mut u32, *mut FspFileInfo) -> NtStatus,
    >,
    flush: Option<unsafe extern "C" fn(Fs, *mut c_void, *mut FspFileInfo) -> NtStatus>,
    get_file_info: Option<unsafe extern "C" fn(Fs, *mut c_void, *mut FspFileInfo) -> NtStatus>,
    set_basic_info: Option<unsafe extern "C" fn(Fs, *mut c_void, u32, u64, u64, u64, u64, *mut FspFileInfo) -> NtStatus>,
    set_file_size: Option<unsafe extern "C" fn(Fs, *mut c_void, u64, Boolean, *mut FspFileInfo) -> NtStatus>,
    can_delete: Option<unsafe extern "C" fn(Fs, *mut c_void, Pwstr) -> NtStatus>,
    rename: Option<unsafe extern "C" fn(Fs, *mut c_void, Pwstr, Pwstr, Boolean) -> NtStatus>,
    get_security: Option<unsafe extern "C" fn(Fs, *mut c_void, Psd, *mut usize) -> NtStatus>,
    set_security: Option<unsafe extern "C" fn(Fs, *mut c_void, u32, Psd) -> NtStatus>,
    read_directory: Option<unsafe extern "C" fn(Fs, *mut c_void, Pwstr, Pwstr, *mut c_void, u32, *mut u32) -> NtStatus>,
    resolve_reparse_points: Slot,
    get_reparse_point: Slot,
    set_reparse_point: Slot,
    delete_reparse_point: Slot,
    get_stream_info: Slot,
    get_dir_info_by_name: Slot,
    control: Slot,
    set_delete: Option<unsafe extern "C" fn(Fs, *mut c_void, Pwstr, Boolean) -> NtStatus>,
    create_ex: Slot,
    overwrite_ex: Slot,
    get_ea: Slot,
    set_ea: Slot,
    obsolete0: Slot,
    dispatcher_stopped: Slot,
    reserved: [Slot; 31],
}

const _: () = assert!(std::mem::size_of::<Interface>() == 64 * std::mem::size_of::<usize>());

type CreateFn = unsafe extern "C" fn(Pwstr, *const VolumeParams, *const Interface, *mut Fs) -> NtStatus;
type FsFn = unsafe extern "C" fn(Fs);
type MountPointFn = unsafe extern "C" fn(Fs, Pwstr) -> NtStatus;
type StartFn = unsafe extern "C" fn(Fs, u32) -> NtStatus;
type AddDirInfoFn = unsafe extern "C" fn(*mut DirInfo, *mut c_void, u32, *mut u32) -> Boolean;

/// The WinFsp entry points, resolved from its DLL.
struct Api {
    create: CreateFn,
    delete: FsFn,
    set_mount_point: MountPointFn,
    remove_mount_point: FsFn,
    start_dispatcher: StartFn,
    stop_dispatcher: FsFn,
    add_dir_info: AddDirInfoFn,
}

mod sys {
    use std::ffi::c_void;

    pub const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    pub const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    pub const SDDL_REVISION_1: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        pub fn LocalFree(memory: *mut c_void) -> *mut c_void;
        pub fn SetConsoleCtrlHandler(handler: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn RegGetValueW(
            key: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
        pub fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
    }
}

fn wide_z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(target_arch = "x86_64")]
const DLL: &str = "winfsp-x64.dll";
#[cfg(target_arch = "aarch64")]
const DLL: &str = "winfsp-a64.dll";
#[cfg(target_arch = "x86")]
const DLL: &str = "winfsp-x86.dll";

static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn load() -> Result<Api, String> {
    // SAFETY: plain Win32 calls with NUL-terminated wide strings and buffers of the sizes
    // given; the symbols are cast to the signatures winfsp.h declares for them.
    unsafe {
        let mut module = sys::LoadLibraryW(wide_z(DLL).as_ptr());
        if module.is_null() {
            let mut buf = [0u16; 260];
            let mut size = std::mem::size_of_val(&buf) as u32;
            let status = sys::RegGetValueW(
                sys::HKEY_LOCAL_MACHINE,
                wide_z("Software\\WOW6432Node\\WinFsp").as_ptr(),
                wide_z("InstallDir").as_ptr(),
                sys::RRF_RT_REG_SZ,
                ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            );
            if status != 0 {
                return Err("WinFsp is not installed (https://winfsp.dev/rel/)".into());
            }
            let dir = String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]);
            let path = format!("{}bin\\{DLL}", dir);
            module = sys::LoadLibraryW(wide_z(&path).as_ptr());
            if module.is_null() {
                return Err(format!("cannot load {path}"));
            }
        }
        let symbol = |name: &str| -> Result<*mut c_void, String> {
            let c_name: Vec<u8> = name.bytes().chain([0]).collect();
            let address = sys::GetProcAddress(module, c_name.as_ptr());
            if address.is_null() {
                Err(format!("{DLL} has no {name}; WinFsp 2.0 or later is needed"))
            } else {
                Ok(address)
            }
        };
        Ok(Api {
            create: std::mem::transmute::<*mut c_void, CreateFn>(symbol("FspFileSystemCreate")?),
            delete: std::mem::transmute::<*mut c_void, FsFn>(symbol("FspFileSystemDelete")?),
            set_mount_point: std::mem::transmute::<*mut c_void, MountPointFn>(symbol("FspFileSystemSetMountPoint")?),
            remove_mount_point: std::mem::transmute::<*mut c_void, FsFn>(symbol("FspFileSystemRemoveMountPoint")?),
            start_dispatcher: std::mem::transmute::<*mut c_void, StartFn>(symbol("FspFileSystemStartDispatcher")?),
            stop_dispatcher: std::mem::transmute::<*mut c_void, FsFn>(symbol("FspFileSystemStopDispatcher")?),
            add_dir_info: std::mem::transmute::<*mut c_void, AddDirInfoFn>(symbol("FspFileSystemAddDirInfo")?),
        })
    }
}

fn api() -> Result<&'static Api, String> {
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// Whether WinFsp loads, for `--diagnose`: where it is installed, or why not.
pub fn check() -> Result<String, String> {
    api()?;
    let mut buf = [0u16; 260];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: NUL-terminated names and a buffer of the size given.
    let status = unsafe {
        sys::RegGetValueW(
            sys::HKEY_LOCAL_MACHINE,
            wide_z("Software\\WOW6432Node\\WinFsp").as_ptr(),
            wide_z("InstallDir").as_ptr(),
            sys::RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    Ok(if status == 0 {
        format!("{DLL} loads, from {}", String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
    } else {
        format!("{DLL} loads")
    })
}

/// What the callbacks reach through `UserContext`.
struct Context {
    volume: Arc<Volume>,
    /// A self-relative security descriptor: everyone may read and execute.
    security: Vec<u8>,
}

const SDDL: &str = "O:BAG:BAD:P(A;;FRFX;;;WD)";

fn security_descriptor() -> Result<Vec<u8>, String> {
    let mut descriptor = ptr::null_mut();
    let mut size = 0u32;
    // SAFETY: the out-pointers are valid; the descriptor is copied, then freed with
    // LocalFree as the API requires.
    unsafe {
        if sys::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_z(SDDL).as_ptr(),
            sys::SDDL_REVISION_1,
            &mut descriptor,
            &mut size,
        ) == 0
        {
            return Err(format!("cannot build a security descriptor: {}", std::io::Error::last_os_error()));
        }
        let bytes = std::slice::from_raw_parts(descriptor.cast::<u8>(), size as usize).to_vec();
        sys::LocalFree(descriptor);
        Ok(bytes)
    }
}

/// # Safety
/// `fs` is a file system this module created, whose `UserContext` is a live `Context`.
unsafe fn context<'a>(fs: Fs) -> &'a Context {
    unsafe { &*((*fs).user_context as *const Context) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe fn wide_arg<'a>(name: Pwstr) -> Option<&'a [u16]> {
    if name.is_null() {
        return None;
    }
    let mut len = 0;
    unsafe {
        while *name.add(len) != 0 {
            len += 1;
        }
        Some(std::slice::from_raw_parts(name, len))
    }
}

fn fill(target: *mut FspFileInfo, info: &FileInfo) {
    if target.is_null() {
        return;
    }
    // SAFETY: WinFsp passes a writable FSP_FSCTL_FILE_INFO.
    unsafe {
        *target = FspFileInfo {
            file_attributes: info.attributes,
            reparse_tag: 0,
            allocation_size: info.allocation_size,
            file_size: info.file_size,
            creation_time: info.creation_time,
            last_access_time: info.last_access_time,
            last_write_time: info.last_write_time,
            change_time: info.change_time,
            index_number: info.index_number,
            hard_links: 0,
            ea_size: 0,
        };
    }
}

/// The security descriptor answer shared by GetSecurityByName and GetSecurity.
///
/// # Safety
/// `size` is null or points to the buffer size; `out` holds at least that many bytes.
unsafe fn give_security(security: &[u8], out: Psd, size: *mut usize) -> NtStatus {
    if size.is_null() {
        return STATUS_SUCCESS;
    }
    unsafe {
        let room = *size;
        *size = security.len();
        if room < security.len() {
            return STATUS_BUFFER_OVERFLOW;
        }
        if !out.is_null() {
            ptr::copy_nonoverlapping(security.as_ptr(), out.cast::<u8>(), security.len());
        }
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn get_volume_info(fs: Fs, info: *mut VolumeInfo) -> NtStatus {
    let volume = unsafe { &context(fs).volume };
    let space = volume.space();
    let label = volume.label();
    let mut volume_label = [0u16; 32];
    volume_label[..label.len()].copy_from_slice(&label);
    unsafe {
        *info = VolumeInfo {
            total_size: space.total,
            free_size: space.avail,
            volume_label_length: (label.len() * 2) as u16,
            volume_label,
        };
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn get_security_by_name(fs: Fs, name: Pwstr, attributes: *mut u32, out: Psd, size: *mut usize) -> NtStatus {
    let context = unsafe { context(fs) };
    let Some(name) = (unsafe { wide_arg(name) }) else { return STATUS_INVALID_PARAMETER };
    let info = match context.volume.stat(name) {
        Ok(info) => info,
        Err(status) => return status,
    };
    if !attributes.is_null() {
        unsafe { *attributes = info.attributes };
    }
    unsafe { give_security(&context.security, out, size) }
}

unsafe extern "C" fn open(
    fs: Fs,
    name: Pwstr,
    create_options: u32,
    _granted_access: u32,
    file_context: *mut *mut c_void,
    info: *mut FspFileInfo,
) -> NtStatus {
    let volume = unsafe { &context(fs).volume };
    let Some(name) = (unsafe { wide_arg(name) }) else { return STATUS_INVALID_PARAMETER };
    match volume.open(name, create_options) {
        Ok(file) => {
            fill(info, &volume.file_info(&file));
            unsafe { *file_context = Box::into_raw(Box::new(file)).cast() };
            STATUS_SUCCESS
        }
        Err(status) => status,
    }
}

/// # Safety
/// `file` is a context `open` returned and `close` has not yet freed.
unsafe fn file<'a>(file: *mut c_void) -> &'a OpenFile {
    unsafe { &*(file as *const OpenFile) }
}

unsafe extern "C" fn cleanup(_fs: Fs, _file: *mut c_void, _name: Pwstr, _flags: u32) {}

unsafe extern "C" fn close(fs: Fs, file: *mut c_void) {
    let volume = unsafe { &context(fs).volume };
    let file = unsafe { Box::from_raw(file as *mut OpenFile) };
    volume.close(*file);
}

unsafe extern "C" fn read(
    fs: Fs,
    handle: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    done: *mut u32,
) -> NtStatus {
    let volume = unsafe { &context(fs).volume };
    let buf = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), length as usize) };
    match volume.read(unsafe { file(handle) }, offset, buf) {
        Ok(n) => {
            unsafe { *done = n as u32 };
            STATUS_SUCCESS
        }
        Err(status) => status,
    }
}

unsafe extern "C" fn flush(fs: Fs, handle: *mut c_void, info: *mut FspFileInfo) -> NtStatus {
    if !handle.is_null() {
        let volume = unsafe { &context(fs).volume };
        fill(info, &volume.file_info(unsafe { file(handle) }));
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn get_file_info(fs: Fs, handle: *mut c_void, info: *mut FspFileInfo) -> NtStatus {
    let volume = unsafe { &context(fs).volume };
    fill(info, &volume.file_info(unsafe { file(handle) }));
    STATUS_SUCCESS
}

unsafe extern "C" fn get_security(fs: Fs, _handle: *mut c_void, out: Psd, size: *mut usize) -> NtStatus {
    unsafe { give_security(&context(fs).security, out, size) }
}

unsafe extern "C" fn read_directory(
    fs: Fs,
    handle: *mut c_void,
    _pattern: Pwstr,
    marker: Pwstr,
    buffer: *mut c_void,
    length: u32,
    done: *mut u32,
) -> NtStatus {
    let Ok(api) = api() else { return STATUS_UNEXPECTED_IO_ERROR };
    let volume = unsafe { &context(fs).volume };
    let marker = unsafe { wide_arg(marker) };
    let entries = match volume.read_dir(unsafe { file(handle) }, marker) {
        Ok(entries) => entries,
        Err(status) => return status,
    };
    // One buffer, 8-byte aligned, big enough for the header and the longest name.
    let longest = entries.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let header = std::mem::size_of::<DirInfo>();
    let mut storage = vec![0u64; (header + longest * 2).div_ceil(8)];
    let base = storage.as_mut_ptr().cast::<u8>();
    for (name, info) in &entries {
        let mut fsp_info = FspFileInfo::default();
        fill(&mut fsp_info, info);
        // SAFETY: `storage` holds the header plus `name`, and is aligned for DirInfo.
        unsafe {
            let dir_info = base.cast::<DirInfo>();
            dir_info.write(DirInfo {
                size: (header + name.len() * 2) as u16,
                file_info: fsp_info,
                next_offset_or_padding: [0; 24],
            });
            ptr::copy_nonoverlapping(name.as_ptr(), base.add(header).cast::<u16>(), name.len());
            if (api.add_dir_info)(dir_info, buffer, length, done) == 0 {
                return STATUS_SUCCESS;
            }
        }
    }
    // Everything fit: mark the end of the listing.
    unsafe { (api.add_dir_info)(ptr::null_mut(), buffer, length, done) };
    STATUS_SUCCESS
}

// Everything that would change the volume.
unsafe extern "C" fn set_volume_label(_: Fs, _: Pwstr, _: *mut VolumeInfo) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn create(
    _: Fs,
    _: Pwstr,
    _: u32,
    _: u32,
    _: u32,
    _: Psd,
    _: u64,
    _: *mut *mut c_void,
    _: *mut FspFileInfo,
) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn overwrite(_: Fs, _: *mut c_void, _: u32, _: Boolean, _: u64, _: *mut FspFileInfo) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn write(
    _: Fs,
    _: *mut c_void,
    _: *mut c_void,
    _: u64,
    _: u32,
    _: Boolean,
    _: Boolean,
    _: *mut u32,
    _: *mut FspFileInfo,
) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn set_basic_info(
    _: Fs,
    _: *mut c_void,
    _: u32,
    _: u64,
    _: u64,
    _: u64,
    _: u64,
    _: *mut FspFileInfo,
) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn set_file_size(_: Fs, _: *mut c_void, _: u64, _: Boolean, _: *mut FspFileInfo) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn can_delete(_: Fs, _: *mut c_void, _: Pwstr) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn rename(_: Fs, _: *mut c_void, _: Pwstr, _: Pwstr, _: Boolean) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn set_security(_: Fs, _: *mut c_void, _: u32, _: Psd) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}
unsafe extern "C" fn set_delete(_: Fs, _: *mut c_void, _: Pwstr, _: Boolean) -> NtStatus {
    STATUS_MEDIA_WRITE_PROTECTED
}

static INTERFACE: Interface = Interface {
    get_volume_info: Some(get_volume_info),
    set_volume_label: Some(set_volume_label),
    get_security_by_name: Some(get_security_by_name),
    create: Some(create),
    open: Some(open),
    overwrite: Some(overwrite),
    cleanup: Some(cleanup),
    close: Some(close),
    read: Some(read),
    write: Some(write),
    flush: Some(flush),
    get_file_info: Some(get_file_info),
    set_basic_info: Some(set_basic_info),
    set_file_size: Some(set_file_size),
    can_delete: Some(can_delete),
    rename: Some(rename),
    get_security: Some(get_security),
    set_security: Some(set_security),
    read_directory: Some(read_directory),
    resolve_reparse_points: None,
    get_reparse_point: None,
    set_reparse_point: None,
    delete_reparse_point: None,
    get_stream_info: None,
    get_dir_info_by_name: None,
    control: None,
    set_delete: Some(set_delete),
    create_ex: None,
    overwrite_ex: None,
    get_ea: None,
    set_ea: None,
    obsolete0: None,
    dispatcher_stopped: None,
    reserved: [None; 31],
};

/// How to present the volume.
pub struct MountOptions {
    /// A drive letter (`R:`), an empty directory, or `None` for the next free letter.
    pub mount_point: Option<String>,
    /// The UNC prefix (`\xs\roms`) that makes it a network drive in Explorer, as
    /// `\\xs\roms`; `None` for a local disk device.
    pub prefix: Option<String>,
    /// Seconds the kernel may cache metadata before asking again.
    pub metadata_seconds: u32,
}

/// A mounted volume. Dropping it unmounts.
pub struct Mounted {
    fs: Fs,
    context: *mut Context,
}

impl Mounted {
    pub fn mount(volume: Arc<Volume>, options: &MountOptions) -> Result<Mounted, String> {
        let api = api()?;
        let security = security_descriptor()?;
        let mut params: VolumeParams = unsafe { std::mem::zeroed() };
        params.version = std::mem::size_of::<VolumeParams>() as u16;
        params.sector_size = 512;
        params.sectors_per_allocation_unit = (CLUSTER / 512) as u16;
        params.max_component_length = 255;
        params.volume_creation_time = crate::info::filetime(volume.tree().node(crate::tree::ROOT).attrs.mtime);
        params.volume_serial_number =
            volume.label().iter().fold(0x7853_0000u32, |hash, &unit| hash.rotate_left(5) ^ u32::from(unit));
        let millis = options.metadata_seconds.saturating_mul(1000);
        params.file_info_timeout = millis;
        params.flags = CASE_PRESERVED_NAMES
            | UNICODE_ON_DISK
            | PERSISTENT_ACLS
            | READ_ONLY_VOLUME
            | POST_CLEANUP_WHEN_MODIFIED_ONLY
            | UM_FILE_CONTEXT_IS_USER_CONTEXT2;
        params.flags_v1 = VOLUME_INFO_TIMEOUT_VALID | DIR_INFO_TIMEOUT_VALID;
        // Free space changes; the tree does not.
        params.volume_info_timeout = 5000;
        params.dir_info_timeout = millis;
        let name: Vec<u16> = "xs".encode_utf16().collect();
        params.file_system_name[..name.len()].copy_from_slice(&name);
        let device = match &options.prefix {
            Some(prefix) => {
                let prefix: Vec<u16> = prefix.encode_utf16().collect();
                if prefix.len() >= params.prefix.len() {
                    return Err("the UNC prefix is too long".into());
                }
                params.prefix[..prefix.len()].copy_from_slice(&prefix);
                "WinFsp.Net"
            }
            None => "WinFsp.Disk",
        };
        let context = Box::into_raw(Box::new(Context { volume, security }));
        let mut fs: Fs = ptr::null_mut();
        // SAFETY: the parameters and interface outlive the call (the interface is static);
        // on success `fs` is a live file system whose UserContext we set before any
        // dispatcher thread runs.
        unsafe {
            let status = (api.create)(wide_z(device).as_mut_ptr(), &params, &INTERFACE, &mut fs);
            if status != STATUS_SUCCESS {
                drop(Box::from_raw(context));
                return Err(format!("WinFsp could not create the file system (NTSTATUS {status:#010x})"));
            }
            (*fs).user_context = context.cast();
            let mounted = Mounted { fs, context };
            let mut point = options.mount_point.as_deref().map(wide_z);
            let status = (api.set_mount_point)(fs, point.as_mut().map_or(ptr::null_mut(), |p| p.as_mut_ptr()));
            if status != STATUS_SUCCESS {
                return Err(format!(
                    "cannot mount at {} (NTSTATUS {status:#010x})",
                    options.mount_point.as_deref().unwrap_or("a free drive letter")
                ));
            }
            let status = (api.start_dispatcher)(fs, 0);
            if status != STATUS_SUCCESS {
                return Err(format!("WinFsp could not start its dispatcher (NTSTATUS {status:#010x})"));
            }
            Ok(mounted)
        }
    }
}

// SAFETY: a WinFsp file system is not tied to the thread that made it: its dispatcher
// runs on threads of its own, and stopping and deleting it may happen on any thread. The
// context it points to holds only an `Arc<Volume>` and a security descriptor that are
// never changed.
unsafe impl Send for Mounted {}

/// Mounts with WinFsp: at the drive the settings give, or the first free letter from Z:
/// down; as a network drive `\\xs\NAME` unless the settings ask for a disk.
pub fn mounter() -> crate::app::Mounter {
    Arc::new(|volume: &Arc<Volume>, spec: &crate::settings::MountSpec| {
        let point = match &spec.drive {
            Some(drive) => drive.clone(),
            None => crate::win::free_drive_letter().ok_or("no drive letter is free")?,
        };
        let name: String =
            spec.name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
        let options = MountOptions {
            mount_point: Some(point.clone()),
            prefix: (!spec.disk).then(|| format!("\\xs\\{name}")),
            metadata_seconds: spec.cache_seconds,
        };
        let mounted = Mounted::mount(volume.clone(), &options)?;
        Ok((Box::new(mounted) as Box<dyn Send>, point))
    })
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            // SAFETY: `fs` was created by `mount`; stopping the dispatcher first means no
            // callback runs once the context is freed.
            unsafe {
                (api.stop_dispatcher)(self.fs);
                (api.remove_mount_point)(self.fs);
                (api.delete)(self.fs);
                drop(Box::from_raw(self.context));
            }
        }
    }
}

static STOP: OnceLock<std::sync::mpsc::SyncSender<()>> = OnceLock::new();

unsafe extern "system" fn on_console_event(_event: u32) -> i32 {
    if let Some(stop) = STOP.get() {
        let _ = stop.try_send(());
    }
    1
}

/// Block until Ctrl+C, Ctrl+Break, or the console closing.
pub fn wait_for_stop() {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let _ = STOP.set(sender);
    // SAFETY: the handler only sends on a channel.
    unsafe { sys::SetConsoleCtrlHandler(Some(on_console_event), 1) };
    let _ = receiver.recv();
}
