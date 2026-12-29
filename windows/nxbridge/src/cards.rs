#[cfg(feature = "writing")]
use std::io;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

/// Finds SD cards of consoles in this computer, such as `E:\`.
///
/// The drives that NX Bridge shows look the same, but are left out: the card is
/// then in the console.
pub fn cards() -> Vec<String> {
    let used = unsafe { GetLogicalDrives() };
    let roots = (0..26).filter(|i| used & (1 << i) != 0).map(|i| format!("{}:\\", char::from(b'A' + i)));
    roots.filter(|root| is_card(root)).collect()
}

fn is_card(root: &str) -> bool {
    let wide = wide(root);
    // Others can take long to answer.
    if !matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, DRIVE_FIXED | DRIVE_REMOVABLE) {
        return false;
    }
    system_of(root).is_some_and(|name| is_card_system(&name)) && Path::new(root).join("atmosphere").is_dir()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The file system of a drive.
fn system_of(root: &str) -> Option<String> {
    let wide = wide(root);
    let mut system = [0u16; 64];
    let null = std::ptr::null_mut();
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            null,
            0,
            null.cast(),
            null.cast(),
            null.cast(),
            system.as_mut_ptr(),
            system.len() as u32,
        )
    };
    let len = system.iter().position(|c| *c == 0).unwrap_or(system.len());
    (ok != 0).then(|| String::from_utf16_lossy(&system[..len]))
}

/// Notes on the card whether the console may change files on it. The console
/// cannot tell the file system, and changes have only been tried with FAT32. The
/// size shows whether the note was copied from another card, or is from before the
/// card was formatted: with exFAT, the same card has another size.
#[cfg(feature = "writing")]
pub fn note_system(sd: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut total = 0u64;
    let null = std::ptr::null_mut();
    let place = wide(&sd.to_string_lossy());
    let is_known = unsafe { GetDiskFreeSpaceExW(place.as_ptr(), null, &mut total, null) } != 0;
    // Only the root of a drive has one.
    let system = system_of(&sd.to_string_lossy()).filter(|_| is_known);
    note(sd, system.as_deref(), total)
}

#[cfg(feature = "writing")]
fn note(sd: &Path, system: Option<&str>, total: u64) -> io::Result<()> {
    let path = sd.join("nxbridge/fat32");
    if system.is_some_and(|name| name.eq_ignore_ascii_case("FAT32")) {
        return crate::files::write(&path, total.to_string().as_bytes());
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Consoles read no other file systems.
fn is_card_system(name: &str) -> bool {
    ["FAT32", "exFAT"].iter().any(|n| n.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_file_systems_of_consoles_count() {
        assert!(is_card_system("FAT32") && is_card_system("exFAT"));
        assert!(!is_card_system("NTFS") && !is_card_system("NXBridge") && !is_card_system(""));
    }

    #[cfg(feature = "writing")]
    #[test]
    fn only_fat32_is_noted() {
        let sd = tempfile::TempDir::new().unwrap();
        let path = sd.path().join("nxbridge/fat32");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        for other in [Some("exFAT"), Some("NTFS"), None] {
            note(sd.path(), Some("FAT32"), 63_831_015_424).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"63831015424");
            note(sd.path(), other, 63_831_015_424).unwrap();
            assert!(!path.exists());
        }
        // This is no card.
        note_system(sd.path()).unwrap();
        assert!(!path.exists());
        assert!(system_of("C:\\").is_some());
    }

    #[test]
    fn this_computer_can_be_searched() {
        assert!(cards().iter().all(|root| root.len() == 3 && !root.starts_with('C')));
    }
}
