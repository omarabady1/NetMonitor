//! Native Windows system tray icon (`Shell_NotifyIconW`) on a dedicated
//! Win32 message-pump thread.

use std::sync::{Arc, Mutex};

use tracing::warn;
use windows::Win32::Foundation::{
    HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ExtractIconExW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW, HICON,
    IDI_APPLICATION, LoadIconW, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

/// Hidden Win32 window class used by the tray thread and single-instance check.
pub const TRAY_WINDOW_CLASS: &str = "NetMonitorTrayWindow";

/// Custom message sent by a secondary instance to restore the main UI window.
pub const WM_APP_SHOW_WINDOW: u32 = WM_APP + 2;

const WM_APP_TRAY: u32 = WM_APP + 1;
const WM_APP_UPDATE: u32 = WM_APP + 3;
const TRAY_ICON_ID: u32 = 1;

const MENU_OPEN: usize = 1001;
const MENU_TOGGLE_PAUSE: usize = 1002;
const MENU_QUIT: usize = 1003;

/// User actions emitted from the system tray into the Slint event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Show and focus the main NetMonitor window.
    ShowWindow,
    /// Toggle global shaping pause state.
    TogglePause,
    /// Quit the application completely.
    Quit,
}

#[derive(Debug, Clone)]
struct TraySharedState {
    tooltip: String,
    paused: bool,
    connected: bool,
    hwnd_raw: isize,
}

struct WindowUserData {
    shared: Arc<Mutex<TraySharedState>>,
    on_command: Box<dyn Fn(TrayCommand) + Send + Sync>,
    hicon: HICON,
    taskbar_created_msg: u32,
}

/// Handle for updating the tray tooltip/menu state and removing the icon cleanly.
#[derive(Clone)]
pub struct TrayHandle {
    shared: Arc<Mutex<TraySharedState>>,
}

impl TrayHandle {
    /// Spawns the native Win32 system tray icon thread.
    pub fn start(
        on_command: impl Fn(TrayCommand) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Mutex::new(TraySharedState {
            tooltip: "NetMonitor — Connecting...".to_string(),
            paused: false,
            connected: false,
            hwnd_raw: 0,
        }));
        let thread_shared = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("nm-tray".to_string())
            .spawn(move || {
                run_tray_thread(thread_shared, Box::new(on_command));
            });
        Self { shared }
    }

    /// Updates the live tray tooltip and context-menu pause/connection state.
    pub fn update_state(&self, tooltip: String, paused: bool, connected: bool) {
        let hwnd_raw = {
            let mut guard =
                self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.tooltip == tooltip
                && guard.paused == paused
                && guard.connected == connected
            {
                return;
            }
            guard.tooltip = tooltip;
            guard.paused = paused;
            guard.connected = connected;
            guard.hwnd_raw
        };
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
            let _ = unsafe {
                PostMessageW(Some(hwnd), WM_APP_UPDATE, WPARAM(0), LPARAM(0))
            };
        }
    }

    /// Removes the tray icon and stops the background Win32 message loop.
    pub fn shutdown(&self) {
        let hwnd_raw = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hwnd_raw;
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
            let _ = unsafe {
                PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
            };
        }
    }
}

