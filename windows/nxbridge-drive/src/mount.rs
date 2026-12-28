use std::ffi::c_void;
use std::fmt;
use std::io;
use std::ptr::{null_mut, slice_from_raw_parts_mut};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

#[cfg(feature = "writing")]
use nxbridge_core::Store;
use nxbridge_core::{Entry, Meta, Remote, RemoteError};
use windows_sys::Win32::Foundation::{
    NTSTATUS, STATUS_BUFFER_OVERFLOW, STATUS_CONNECTION_DISCONNECTED, STATUS_CRC_ERROR,
    STATUS_DIRECTORY_NOT_EMPTY, STATUS_DISK_FULL, STATUS_END_OF_FILE, STATUS_FILE_INVALID,
    STATUS_IO_DEVICE_ERROR, STATUS_MEDIA_WRITE_PROTECTED, STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SUCCESS,
};
use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW};
use windows_sys::core::PCWSTR;

use crate::security;
use crate::tree::{LookupError, Node, Open, Tree};
use crate::winfsp::{self, Api, DIR_INFO_HEADER, DirInfo, FileInfo, FileSystem, Interface, VolumeInfo, wide};
#[cfg(feature = "writing")]
use crate::writing::{Drafts, Writing};

const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const ATTRIBUTE_NORMAL: u32 = 0x80;
const SECTOR: u16 = 4096;

#[cfg(feature = "writing")]
mod changes;

#[derive(Clone, Debug)]
pub struct MountOptions {
    /// The drive gets this letter or none at all.
    pub letter: Option<char>,
    /// Without `letter`, the drive gets this one if it is free, or else another.
    pub preferred: Option<char>,
    /// Name of the drive, at most 32 characters.
    pub label: String,
    /// Consecutive failures tolerated in one request to the console.
    pub max_retries: u32,
    /// How long changes made on the console may go unnoticed.
    pub refresh: Duration,
}

impl Default for MountOptions {
    fn default() -> Self {
        Self {
            letter: None,
            preferred: None,
            label: "NX Bridge".into(),
            max_retries: 2,
            refresh: Duration::from_secs(2),
        }
    }
}

#[derive(Debug)]
pub enum MountError {
    /// WinFsp is not installed.
    NotInstalled,
    /// The drive letter is taken or not a letter.
    LetterUnavailable,
    /// WinFsp refused with this `NTSTATUS`.
    Refused(i32),
    Local(io::Error),
}

impl fmt::Display for MountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("WinFsp is not installed"),
            Self::LetterUnavailable => f.write_str("the drive letter is not available"),
            Self::Refused(status) => write!(f, "the drive could not be created (status {status:#010x})"),
            Self::Local(e) => write!(f, "the drive could not be created: {e}"),
        }
    }
}

impl std::error::Error for MountError {}

/// Held while a drive letter is chosen and assigned.
static LETTERS: Mutex<()> = Mutex::new(());

/// First those that remind of the console. A to C have a meaning of their own,
/// and those after them often go to whatever is plugged in next.
const LETTER_ORDER: &str = "NXSOPQRTUVWYZMLKJIHGFED";

fn is_letter_free(letter: char) -> bool {
    let mut device = [0u16; 260];
    letter.is_ascii_alphabetic()
        && unsafe { GetLogicalDrives() } & (1 << (letter.to_ascii_uppercase() as u8 - b'A')) == 0
        // Also knows letters that are only in use for a part of the system.
        && unsafe {
            QueryDosDeviceW(wide(&format!("{letter}:")).as_ptr(), device.as_mut_ptr(), device.len() as u32)
        } == 0
}

fn choose_letter(options: &MountOptions, is_free: impl Fn(char) -> bool) -> Option<char> {
    match options.letter {
        Some(letter) => Some(letter).filter(|c| is_free(*c)),
        None => options.preferred.into_iter().chain(LETTER_ORDER.chars()).find(|c| is_free(*c)),
    }
}

/// Whether `drive`, such as `X:`, stands for exactly one device.
fn is_only_owner(drive: &str) -> bool {
    let mut devices = [0u16; 2048];
    let len = unsafe { QueryDosDeviceW(wide(drive).as_ptr(), devices.as_mut_ptr(), devices.len() as u32) };
    // A list of terminated strings with a terminator of its own.
    devices[..len as usize].iter().filter(|c| **c == 0).count() == 2
}

