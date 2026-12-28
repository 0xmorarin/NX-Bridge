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
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // Others can take long to answer.
    if !matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, DRIVE_FIXED | DRIVE_REMOVABLE) {
        return false;
    }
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
    let system = String::from_utf16_lossy(&system[..len]);
    ok != 0 && is_card_system(&system) && Path::new(root).join("atmosphere").is_dir()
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

    #[test]
    fn this_computer_can_be_searched() {
        assert!(cards().iter().all(|root| root.len() == 3 && !root.starts_with('C')));
    }
}
