//! Encrypts secrets so that only the current Windows user can read them.

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    // Windows only reads from it, despite the type.
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() }
}

/// Copies and frees what Windows returned.
unsafe fn take(ok: i32, out: CRYPT_INTEGER_BLOB) -> io::Result<Vec<u8>> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        let data = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = data.to_vec();
        data.fill(0);
        LocalFree(out.pbData.cast());
        Ok(copy)
    }
}

pub fn protect(secret: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    unsafe {
        let ok = CryptProtectData(
            &blob(secret),
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        );
        take(ok, out)
    }
}

pub fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    unsafe {
        let ok = CryptUnprotectData(
            &blob(data),
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        );
        take(ok, out)
    }
}