struct Shared<R> {
    tree: Mutex<Tree<R>>,
    #[cfg(feature = "writing")]
    drafts: Option<Drafts>,
    security: Vec<u8>,
    label: Vec<u16>,
    api: Api,
}

impl<R: Remote> Shared<R> {
    /// Lists a folder given its path on the console.
    fn entries(&self, path: &str) -> Result<Arc<[Entry]>, RemoteError> {
        let entries = self.tree().entries(path)?;
        #[cfg(feature = "writing")]
        if let Some(drafts) = &self.drafts {
            let mut all = entries.to_vec();
            drafts.add_to(path, &mut all);
            return Ok(all.into());
        }
        Ok(entries)
    }
}

impl<R> Shared<R> {
    fn tree(&self) -> MutexGuard<'_, Tree<R>> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One open file or folder.
struct Handle {
    open: Open,
    /// Taken when reading of the folder starts, so that its parts agree.
    entries: Mutex<Option<Arc<[Entry]>>>,
    #[cfg(feature = "writing")]
    has_written: std::sync::atomic::AtomicBool,
}

impl Handle {
    fn leak(open: Open) -> *mut c_void {
        Box::into_raw(Box::new(Self {
            open,
            entries: Mutex::new(None),
            #[cfg(feature = "writing")]
            has_written: false.into(),
        }))
        .cast()
    }

    fn node(&self) -> Node {
        self.open.node()
    }
}

/// A mounted drive. Dropping it removes the drive.
pub struct Drive {
    fs: *mut FileSystem,
    api: Api,
    // Used by WinFsp until `fs` is deleted.
    _interface: Box<Interface>,
    _shared: Box<dyn std::any::Any + Send>,
}

// SAFETY: WinFsp's functions may be called from any thread.
unsafe impl Send for Drive {}

impl Drive {
    pub fn mount<R: Remote + Send + 'static>(remote: R, options: MountOptions) -> Result<Self, MountError> {
        let api = winfsp::load().ok_or(MountError::NotInstalled)?;
        let shared = Box::new(Shared {
            tree: Mutex::new(Tree::new(remote, options.max_retries, options.refresh)),
            #[cfg(feature = "writing")]
            drafts: None,
            security: security::only_own(security::READ).map_err(MountError::Local)?,
            label: options.label.encode_utf16().take(32).collect(),
            api,
        });
        Self::start(api, shared, read_only::<R>(), winfsp::READ_ONLY_VOLUME, &options)
    }

