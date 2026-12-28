use std::io;
use std::ptr::null;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{CreateMutexW, OpenMutexW};
use windows_sys::core::w;

/// Held by the one program that may be connected to a console, for each user.
pub struct Instance(HANDLE);

impl Instance {
    /// Returns `None` if another program holds it.
    pub fn acquire() -> io::Result<Option<Self>> {
        unsafe {
            let handle = CreateMutexW(null(), 0, w!("Local\\NX Bridge"));
            let error = GetLastError();
            if handle.is_null() {
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            let instance = Self(handle);
            Ok((error != ERROR_ALREADY_EXISTS).then_some(instance))
        }
    }

    /// Tells the installer that a window is open. There can be several.
    pub fn of_window() -> io::Result<Self> {
        let handle = unsafe { CreateMutexW(null(), 0, w!("Local\\NX Bridge window")) };
        if handle.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(handle)) }
    }
}

/// Whether some program holds the [`Instance`].
pub fn is_running() -> bool {
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, w!("Local\\NX Bridge")) };
    if !handle.is_null() {
        unsafe { CloseHandle(handle) };
    }
    !handle.is_null()
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLER: &str = include_str!("../../installer/nx-bridge.iss");

    fn exists(name: &str) -> bool {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
        if !handle.is_null() {
            unsafe { CloseHandle(handle) };
        }
        !handle.is_null()
    }

    #[test]
    fn the_installer_notices_running_programs() {
        let window = INSTALLER.lines().find_map(|line| line.strip_prefix("AppMutex=")).unwrap();
        {
            let _window = Instance::of_window().unwrap();
            assert!(exists(window));
        }
        let check = INSTALLER.split_once("CheckForMutexes('").unwrap().1;
        let _instance = Instance::acquire().unwrap();
        // Another program may have it already.
        assert!(is_running() && exists(check.split_once('\'').unwrap().0));
        // The tray program is the only one with a window of this class.
        let tray = include_str!("bin/nxbridge-tray.rs");
        assert!(tray.contains("lpszClassName: w!(\"NX Bridge\")"));
        assert!(INSTALLER.contains("FindWindowByClassName('NX Bridge')"));
    }
}
