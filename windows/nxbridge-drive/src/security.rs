use std::ffi::c_void;
use std::io;
use std::ptr::{copy_nonoverlapping, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::winfsp::{from_wide, wide};

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn current_user() -> io::Result<String> {
    // Aligned for TOKEN_USER; the largest SID takes 68 bytes.
    let mut buf = [0u64; 32];
    let mut size = 0;
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
        let result = check(GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut size,
        ));
        CloseHandle(token);
        result?;
        let mut text = null_mut();
        check(ConvertSidToStringSidW((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text))?;
        let sid = from_wide(text);
        LocalFree(text.cast());
        sid.ok_or_else(|| io::Error::other("bad user id"))
    }
}

/// Reading and running.
pub const READ: &str = "FRFX";
/// Also writing, deleting and renaming, but not changing who may do that.
#[cfg(feature = "writing")]
pub const CHANGE: &str = "0x1301ff";

/// A security descriptor in self-relative form, giving `rights` to the current
/// user, administrators and the system, and none to anyone else.
pub fn only_own(rights: &str) -> io::Result<Vec<u8>> {
    let user = current_user()?;
    let text =
        wide(&format!("O:{user}G:{user}D:P(A;;{rights};;;SY)(A;;{rights};;;BA)(A;;{rights};;;{user})"));
    let mut descriptor: *mut c_void = null_mut();
    let mut size = 0;
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            &mut size,
        ))?;
        let mut out = vec![0u8; size as usize];
        copy_nonoverlapping(descriptor.cast(), out.as_mut_ptr(), out.len());
        LocalFree(descriptor);
        Ok(out)
    }
}
