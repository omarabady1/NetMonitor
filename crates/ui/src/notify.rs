//! Native Windows 10/11 toast notifications via WinRT `ToastNotificationManager`.

use std::sync::Once;

use tracing::warn;
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR};

const APP_USER_MODEL_ID: &str = "NetMonitor.App";
const REG_SUBKEY: &str = r"Software\Classes\AppUserModelId\NetMonitor.App";

static REGISTER_AUMID: Once = Once::new();

/// Displays a native Windows toast notification asynchronously on a worker
/// thread so the Slint UI event loop is never blocked.
pub fn show_toast(title: String, body: String) {
    let _ = std::thread::Builder::new()
        .name("nm-toast".to_string())
        .spawn(move || {
            if let Err(err) = show_toast_blocking(&title, &body) {
                warn!(error = %err, "failed to display Windows toast notification");
            }
        });
}

fn show_toast_blocking(title: &str, body: &str) -> windows::core::Result<()> {
    REGISTER_AUMID.call_once(register_aumid_in_hkcu);

    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text>\
         </binding></visual></toast>",
        escape_xml(title),
        escape_xml(body),
    );
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(
        &HSTRING::from(APP_USER_MODEL_ID),
    )?;
    notifier.Show(&toast)?;
    Ok(())
}

fn register_aumid_in_hkcu() {
    let subkey_wide = to_wide_nul(REG_SUBKEY);
    let value_name = to_wide_nul("DisplayName");
    let display_name = to_wide_nul("NetMonitor");
    let display_bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            display_name.as_ptr().cast::<u8>(),
            display_name.len() * std::mem::size_of::<u16>(),
        )
    };

    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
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
        return;
    }
    let _ = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            REG_SZ,
            Some(display_bytes),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };
}

fn to_wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xml_special_characters() {
        assert_eq!(
            escape_xml(r#"App <A & "B"> 'test'"#),
            "App &lt;A &amp; &quot;B&quot;&gt; &apos;test&apos;"
        );
    }
}
