//! Sits in the notification area and shows a drive whenever the console can be
//! reached.
#![windows_subsystem = "windows"]

use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use nxbridge::{
    Autostart, Instance, Overview, Settings, Status, Timing, keep_connected, mount_console, search,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

const WM_ICON: u32 = WM_APP;
const WM_STATUS: u32 = WM_APP + 1;
const COMMAND_QUIT: usize = 1;
const COMMAND_AUTOSTART: usize = 2;
/// Opens the drive with the letter whose code is added.
const COMMAND_OPEN: usize = 0x100;
/// How long quitting may wait for a request to the console.
const QUIT_LIMIT: Duration = Duration::from_secs(3);

struct State {
    overview: Overview,
    /// Sent to all windows when the notification area was created anew.
    taskbar_created: u32,
}

static STATE: Mutex<State> = Mutex::new(State {
    overview: Overview { problem: String::new(), consoles: Vec::new() },
    taskbar_created: 0,
});

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The state of each console, in the order of the menu.
fn statuses() -> Vec<Status> {
    let overview = STATE.lock().unwrap().overview.clone();
    if overview.consoles.is_empty() {
        return vec![Status::Waiting(overview.problem)];
    }
    let mut statuses: Vec<_> = overview.consoles.into_iter().map(|(_, status)| status).collect();
    statuses.sort_by_key(|s| match s {
        Status::Connected(place) => (0, place.clone()),
        Status::Waiting(_) => (1, String::new()),
    });
    statuses
}

fn describe(status: &Status) -> String {
    match status {
        Status::Connected(place) => format!("Connected: {place}"),
        Status::Waiting(why) if why.is_empty() => "Connecting".into(),
        Status::Waiting(why) => format!("Not connected: {why}"),
    }
}

fn show_error(text: &str) {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), w!("NX Bridge"), MB_ICONERROR) };
}

fn update_icon(window: HWND, action: u32) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_ICON,
        hIcon: unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
        ..Default::default()
    };
    let lines: Vec<_> = statuses().iter().map(describe).collect();
    let text = format!("NX Bridge\n{}", lines.join("\n"));
    // The last unit stays 0.
    let room = data.szTip.len() - 1;
    for (to, from) in data.szTip[..room].iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
    unsafe { Shell_NotifyIconW(action, &data) };
}

fn command_of(status: &Status) -> Option<usize> {
    match status {
        Status::Connected(place) => Some(COMMAND_OPEN + usize::from(*place.as_bytes().first()?)),
        Status::Waiting(_) => None,
    }
}

/// Opens the drive that `command` stands for, if it is still there.
fn open_drive(command: Option<usize>) {
    for status in statuses() {
        if let Status::Connected(place) = &status
            && command_of(&status) == command
        {
            let place = wide(&format!("{place}\\"));
            unsafe { ShellExecuteW(null_mut(), w!("open"), place.as_ptr(), null(), null(), SW_SHOWNORMAL) };
        }
    }
}

fn first_drive() -> Option<usize> {
    statuses().first().and_then(command_of)
}

fn is_autostart_enabled() -> bool {
    Autostart::new("NX Bridge").and_then(|a| a.is_enabled()).unwrap_or(false)
}

fn toggle_autostart() {
    let result =
        Autostart::new("NX Bridge").and_then(|a| if a.is_enabled()? { a.disable() } else { a.enable() });
    if let Err(e) = result {
        show_error(&format!("The setting cannot be changed: {e}"));
    }
}

fn show_menu(window: HWND) {
    let autostart = if is_autostart_enabled() { MF_CHECKED } else { MF_UNCHECKED };
    unsafe {
        let menu = CreatePopupMenu();
        for status in statuses() {
            let (flags, command, text) = match (command_of(&status), &status) {
                (Some(command), Status::Connected(place)) => (MF_ENABLED, command, format!("Open {place}")),
                _ => (MF_GRAYED, 0, describe(&status)),
            };
            // "&" would underline the next letter.
            AppendMenuW(menu, MF_STRING | flags, command, wide(&text.replace('&', "&&")).as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING | autostart, COMMAND_AUTOSTART, w!("Start with Windows"));
        AppendMenuW(menu, MF_STRING, COMMAND_QUIT, w!("Quit"));
        if let Some(command) = first_drive() {
            SetMenuDefaultItem(menu, command as u32, 0);
        }
        let mut at = POINT::default();
        GetCursorPos(&mut at);
        // Without this, the menu stays when the user clicks elsewhere.
        SetForegroundWindow(window);
        TrackPopupMenu(menu, TPM_RIGHTBUTTON, at.x, at.y, 0, window, null());
        DestroyMenu(menu);
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_ICON => match l as u32 {
            WM_LBUTTONDBLCLK => open_drive(first_drive()),
            WM_RBUTTONUP => show_menu(window),
            _ => {}
        },
        WM_STATUS => update_icon(window, NIM_MODIFY),
        WM_COMMAND => match w & 0xFFFF {
            COMMAND_AUTOSTART => toggle_autostart(),
            COMMAND_QUIT => unsafe {
                DestroyWindow(window);
            },
            command if command >= COMMAND_OPEN => open_drive(Some(command)),
            _ => {}
        },
        WM_DESTROY => {
            update_icon(window, NIM_DELETE);
            unsafe { PostQuitMessage(0) };
        }
        _ if message >= 0xC000 && message == STATE.lock().unwrap().taskbar_created => {
            update_icon(window, NIM_ADD);
        }
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    0
}

fn create_window() -> HWND {
    unsafe {
        let module = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: module,
            lpszClassName: w!("NX Bridge"),
            ..Default::default()
        };
        RegisterClassW(&class);
        STATE.lock().unwrap().taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        // Never shown, but it has to be a top-level window to get broadcasts.
        CreateWindowExW(
            0,
            w!("NX Bridge"),
            w!("NX Bridge"),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            module,
            null(),
        )
    }
}

fn main() {
    let _instance = match Instance::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(e) => return show_error(&e.to_string()),
    };
    let settings = match Settings::open() {
        Ok(settings) => settings,
        Err(e) => return show_error(&format!("The settings cannot be opened: {e}")),
    };
    let window = create_window();
    if window.is_null() {
        return show_error(&std::io::Error::last_os_error().to_string());
    }
    update_icon(window, NIM_ADD);

    let (stop, stopped) = mpsc::channel();
    let target = window as usize;
    let worker = thread::spawn(move || {
        let mount = |console, client| mount_console(&settings, console, client, None);
        keep_connected(&settings, &Timing::default(), &stopped, search, mount, |overview| {
            STATE.lock().unwrap().overview = overview.clone();
            unsafe { PostMessageW(target as HWND, WM_STATUS, 0, 0) };
        });
    });

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
        unsafe { DispatchMessageW(&message) };
    }
    drop(stop);
    // If it is still busy then, Windows removes the drive with the process.
    let start = Instant::now();
    while !worker.is_finished() && start.elapsed() < QUIT_LIMIT {
        thread::sleep(Duration::from_millis(20));
    }
}
