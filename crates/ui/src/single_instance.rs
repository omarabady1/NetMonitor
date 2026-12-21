//! Single-instance named mutex guard and existing-window activation helper.

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, PostMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::PCWSTR;

use crate::tray::{TRAY_WINDOW_CLASS, WM_APP_SHOW_WINDOW};

const MUTEX_NAME: &str = r"Local\NetMonitor.UI.SingleInstance";

/// RAII handle holding the single-instance mutex for the process lifetime.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    /// Attempts to acquire the single-instance lock.
    ///
    /// Returns `Some(guard)` if this is the primary instance, or `None` if
    /// another instance is already running (after signaling it to show itself).
    pub fn acquire_or_activate_existing() -> Option<Self> {
        let name_wide = to_wide_nul(MUTEX_NAME);
        let handle =
            unsafe { CreateMutexW(None, false, PCWSTR(name_wide.as_ptr())) }
                .ok()?;

        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already_exists {
            let _ = unsafe { CloseHandle(handle) };
            signal_existing_instance();
            return None;
        }
        Some(Self { handle })
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

/// Brings the visible `NetMonitor` Slint window to the foreground if found.
pub fn focus_main_window() {
    let title = to_wide_nul("NetMonitor");
    if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR(title.as_ptr())) }
        && !hwnd.is_invalid()
    {
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
}

fn signal_existing_instance() {
    let class = to_wide_nul(TRAY_WINDOW_CLASS);
    if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), None) }
        && !hwnd.is_invalid()
    {
        let _ = unsafe {
            PostMessageW(Some(hwnd), WM_APP_SHOW_WINDOW, WPARAM(0), LPARAM(0))
        };
        return;
    }
    focus_main_window();
}

fn to_wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