    /// Like [`mount`](Self::mount), but programs can also change files.
    #[cfg(feature = "writing")]
    pub fn mount_writable<R: Store + Send + 'static>(
        remote: R,
        options: MountOptions,
        writing: Writing,
    ) -> Result<Self, MountError> {
        let api = winfsp::load().ok_or(MountError::NotInstalled)?;
        let shared = Box::new(Shared {
            tree: Mutex::new(Tree::new(remote, options.max_retries, options.refresh)),
            drafts: Some(Drafts::new(writing)),
            security: security::only_own(security::CHANGE).map_err(MountError::Local)?,
            label: options.label.encode_utf16().take(32).collect(),
            api,
        });
        Self::start(api, shared, changes::interface::<R>(), winfsp::FLUSH_AND_PURGE_ON_CLEANUP, &options)
    }

    fn start<R: Send + 'static>(
        api: Api,
        shared: Box<Shared<R>>,
        interface: Interface,
        flags: u32,
        options: &MountOptions,
    ) -> Result<Self, MountError> {
        let interface = Box::new(interface);

        // SAFETY: all fields are integers.
        let mut params: winfsp::VolumeParams = unsafe { std::mem::zeroed() };
        params.version = size_of_val(&params) as u16;
        params.sector_size = SECTOR;
        params.sectors_per_allocation_unit = 1;
        params.max_component_length = 255;
        if flags & winfsp::READ_ONLY_VOLUME == 0 {
            // Storing a large file can take long. WinFsp does not wait longer than that.
            params.irp_timeout = 600_000;
        }
        params.file_info_timeout = options.refresh.as_millis().min(60_000) as u32;
        params.flags = winfsp::CASE_PRESERVED_NAMES
            | winfsp::UNICODE_ON_DISK
            | winfsp::PERSISTENT_ACLS
            | flags
            | winfsp::CONTEXT_PER_HANDLE;
        for (to, from) in params.file_system_name.iter_mut().zip("NXBridge".encode_utf16()) {
            *to = from;
        }

        let check = |status| if status < 0 { Err(MountError::Refused(status)) } else { Ok(()) };
        let device = wide("WinFsp.Disk");
        let mut fs = null_mut();
        unsafe {
            check((api.create)(device.as_ptr(), &params, &*interface, &mut fs))?;
            (*fs).user_context = (&raw const *shared).cast_mut().cast();
            // From here on, dropping cleans up.
            let drive = Self { fs, api, _interface: interface, _shared: shared };
            {
                // WinFsp would put a second drive on top of one that already
                // has the letter, and programs would then read the wrong one.
                let _guard = LETTERS.lock().unwrap_or_else(PoisonError::into_inner);
                let letter = choose_letter(options, is_letter_free).ok_or(MountError::LetterUnavailable)?;
                check((api.set_mount_point)(fs, wide(&format!("{letter}:")).as_ptr()))?;
                // Another program may have taken it in the same moment.
                if !is_only_owner(&drive.mount_point()) {
                    return Err(MountError::LetterUnavailable);
                }
            }
            check((api.start_dispatcher)(fs, 0))?;
            Ok(drive)
        }
    }

    /// Where the drive is, such as `X:`.
    pub fn mount_point(&self) -> String {
        unsafe { winfsp::from_wide((self.api.mount_point)(self.fs)) }.unwrap_or_default()
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        unsafe {
            // Does nothing if the dispatcher was not started.
            (self.api.stop_dispatcher)(self.fs);
            (self.api.delete)(self.fs);
        }
    }
}

fn read_only<R: Remote>() -> Interface {
    Interface {
        get_volume_info: get_volume_info::<R>,
        set_volume_label: None,
        get_security_by_name: get_security_by_name::<R>,
        create,
        open: open::<R>,
        overwrite,
        cleanup: None,
        close,
        read: read::<R>,
        write: None,
        flush: None,
        get_file_info,
        set_basic_info: None,
        set_file_size: None,
        can_delete: None,
        rename: None,
        get_security: get_security::<R>,
        set_security: None,
        read_directory: read_directory::<R>,
        rest: [None; 45],
    }
}

fn status_of(e: &RemoteError) -> NTSTATUS {
    match e {
        RemoteError::Disconnected => STATUS_CONNECTION_DISCONNECTED,
        RemoteError::Corrupt => STATUS_CRC_ERROR,
        RemoteError::Changed => STATUS_FILE_INVALID,
        RemoteError::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        RemoteError::AlreadyExists => STATUS_OBJECT_NAME_COLLISION,
        RemoteError::NoSpace => STATUS_DISK_FULL,
        RemoteError::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
        RemoteError::Failed(_)
        | RemoteError::Unknown
        | RemoteError::Partial
        // These two are only about saves.
        | RemoteError::Busy
        | RemoteError::NoSaves => STATUS_IO_DEVICE_ERROR,
    }
}

/// Converts seconds since 1970 to the time format of Windows, keeping 0.
fn file_time(seconds: u64) -> u64 {
    const SECONDS_1601_TO_1970: u64 = 11_644_473_600;
    match seconds {
        0 => 0,
        s => s.saturating_add(SECONDS_1601_TO_1970).saturating_mul(10_000_000).min(i64::MAX as u64),
    }
}

fn file_info(is_dir: bool, meta: Meta) -> FileInfo {
    let time = file_time(meta.modified);
    let len = if is_dir { 0 } else { meta.len };
    FileInfo {
        attributes: if is_dir { ATTRIBUTE_DIRECTORY } else { ATTRIBUTE_NORMAL },
        allocation_size: len.checked_next_multiple_of(SECTOR.into()).unwrap_or(len),
        file_size: len,
        creation_time: time,
        last_access_time: time,
        last_write_time: time,
        change_time: time,
        ..FileInfo::default()
    }
}

