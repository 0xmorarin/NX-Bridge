use std::io;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// Starts a program when the current user signs in.
pub struct Autostart {
    name: Vec<u16>,
    command: Vec<u16>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn check(status: u32) -> io::Result<()> {
    if status == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(status as i32)) }
}

impl Autostart {
    /// `name` tells the program apart from others.
    pub fn new(name: &str, exe: &Path) -> io::Result<Self> {
        let exe = exe.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        Ok(Self { name: wide(name), command: wide(&format!("\"{exe}\"")) })
    }

    /// Whether this very program is started. One in another place is not.
    pub fn is_enabled(&self) -> io::Result<bool> {
        // One unit more than expected, so that longer commands do not match.
        let mut found = vec![0u16; self.command.len() + 1];
        let mut size = (found.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN,
                self.name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                found.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA) {
            return Ok(false);
        }
        check(status)?;
        Ok(found[..size as usize / 2] == self.command)
    }

    pub fn enable(&self) -> io::Result<()> {
        let size = (self.command.len() * 2) as u32;
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                self.name.as_ptr(),
                REG_SZ,
                self.command.as_ptr().cast(),
                size,
            )
        })
    }

    pub fn disable(&self) -> io::Result<()> {
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, self.name.as_ptr()) } {
            ERROR_FILE_NOT_FOUND => Ok(()),
            status => check(status),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_be_turned_on_and_off() {
        let name = format!("NX Bridge test {}", std::process::id());
        let autostart = Autostart::new(&name, &std::env::current_exe().unwrap()).unwrap();
        assert!(!autostart.is_enabled().unwrap());
        autostart.disable().unwrap();
        autostart.enable().unwrap();
        let enabled = autostart.is_enabled();
        // The program was moved since.
        let moved = Autostart { name: wide(&name), command: wide("\"C:\\x.exe\"") }.is_enabled();
        autostart.disable().unwrap();
        assert!(enabled.unwrap());
        assert!(!moved.unwrap());
        assert!(!autostart.is_enabled().unwrap());
    }
}
