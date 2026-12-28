//! The parts of the WinFsp API that the drive uses, following `winfsp.h` and
//! `fsctl.h`. The DLL is loaded at run time from the installed WinFsp.

use std::ffi::c_void;
use std::mem::{offset_of, transmute};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, NTSTATUS};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY, RegGetValueW,
};
use windows_sys::core::{PCWSTR, PWSTR};

pub const CASE_PRESERVED_NAMES: u32 = 1 << 1;
pub const UNICODE_ON_DISK: u32 = 1 << 2;
pub const PERSISTENT_ACLS: u32 = 1 << 3;
pub const READ_ONLY_VOLUME: u32 = 1 << 9;
/// Nothing of a file stays in memory once no program has it open. Otherwise
/// Windows may take minutes to tell that a file is closed.
#[cfg(feature = "writing")]
pub const FLUSH_AND_PURGE_ON_CLEANUP: u32 = 1 << 14;
/// The file context belongs to one open handle.
pub const CONTEXT_PER_HANDLE: u32 = 1 << 16;

#[repr(C)]
pub struct VolumeParams {
    pub version: u16,
    pub sector_size: u16,
    pub sectors_per_allocation_unit: u16,
    pub max_component_length: u16,
    pub volume_creation_time: u64,
    pub volume_serial_number: u32,
    pub transact_timeout: u32,
    pub irp_timeout: u32,
    pub irp_capacity: u32,
    pub file_info_timeout: u32,
    pub flags: u32,
    pub prefix: [u16; 192],
    pub file_system_name: [u16; 16],
    pub more_flags: u32,
    pub more_timeouts: [u32; 5],
    pub fsext_control_code: u32,
    pub reserved32: u32,
    pub reserved64: [u64; 2],
}
const _: () = assert!(size_of::<VolumeParams>() == 504 && offset_of!(VolumeParams, more_flags) == 456);

#[repr(C)]
pub struct VolumeInfo {
    pub total_size: u64,
    pub free_size: u64,
    /// In bytes.
    pub label_length: u16,
    pub label: [u16; 32],
}
const _: () = assert!(size_of::<VolumeInfo>() == 88);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FileInfo {
    pub attributes: u32,
    pub reparse_tag: u32,
    pub allocation_size: u64,
    pub file_size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    pub index_number: u64,
    pub hard_links: u32,
    pub ea_size: u32,
}
const _: () = assert!(size_of::<FileInfo>() == 72);

/// Followed by the name in WinFsp's structure; here with room for the longest.
#[repr(C)]
pub struct DirInfo {
    /// Size in bytes of the header and the name.
    pub size: u16,
    pub file_info: FileInfo,
    pub padding: [u64; 3],
    pub name: [u16; 256],
}
pub const DIR_INFO_HEADER: usize = 104;
const _: () = assert!(offset_of!(DirInfo, name) == DIR_INFO_HEADER);

/// The first fields of `FSP_FILE_SYSTEM`; only WinFsp creates these.
#[repr(C)]
pub struct FileSystem {
    version: u16,
    pub user_context: *mut c_void,
}

type Ctx = *mut c_void;
type Unused = Option<unsafe extern "C" fn() -> NTSTATUS>;

