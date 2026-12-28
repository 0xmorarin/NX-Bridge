//! Connects programs of the same Windows user on this computer.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const BUFFER: u32 = 16 * 1024;
/// How long the other program may take to accept a connection.
const PATIENCE: Duration = Duration::from_secs(2);

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut text))?;
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(result)
    }
}

/// How Windows identifies the current user.
fn user() -> io::Result<String> {
    // Aligned for the structure, and with room for any id after it.
    let mut buffer = [0u64; 32];
    unsafe {
        let mut token: HANDLE = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
        let _token = OwnedHandle::from_raw_handle(token);
        let (size, mut len) = (size_of_val(&buffer) as u32, 0);
        check(GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size, &mut len))?;
        sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn path(name: &str, user: &str) -> String {
    format!(r"\\.\pipe\{name} {user}")
}

pub struct Listener {
    path: Vec<u16>,
    /// Lets in only this user.
    rights: Vec<u16>,
    next: File,
}

impl Listener {
    /// Fails if another program listens under this name.
    pub fn new(name: &str) -> io::Result<Self> {
        let user = user()?;
        let path = wide(&path(name, &user));
        let rights = wide(&format!("O:{user}D:P(A;;GA;;;{user})"));
        let next = create(&path, &rights, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(Self { path, rights, next })
    }

    /// Waits for another program.
    pub fn accept(&mut self) -> io::Result<File> {
        unsafe {
            let ok = ConnectNamedPipe(self.next.as_raw_handle(), null_mut());
            // The other program may have been faster.
            if ok == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
                let error = io::Error::last_os_error();
                self.next = create(&self.path, &self.rights, 0)?;
                return Err(error);
            }
        }
        Ok(std::mem::replace(&mut self.next, create(&self.path, &self.rights, 0)?))
    }
}

fn create(path: &[u16], rights: &[u16], flags: u32) -> io::Result<File> {
    unsafe {
        let mut descriptor = null_mut();
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateNamedPipeW(
            path.as_ptr(),
            PIPE_ACCESS_DUPLEX | flags,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            &attributes,
        );
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        if handle == INVALID_HANDLE_VALUE { Err(error) } else { Ok(File::from_raw_handle(handle)) }
    }
}

/// Whether the listener belongs to the user.
fn is_owned_by(pipe: &File, user: &str) -> io::Result<bool> {
    unsafe {
        let (mut owner, mut descriptor) = (null_mut(), null_mut());
        let error = GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let owner = sid_text(owner);
        LocalFree(descriptor);
        Ok(owner? == user)
    }
}

/// Connects to a [`Listener`] of the same user.
pub fn connect(name: &str) -> io::Result<File> {
    let user = user()?;
    let path = path(name, &user);
    let start = Instant::now();
    loop {
        // The other side may know who this is, but not act in that name.
        let flags = SECURITY_IDENTIFICATION;
        match OpenOptions::new().read(true).write(true).security_qos_flags(flags).open(&path) {
            Ok(pipe) if is_owned_by(&pipe, &user)? => return Ok(pipe),
            Ok(_) => return Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            Err(e) => {
                let code = e.raw_os_error().unwrap_or_default() as u32;
                let is_soon = code == ERROR_PIPE_BUSY || code == ERROR_FILE_NOT_FOUND;
                if !is_soon || start.elapsed() > PATIENCE {
                    return Err(e);
                }
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn programs_of_one_user_can_talk() {
        let name = format!("NX Bridge test {}", std::process::id());
        let mut listener = Listener::new(&name).unwrap();
        assert!(Listener::new(&name).is_err(), "two listeners");
        for _ in 0..3 {
            let other = {
                let name = name.clone();
                thread::spawn(move || {
                    let mut pipe = connect(&name).unwrap();
                    pipe.write_all(b"abc").unwrap();
                    let mut text = String::new();
                    pipe.read_to_string(&mut text).unwrap();
                    text
                })
            };
            let mut pipe = listener.accept().unwrap();
            let mut text = [0; 3];
            pipe.read_exact(&mut text).unwrap();
            assert_eq!(&text, b"abc");
            pipe.write_all(b"def").unwrap();
            pipe.sync_all().unwrap();
            drop(pipe);
            assert_eq!(other.join().unwrap(), "def");
        }
    }

    #[test]
    fn other_users_are_not_let_in() {
        let user = user().unwrap();
        assert!(user.starts_with("S-1-"), "{user}");
        let name = format!("NX Bridge owner test {}", std::process::id());
        let listener = Listener::new(&name).unwrap();
        let rights = String::from_utf16(&listener.rights).unwrap();
        assert!(rights.contains("D:P(") && rights.matches("(A;").count() == 1, "{rights}");
        let pipe = connect(&name).unwrap();
        assert!(is_owned_by(&pipe, &user).unwrap());
        assert!(!is_owned_by(&pipe, "S-1-5-18").unwrap());
    }
}
