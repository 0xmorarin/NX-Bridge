use std::ptr::{null, null_mut};

use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListEx,
};

/// Lets the user choose a folder. Returns `None` if they do not.
///
/// It must have a thread of its own, as it waits for the user.
pub fn choose_folder(title: &str) -> Option<String> {
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let info = BROWSEINFOW {
        hwndOwner: null_mut(),
        pidlRoot: null_mut(),
        pszDisplayName: null_mut(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_NEWDIALOGSTYLE | BIF_RETURNONLYFSDIRS,
        lpfn: None,
        lParam: 0,
        iImage: 0,
    };
    let mut path = vec![0u16; 32_768];
    let is_chosen = unsafe {
        if CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return None;
        }
        let chosen = SHBrowseForFolderW(&info);
        let ok =
            !chosen.is_null() && SHGetPathFromIDListEx(chosen, path.as_mut_ptr(), path.len() as u32, 0) != 0;
        CoTaskMemFree(chosen as *const _);
        CoUninitialize();
        ok
    };
    let len = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    String::from_utf16(&path[..len]).ok().filter(|p| is_chosen && !p.is_empty())
}