#[repr(C)]
pub struct Interface {
    pub get_volume_info: unsafe extern "C" fn(*mut FileSystem, *mut VolumeInfo) -> NTSTATUS,
    pub set_volume_label: Unused,
    pub get_security_by_name:
        unsafe extern "C" fn(*mut FileSystem, PCWSTR, *mut u32, *mut c_void, *mut usize) -> NTSTATUS,
    pub create: unsafe extern "C" fn(
        *mut FileSystem,
        PCWSTR,
        u32,
        u32,
        u32,
        *mut c_void,
        u64,
        *mut Ctx,
        *mut FileInfo,
    ) -> NTSTATUS,
    pub open: unsafe extern "C" fn(*mut FileSystem, PCWSTR, u32, u32, *mut Ctx, *mut FileInfo) -> NTSTATUS,
    pub overwrite: unsafe extern "C" fn(*mut FileSystem, Ctx, u32, u8, u64, *mut FileInfo) -> NTSTATUS,
    pub cleanup: Option<unsafe extern "C" fn(*mut FileSystem, Ctx, PCWSTR, u32)>,
    pub close: unsafe extern "C" fn(*mut FileSystem, Ctx),
    pub read: unsafe extern "C" fn(*mut FileSystem, Ctx, *mut c_void, u64, u32, *mut u32) -> NTSTATUS,
    #[allow(clippy::type_complexity)] // That is how WinFsp has it.
    pub write: Option<
        unsafe extern "C" fn(
            *mut FileSystem,
            Ctx,
            *const c_void,
            u64,
            u32,
            u8,
            u8,
            *mut u32,
            *mut FileInfo,
        ) -> NTSTATUS,
    >,
    pub flush: Option<unsafe extern "C" fn(*mut FileSystem, Ctx, *mut FileInfo) -> NTSTATUS>,
    pub get_file_info: unsafe extern "C" fn(*mut FileSystem, Ctx, *mut FileInfo) -> NTSTATUS,
    #[allow(clippy::type_complexity)]
    pub set_basic_info: Option<
        unsafe extern "C" fn(*mut FileSystem, Ctx, u32, u64, u64, u64, u64, *mut FileInfo) -> NTSTATUS,
    >,
    pub set_file_size: Option<unsafe extern "C" fn(*mut FileSystem, Ctx, u64, u8, *mut FileInfo) -> NTSTATUS>,
    pub can_delete: Option<unsafe extern "C" fn(*mut FileSystem, Ctx, PCWSTR) -> NTSTATUS>,
    pub rename: Option<unsafe extern "C" fn(*mut FileSystem, Ctx, PCWSTR, PCWSTR, u8) -> NTSTATUS>,
    pub get_security: unsafe extern "C" fn(*mut FileSystem, Ctx, *mut c_void, *mut usize) -> NTSTATUS,
    pub set_security: Unused,
    pub read_directory:
        unsafe extern "C" fn(*mut FileSystem, Ctx, PCWSTR, PCWSTR, *mut c_void, u32, *mut u32) -> NTSTATUS,
    pub rest: [Unused; 45],
}
const _: () = assert!(size_of::<Interface>() == 64 * size_of::<usize>());

/// Entry points of the WinFsp DLL, which stays loaded for good.
#[derive(Clone, Copy)]
pub struct Api {
    pub create:
        unsafe extern "C" fn(PCWSTR, *const VolumeParams, *const Interface, *mut *mut FileSystem) -> NTSTATUS,
    pub delete: unsafe extern "C" fn(*mut FileSystem),
    pub set_mount_point: unsafe extern "C" fn(*mut FileSystem, PCWSTR) -> NTSTATUS,
    pub mount_point: unsafe extern "C" fn(*mut FileSystem) -> PWSTR,
    pub start_dispatcher: unsafe extern "C" fn(*mut FileSystem, u32) -> NTSTATUS,
    pub stop_dispatcher: unsafe extern "C" fn(*mut FileSystem),
    pub add_dir_info: unsafe extern "C" fn(*const DirInfo, *mut c_void, u32, *mut u32) -> u8,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// # Safety
/// `s` must be null or point to a terminated string.
pub unsafe fn from_wide(s: PCWSTR) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let mut len = 0;
    while unsafe { *s.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16(unsafe { std::slice::from_raw_parts(s, len) }).ok()
}

const DLL: &str = if cfg!(target_arch = "aarch64") { "winfsp-a64.dll" } else { "winfsp-x64.dll" };

#[allow(clippy::missing_transmute_annotations)] // The fields give the types.
/// Loads WinFsp, or returns `None` if it is not installed.
pub fn load() -> Option<Api> {
    let mut dir = [0u16; 260];
    let mut size = size_of_val(&dir) as u32;
    let (key, value) = (wide("Software\\WinFsp"), wide("InstallDir"));
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY,
            null_mut(),
            dir.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    // Only the installed copy: a search by name could find a planted DLL.
    let path = wide(&format!("{}bin\\{DLL}", unsafe { from_wide(dir.as_ptr()) }?));
    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
    let module = unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), flags) };
    if module.is_null() {
        return None;
    }
    let get = |name: &std::ffi::CStr| unsafe { GetProcAddress(module, name.as_ptr().cast()) };
    // SAFETY: the types above repeat the declarations in `winfsp.h`.
    unsafe {
        Some(Api {
            create: transmute(get(c"FspFileSystemCreate")?),
            delete: transmute(get(c"FspFileSystemDelete")?),
            set_mount_point: transmute(get(c"FspFileSystemSetMountPoint")?),
            mount_point: transmute(get(c"FspFileSystemMountPointF")?),
            start_dispatcher: transmute(get(c"FspFileSystemStartDispatcher")?),
            stop_dispatcher: transmute(get(c"FspFileSystemStopDispatcher")?),
            add_dir_info: transmute(get(c"FspFileSystemAddDirInfo")?),
        })
    }
}
