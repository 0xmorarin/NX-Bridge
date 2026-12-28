//! What the standard library lacks.

use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, FILETIME, SYSTEMTIME,
};
use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// Seconds from 1601, where the times of Windows start, to 1970.
const EPOCH: u64 = 11_644_473_600;
/// How long to wait for other programs to close a file.
const PATIENCE: Duration = Duration::from_secs(10);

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
///
/// Virus scanners and others open new files for a moment, and the folder cannot
/// move meanwhile. So this tries again for some seconds.
pub fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (wide_from, wide_to) = (wide(from)?, wide(to)?);
    let start = Instant::now();
    loop {
        if unsafe { MoveFileExW(wide_from.as_ptr(), wide_to.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        let is_busy = matches!(
            e.raw_os_error().map(|code| code as u32),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        );
        if !is_busy || start.elapsed() > PATIENCE || fs::symlink_metadata(to).is_ok() {
            return Err(e);
        }
        thread::sleep(Duration::from_millis(100));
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
    fn a_folder_moves_once_its_files_are_closed() {
        let dir = tempfile::TempDir::new().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::write(from.join("file"), b"x").unwrap();
        let file = fs::File::open(from.join("file")).unwrap();
        let path = from.clone();
        let closing = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            assert!(path.exists(), "it moved while a file was open");
            drop(file);
        });
        move_new(&from, &to).unwrap();
        closing.join().unwrap();
        assert_eq!(fs::read(to.join("file")).unwrap(), b"x");
        // What exists stays, even an empty folder, and there is no waiting for it.
        fs::create_dir(&from).unwrap();
        fs::create_dir(dir.path().join("empty")).unwrap();
        let start = Instant::now();
        assert!(move_new(&from, &to).is_err() && move_new(&from, &dir.path().join("empty")).is_err());
        assert!(from.exists() && start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn times_are_readable() {
        // Any time zone is less than a day away.
        let day = local_time(1_700_000_000).unwrap();
        assert!(day.starts_with("2023-11-14 ") || day.starts_with("2023-11-15 "), "{day}");
        assert!(day.ends_with(".20") && day.len() == 19, "{day}");
        assert_eq!(local_time(u64::MAX), None);
    }
}