fn run_tray_thread(
    shared: Arc<Mutex<TraySharedState>>,
    on_command: Box<dyn Fn(TrayCommand) + Send + Sync>,
) {
    let hmodule = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => m,
        Err(err) => {
            warn!(error = %err, "GetModuleHandleW failed for system tray");
            return;
        }
    };
    let hinstance = HINSTANCE(hmodule.0);

    let class_name = to_wide_nul(TRAY_WINDOW_CLASS);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            warn!(error = %err, "CreateWindowExW failed for system tray");
            return;
        }
    };

    {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.hwnd_raw = hwnd.0 as isize;
    }

    let hicon = load_tray_icon();
    let taskbar_msg_name = to_wide_nul("TaskbarCreated");
    let taskbar_created_msg =
        unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };

    let user_data = Box::new(WindowUserData {
        shared: Arc::clone(&shared),
        on_command,
        hicon,
        taskbar_created_msg,
    });
    let user_ptr = Box::into_raw(user_data);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_ptr as isize);
    }

    let initial_tip = shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .tooltip
        .clone();
    add_or_modify_tray_icon(hwnd, hicon, &initial_tip, true);

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }

    let _ = unsafe { Box::from_raw(user_ptr) };
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
        as *mut WindowUserData;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let data = unsafe { &*ptr };

    if data.taskbar_created_msg != 0 && msg == data.taskbar_created_msg {
        let tip = data
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tooltip
            .clone();
        add_or_modify_tray_icon(hwnd, data.hicon, &tip, true);
        return LRESULT(0);
    }

    match msg {
        WM_APP_SHOW_WINDOW => {
            (data.on_command)(TrayCommand::ShowWindow);
            LRESULT(0)
        }
        WM_APP_UPDATE => {
            let tip = data
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tooltip
                .clone();
            add_or_modify_tray_icon(hwnd, data.hicon, &tip, false);
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let mouse_event = (lparam.0 & 0xFFFF) as u32;
            match mouse_event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    (data.on_command)(TrayCommand::ShowWindow);
                }
                WM_RBUTTONUP => {
                    show_context_menu(hwnd, data);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            remove_tray_icon(hwnd);
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            if !data.hicon.is_invalid() {
                let _ = unsafe { DestroyIcon(data.hicon) };
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_context_menu(hwnd: HWND, data: &WindowUserData) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let (paused, connected) = {
        let g = data.shared.lock().unwrap_or_else(|e| e.into_inner());
        (g.paused, g.connected)
    };

    let open_label = to_wide_nul("Open NetMonitor");
    let pause_label = to_wide_nul(if paused {
        "Resume all limits"
    } else {
        "Pause all limits"
    });
    let quit_label = to_wide_nul("Quit NetMonitor");

    let pause_flags = if !connected {
        MF_STRING | MF_GRAYED
    } else if paused {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };

    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_OPEN,
            PCWSTR(open_label.as_ptr()),
        );
        let _ = SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            pause_flags,
            MENU_TOGGLE_PAUSE,
            PCWSTR(pause_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_QUIT,
            PCWSTR(quit_label.as_ptr()),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match selected.0 as usize {
            MENU_OPEN => (data.on_command)(TrayCommand::ShowWindow),
            MENU_TOGGLE_PAUSE => (data.on_command)(TrayCommand::TogglePause),
            MENU_QUIT => (data.on_command)(TrayCommand::Quit),
            _ => {}
        }
    }
}

fn add_or_modify_tray_icon(hwnd: HWND, hicon: HICON, tooltip: &str, add: bool) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: hicon,
        ..Default::default()
    };
    write_tooltip(&mut nid.szTip, tooltip);
    let action = if add { NIM_ADD } else { NIM_MODIFY };
    let _ = unsafe { Shell_NotifyIconW(action, &nid) };
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

fn load_tray_icon() -> HICON {
    if let Ok(exe) = std::env::current_exe() {
        let exe_wide = to_wide_nul(&exe.to_string_lossy());
        let mut small = HICON::default();
        let count = unsafe {
            ExtractIconExW(
                PCWSTR(exe_wide.as_ptr()),
                0,
                None,
                Some(&mut small),
                1,
            )
        };
        if count > 0 && !small.is_invalid() {
            return small;
        }
    }
    unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
}

fn write_tooltip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (slot, unit) in dst.iter_mut().take(127).zip(text.encode_utf16()) {
        *slot = unit;
    }
}

fn to_wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_tooltip_truncates_safely_with_nul_terminator() {
        let mut buf = [0u16; 128];
        let long = "A".repeat(200);
        write_tooltip(&mut buf, &long);
        assert_eq!(buf[127], 0);
        assert_eq!(buf[126], u16::from(b'A'));
    }
}
