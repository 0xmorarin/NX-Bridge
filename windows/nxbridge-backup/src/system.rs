//! What the standard library lacks.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// Seconds from 1601, where the times of Windows start, to 1970.
const EPOCH: u64 = 11_644_473_600;

/// The path for Windows, which may be longer than its usual limit.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let path = std::path::absolute(path)?;
    let path: Vec<u16> = path.as_os_str().encode_wide().collect();
    let start = String::from_utf16_lossy(&path[..path.len().min(4)]);
    let (prefix, rest) = match &start {
        s if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") => ("", &path[..]),
        s if s.starts_with(r"\\") => (r"\\?\UNC\", &path[2..]),
        _ => (r"\\?\", &path[..]),
    };
    Ok(prefix.encode_utf16().chain(rest.iter().copied()).chain([0]).collect())
}

/// Moves a folder within its drive, and fails if anything exists at `to`.
pub fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from)?, wide(to)?);
    match unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Number of bytes that this user can still store in a folder.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    let mut free = 0;
    let null = std::ptr::null_mut();
    match unsafe { GetDiskFreeSpaceExW(wide(folder)?.as_ptr(), &mut free, null, null) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(free),
    }
}

/// A time in seconds since 1970 as text that can also be the name of a file,
/// such as `2026-01-31 18.05.09`.
pub fn local_time(seconds: u64) -> Option<String> {
    let ticks = seconds.checked_add(EPOCH)?.checked_mul(10_000_000)?;
    let time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut t) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let ok = unsafe {
        FileTimeToSystemTime(&time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut t) != 0
    };
    ok.then(|| {
        format!(
            "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_readable() {
        // Any time zone is less than a day away.
        let day = local_time(1_700_000_000).unwrap();
        assert!(day.starts_with("2023-11-14 ") || day.starts_with("2023-11-15 "), "{day}");
        assert!(day.ends_with(".20") && day.len() == 19, "{day}");
        assert_eq!(local_time(u64::MAX), None);
    }
}
