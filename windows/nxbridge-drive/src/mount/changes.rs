//! What WinFsp calls on a drive whose files can be changed.

use std::sync::atomic::Ordering;

use nxbridge_core::UploadError;
use windows_sys::Win32::Foundation::{ERROR_DISK_FULL, STATUS_ACCESS_DENIED, STATUS_UNSUCCESSFUL};

use super::*;
use crate::writing::{ChangeError, Draft};

const DIRECTORY_FILE: u32 = 1;
const CLEANUP_DELETE: u32 = 1;

pub fn interface<S: Store>() -> Interface {
    Interface {
        create: create::<S>,
        open: open::<S>,
        overwrite: overwrite::<S>,
        cleanup: Some(cleanup::<S>),
        close: close::<S>,
        write: Some(write::<S>),
        flush: Some(flush::<S>),
        get_file_info: get_file_info::<S>,
        set_basic_info: Some(set_basic_info::<S>),
        set_file_size: Some(set_file_size::<S>),
        can_delete: Some(can_delete::<S>),
        rename: Some(rename::<S>),
        ..read_only::<S>()
    }
}

/// Adds what the console does not know yet to what was found there.
pub fn find(drafts: &Drafts, name: &str, found: Result<Node, LookupError>) -> Result<Node, LookupError> {
    let path = match &found {
        Ok(node) if !node.is_dir => node.path.clone(),
        Err(LookupError::NoName) => name.replace('\\', "/"),
        _ => return found,
    };
    match drafts.of(&path) {
        Some(draft) => Ok(Node { path, is_dir: false, meta: draft.meta() }),
        None => found,
    }
}

pub unsafe fn read(
    draft: &Draft,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    transferred: *mut u32,
) -> NTSTATUS {
    let want = draft.meta().len.saturating_sub(offset).min(length.into()) as usize;
    if want == 0 {
        return STATUS_END_OF_FILE;
    }
    let buf = unsafe { &mut *slice_from_raw_parts_mut(buffer.cast::<u8>(), want) };
    match draft.read(offset, buf) {
        Ok(()) => {
            unsafe { *transferred = want as u32 };
            STATUS_SUCCESS
        }
        Err(_) => STATUS_IO_DEVICE_ERROR,
    }
}

fn status_of_change(e: &ChangeError) -> NTSTATUS {
    match e {
        ChangeError::NoPath => STATUS_OBJECT_PATH_NOT_FOUND,
        ChangeError::BadName => STATUS_OBJECT_NAME_INVALID,
        ChangeError::AlreadyExists => STATUS_OBJECT_NAME_COLLISION,
        ChangeError::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
        ChangeError::Refused => STATUS_ACCESS_DENIED,
        ChangeError::Incomplete => STATUS_IO_DEVICE_ERROR,
        ChangeError::Upload(UploadError::Remote(e)) => status_of(e),
        ChangeError::Upload(UploadError::Corrupt) => STATUS_CRC_ERROR,
        ChangeError::Upload(UploadError::Local(e)) if e.raw_os_error() == Some(ERROR_DISK_FULL as i32) => {
            STATUS_DISK_FULL
        }
        ChangeError::Upload(_) => STATUS_UNSUCCESSFUL,
    }
}

fn answer(result: Result<(), ChangeError>) -> NTSTATUS {
    result.map_or_else(|e| status_of_change(&e), |()| STATUS_SUCCESS)
}

unsafe fn parts<'a, S>(fs: *mut FileSystem) -> (&'a Drafts, &'a Mutex<Tree<S>>) {
    let shared = unsafe { shared::<S>(fs) };
    (shared.drafts.as_ref().expect("the drive can be written to"), &shared.tree)
}

unsafe fn handle<'a>(context: *mut c_void) -> &'a Handle {
    unsafe { &*context.cast() }
}

/// Gives WinFsp what is known of an open file, if nothing went wrong.
unsafe fn answer_with(
    drafts: &Drafts,
    node: &Node,
    result: Result<(), ChangeError>,
    info: *mut FileInfo,
) -> NTSTATUS {
    if result.is_ok() {
        let meta = drafts.of(&node.path).map_or(node.meta, |d| d.meta());
        unsafe { *info = file_info(node.is_dir, meta) };
    }
    answer(result)
}

unsafe extern "C" fn create<S: Store>(
    fs: *mut FileSystem,
    name: PCWSTR,
    options: u32,
    _: u32,
    _: u32,
    _: *mut c_void,
    _: u64,
    context: *mut *mut c_void,
    info: *mut FileInfo,
) -> NTSTATUS {
    let Some(name) = (unsafe { winfsp::from_wide(name) }) else { return STATUS_OBJECT_NAME_INVALID };
    let (drafts, tree) = unsafe { parts::<S>(fs) };
    let made = if options & DIRECTORY_FILE != 0 {
        drafts.create_folder(tree, &name)
    } else {
        drafts.create_file(tree, &name)
    };
    match made {
        Ok(open) => unsafe {
            *info = file_info(open.is_dir, open.meta);
            *context = Handle::leak(open);
            STATUS_SUCCESS
        },
        Err(e) => status_of_change(&e),
    }
}

