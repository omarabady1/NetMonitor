//! Per-user Windows sign-in autostart via `HKCU\...\Run`.

use std::path::Path;

use tracing::warn;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "NetMonitor";

/// Enables or disables launching `netmonitor.exe --minimized` at Windows
/// sign-in for the current user.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let command = format_autostart_command(&exe);
        write_run_value(&command)
    } else {
        delete_run_value()
    }
}

/// Returns `true` if the `NetMonitor` autostart entry is currently present in
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn is_enabled() -> bool {
    let subkey = to_wide_nul(RUN_SUBKEY);
    let value = to_wide_nul(VALUE_NAME);
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return false;
    }
    let mut size = 0u32;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };
    res.is_ok() && size > 2
}

/// Formats the quoted `HKCU\...\Run` command line with `--minimized`.
pub fn format_autostart_command(exe_path: &Path) -> String {
    format!("\"{}\" --minimized", exe_path.display())
}

fn write_run_value(command: &str) -> Result<(), String> {
    let subkey = to_wide_nul(RUN_SUBKEY);
    let value = to_wide_nul(VALUE_NAME);
    let data_wide = to_wide_nul(command);
    let data_bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            data_wide.as_ptr().cast::<u8>(),
            data_wide.len() * std::mem::size_of::<u16>(),
        )
    };

    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(format!("RegCreateKeyExW failed: {status:?}"));
    }

    let set_status = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(value.as_ptr()),
            None,
            REG_SZ,
            Some(data_bytes),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };
    if set_status.is_err() {
        warn!(?set_status, "failed to write autostart registry value");
        return Err(format!("RegSetValueExW failed: {set_status:?}"));
    }
    Ok(())
}

fn delete_run_value() -> Result<(), String> {
    let subkey = to_wide_nul(RUN_SUBKEY);
    let value = to_wide_nul(VALUE_NAME);
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_WRITE,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return Ok(());
    }
    let del_status = unsafe { RegDeleteValueW(hkey, PCWSTR(value.as_ptr())) };
    let _ = unsafe { RegCloseKey(hkey) };
    if del_status.is_err() && del_status != ERROR_FILE_NOT_FOUND {
        return Err(format!("RegDeleteValueW failed: {del_status:?}"));
    }
    Ok(())
}

fn to_wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_quoted_autostart_command_with_minimized_flag() {
        let cmd = format_autostart_command(Path::new(
            r"C:\Program Files\NetMonitor\netmonitor.exe",
        ));
        assert_eq!(
            cmd,
            r#""C:\Program Files\NetMonitor\netmonitor.exe" --minimized"#
        );
    }
}
