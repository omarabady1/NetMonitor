//! Windows SDDL security descriptor builder for named pipe servers.

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::core::PCWSTR;

use crate::error::PlatformError;

/// SDDL granting Full Control to SYSTEM and Built-in Administrators, and
/// Read/Write access to Authenticated Users so the non-admin UI and `nmctl`
/// can connect.
pub const PIPE_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)";

/// RAII wrapper owning a Win32 `SECURITY_ATTRIBUTES` and its heap-allocated
/// `SECURITY_DESCRIPTOR`.
pub struct SecurityAttributesGuard {
    sd: PSECURITY_DESCRIPTOR,
    attrs: SECURITY_ATTRIBUTES,
}

impl SecurityAttributesGuard {
    /// Parses `sddl` into a Windows `SECURITY_ATTRIBUTES` structure.
    pub fn from_sddl(sddl: &str) -> Result<Self, PlatformError> {
        let wide: Vec<u16> =
            sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .map_err(|err| {
                PlatformError::WinDivertOpen(format!(
                    "failed to build pipe security descriptor: {err}"
                ))
            })?;
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        Ok(Self { sd, attrs })
    }

    /// Returns a raw pointer suitable for Tokio's
    /// `ServerOptions::create_with_security_attributes_raw`.
    pub fn as_mut_ptr(&mut self) -> *mut c_void {
        (&mut self.attrs as *mut SECURITY_ATTRIBUTES).cast::<c_void>()
    }
}

impl Drop for SecurityAttributesGuard {
    fn drop(&mut self) {
        if !self.sd.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.sd.0)));
            }
        }
    }
}