unsafe extern "C" fn open<S: Store>(
    fs: *mut FileSystem,
    name: PCWSTR,
    options: u32,
    access: u32,
    context: *mut *mut c_void,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe {
        let drafts = parts::<S>(fs).0;
        let _paths = drafts.while_paths_stay();
        let status = super::open::<S>(fs, name, options, access, context, info);
        if status == STATUS_SUCCESS {
            let open = &mut (*(*context).cast::<Handle>()).open;
            let path = drafts.opened(&open.node().path);
            open.path = path;
        }
        status
    }
}

unsafe extern "C" fn overwrite<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    _: u32,
    _: u8,
    _: u64,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe {
        let ((drafts, tree), node) = (parts::<S>(fs), handle(context).node());
        handle(context).has_written.store(true, Ordering::SeqCst);
        answer_with(drafts, &node, drafts.overwrite(tree, &handle(context).open).map(drop), info)
    }
}

unsafe extern "C" fn cleanup<S: Store>(fs: *mut FileSystem, context: *mut c_void, _: PCWSTR, flags: u32) {
    let ((drafts, tree), handle) = unsafe { (parts::<S>(fs), handle(context)) };
    let has_written = handle.has_written.load(Ordering::SeqCst);
    if flags & CLEANUP_DELETE != 0 {
        drafts.delete(tree, &handle.open, has_written);
    }
    drafts.cleaned_up(tree, &handle.open.path, has_written);
}

unsafe extern "C" fn close<S: Store>(fs: *mut FileSystem, context: *mut c_void) {
    let ((drafts, tree), handle) = unsafe { (parts::<S>(fs), handle(context)) };
    drafts.closed(tree, &handle.open.path);
    drop(unsafe { Box::from_raw(context.cast::<Handle>()) });
}

unsafe extern "C" fn write<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    buffer: *const c_void,
    offset: u64,
    length: u32,
    to_end: u8,
    keep_size: u8,
    transferred: *mut u32,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe {
        let ((drafts, tree), node) = (parts::<S>(fs), handle(context).node());
        let data = std::slice::from_raw_parts(buffer.cast::<u8>(), length as usize);
        let offset = (to_end == 0).then_some(offset);
        handle(context).has_written.store(true, Ordering::SeqCst);
        let result = drafts.write(tree, &handle(context).open, offset, data, keep_size == 0);
        let result = result.map(|n| *transferred = n as u32);
        answer_with(drafts, &node, result, info)
    }
}

unsafe extern "C" fn flush<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    info: *mut FileInfo,
) -> NTSTATUS {
    if context.is_null() {
        // The whole drive.
        let (drafts, tree) = unsafe { parts::<S>(fs) };
        return answer(drafts.flush_all(tree));
    }
    unsafe {
        let ((drafts, tree), node) = (parts::<S>(fs), handle(context).node());
        answer_with(drafts, &node, drafts.flush(tree, &handle(context).open.path), info)
    }
}

unsafe extern "C" fn get_file_info<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe { answer_with(parts::<S>(fs).0, &handle(context).node(), Ok(()), info) }
}

/// The console has no way to set attributes and times. Refusing would make
/// programs warn about every copy, so nothing happens, and the answer tells what
/// the file really has.
unsafe extern "C" fn set_basic_info<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    _: u32,
    _: u64,
    _: u64,
    _: u64,
    _: u64,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe { get_file_info::<S>(fs, context, info) }
}

unsafe extern "C" fn set_file_size<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    size: u64,
    is_allocation: u8,
    info: *mut FileInfo,
) -> NTSTATUS {
    unsafe {
        let ((drafts, tree), node) = (parts::<S>(fs), handle(context).node());
        handle(context).has_written.store(true, Ordering::SeqCst);
        answer_with(
            drafts,
            &node,
            drafts.set_size(tree, &handle(context).open, size, is_allocation != 0),
            info,
        )
    }
}

unsafe extern "C" fn can_delete<S: Store>(fs: *mut FileSystem, context: *mut c_void, _: PCWSTR) -> NTSTATUS {
    unsafe {
        let (drafts, tree) = parts::<S>(fs);
        answer(drafts.may_delete(tree, &handle(context).open))
    }
}

unsafe extern "C" fn rename<S: Store>(
    fs: *mut FileSystem,
    context: *mut c_void,
    _: PCWSTR,
    name: PCWSTR,
    may_replace: u8,
) -> NTSTATUS {
    let Some(name) = (unsafe { winfsp::from_wide(name) }) else { return STATUS_OBJECT_NAME_INVALID };
    let ((drafts, tree), handle) = unsafe { (parts::<S>(fs), handle(context)) };
    answer(drafts.rename(tree, &handle.open, &name, may_replace != 0))
}