// The callbacks below are called by WinFsp from several threads, with pointers
// that are valid for the duration of the call. `fs` is the drive's own file
// system, whose user context is a `Shared<R>`; a file context is always a
// `Handle` made by `open` and not yet given to `close`.

unsafe fn shared<'a, R>(fs: *mut FileSystem) -> &'a Shared<R> {
    unsafe { &*(*fs).user_context.cast() }
}

unsafe fn find<R: Remote>(fs: *mut FileSystem, name: PCWSTR) -> Result<Node, NTSTATUS> {
    let name = unsafe { winfsp::from_wide(name) }.ok_or(STATUS_OBJECT_NAME_INVALID)?;
    let shared = unsafe { shared::<R>(fs) };
    let found = shared.tree().find(&name);
    #[cfg(feature = "writing")]
    let found = match &shared.drafts {
        Some(drafts) => changes::find(drafts, &name, found),
        None => found,
    };
    found.map_err(|e| match e {
        LookupError::NoName => STATUS_OBJECT_NAME_NOT_FOUND,
        LookupError::NoPath => STATUS_OBJECT_PATH_NOT_FOUND,
        LookupError::Remote(e) => status_of(&e),
    })
}

unsafe fn copy_security(descriptor: &[u8], out: *mut c_void, size: *mut usize) -> NTSTATUS {
    if size.is_null() {
        return STATUS_SUCCESS;
    }
    unsafe {
        let room = size.replace(descriptor.len());
        if descriptor.len() > room {
            return STATUS_BUFFER_OVERFLOW;
        }
        if !out.is_null() {
            out.cast::<u8>().copy_from_nonoverlapping(descriptor.as_ptr(), descriptor.len());
        }
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn get_volume_info<R: Remote>(fs: *mut FileSystem, info: *mut VolumeInfo) -> NTSTATUS {
    let shared = unsafe { shared::<R>(fs) };
    let volume = match shared.tree().volume() {
        Ok(volume) => volume,
        Err(e) => return status_of(&e),
    };
    let (label, info) = (&shared.label, unsafe { &mut *info });
    (info.total_size, info.free_size) = (volume.total, volume.free);
    info.label[..label.len()].copy_from_slice(label);
    info.label_length = (label.len() * 2) as u16;
    STATUS_SUCCESS
}

unsafe extern "C" fn get_security_by_name<R: Remote>(
    fs: *mut FileSystem,
    name: PCWSTR,
    attributes: *mut u32,
    descriptor: *mut c_void,
    size: *mut usize,
) -> NTSTATUS {
    unsafe {
        match find::<R>(fs, name) {
            Ok(node) => {
                if !attributes.is_null() {
                    *attributes = file_info(node.is_dir, node.meta).attributes;
                }
                copy_security(&shared::<R>(fs).security, descriptor, size)
            }
            Err(status) => status,
        }
    }
}

// WinFsp opens nothing at all unless `create` and `overwrite` exist.
unsafe extern "C" fn create(
    _: *mut FileSystem,
    _: PCWSTR,
    _: u32,
    _: u32,
    _: u32,
    _: *mut c_void,
    _: u64,
    _: *mut *mut c_void,
    _: *mut FileInfo,
) -> NTSTATUS {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn overwrite(
    _: *mut FileSystem,
    _: *mut c_void,
    _: u32,
    _: u8,
    _: u64,
    _: *mut FileInfo,
) -> NTSTATUS {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn open<R: Remote>(
    fs: *mut FileSystem,
    name: PCWSTR,
    _: u32,
    _: u32,
    context: *mut *mut c_void,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe {
        match find::<R>(fs, name) {
            Ok(node) => {
                *info = file_info(node.is_dir, node.meta);
                *context = Handle::leak(Open::new(node));
                STATUS_SUCCESS
            }
            Err(status) => status,
        }
    }
}

unsafe extern "C" fn close(_: *mut FileSystem, context: *mut c_void) {
    drop(unsafe { Box::from_raw(context.cast::<Handle>()) });
}

unsafe extern "C" fn read<R: Remote>(
    fs: *mut FileSystem,
    context: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    transferred: *mut u32,
) -> NTSTATUS {
    let node = unsafe { &*context.cast::<Handle>() }.node();
    #[cfg(feature = "writing")]
    if let Some(draft) = unsafe { shared::<R>(fs) }.drafts.as_ref().and_then(|d| d.of(&node.path)) {
        return unsafe { changes::read(&draft, buffer, offset, length, transferred) };
    }
    let want = node.meta.len.saturating_sub(offset).min(length.into()) as usize;
    if want == 0 {
        return STATUS_END_OF_FILE;
    }
    let buf = unsafe { &mut *slice_from_raw_parts_mut(buffer.cast::<u8>(), want) };
    match unsafe { shared::<R>(fs) }.tree().read(&node.path, node.meta.version, offset, buf) {
        Ok(n) if n == want => {
            unsafe { *transferred = n as u32 };
            STATUS_SUCCESS
        }
        // The file became shorter after it was opened.
        Ok(_) => STATUS_FILE_INVALID,
        Err(e) => status_of(&e),
    }
}

unsafe extern "C" fn get_file_info(
    _: *mut FileSystem,
    context: *mut c_void,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe {
        let node = (*context.cast::<Handle>()).node();
        *info = file_info(node.is_dir, node.meta);
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn get_security<R>(
    fs: *mut FileSystem,
    _: *mut c_void,
    descriptor: *mut c_void,
    size: *mut usize,
) -> NTSTATUS {
    unsafe { copy_security(&shared::<R>(fs).security, descriptor, size) }
}

unsafe extern "C" fn read_directory<R: Remote>(
    fs: *mut FileSystem,
    context: *mut c_void,
    _: PCWSTR,
    marker: PCWSTR,
    buffer: *mut c_void,
    length: u32,
    transferred: *mut u32,
) -> NTSTATUS {
    let (shared, handle) = unsafe { (shared::<R>(fs), &*context.cast::<Handle>()) };
    let node = handle.node();
    let mut slot = handle.entries.lock().unwrap_or_else(PoisonError::into_inner);
    if marker.is_null() {
        *slot = None;
    }
    let entries = match &*slot {
        Some(entries) => entries.clone(),
        None => match shared.entries(&node.path) {
            Ok(entries) => slot.insert(entries).clone(),
            Err(e) => return status_of(&e),
        },
    };

    // Every folder except the root starts with these two.
    let dots: &[&str] = if node.path == "/" { &[] } else { &[".", ".."] };
    let all = dots
        .iter()
        .map(|name| (*name, true, node.meta))
        .chain(entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.meta)));
    let skip = match unsafe { winfsp::from_wide(marker) } {
        Some(last) => all.clone().position(|(name, ..)| name == last).map_or(usize::MAX, |i| i + 1),
        None => 0,
    };
    for (name, is_dir, meta) in all.skip(skip) {
        let mut info =
            DirInfo { size: 0, file_info: file_info(is_dir, meta), padding: [0; 3], name: [0; 256] };
        let mut units = 0;
        for (to, from) in info.name.iter_mut().zip(name.encode_utf16()) {
            *to = from;
            units += 1;
        }
        info.size = (DIR_INFO_HEADER + units * 2) as u16;
        if unsafe { (shared.api.add_dir_info)(&info, buffer, length, transferred) } == 0 {
            // Full; WinFsp asks again from the last entry that fitted.
            return STATUS_SUCCESS;
        }
    }
    // Marks the end of the folder.
    unsafe { (shared.api.add_dir_info)(std::ptr::null(), buffer, length, transferred) };
    STATUS_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_that_suit_the_console_come_first() {
        let choose = |letter, preferred, taken: &str| {
            let options = MountOptions { letter, preferred, ..MountOptions::default() };
            choose_letter(&options, |c| !taken.contains(c))
        };
        assert_eq!(choose(None, None, "CDG"), Some('N'));
        assert_eq!(choose(None, None, "N"), Some('X'));
        assert_eq!(choose(None, None, "NX"), Some('S'));
        assert_eq!(choose(None, Some('K'), ""), Some('K'));
        assert_eq!(choose(None, Some('K'), "K"), Some('N'));
        assert_eq!(choose(None, None, LETTER_ORDER), None);
        // One that was asked for is never replaced by another.
        assert_eq!(choose(Some('G'), Some('K'), "G"), None);
        assert_eq!(choose(Some('H'), Some('K'), "G"), Some('H'));
    }
}
