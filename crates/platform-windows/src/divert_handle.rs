//! Thread-safe RAII wrapper over raw WinDivert FFI handles for shaping.

use std::ffi::{CString, c_char, c_void};
use std::io;
use std::mem::MaybeUninit;

use windivert_sys::address::WINDIVERT_ADDRESS;
use windivert_sys::{
    WinDivertFlags, WinDivertLayer, WinDivertParam, WinDivertShutdownMode,
};

use crate::error::PlatformError;

const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
const ERROR_NO_DATA: i32 = 232;

// Direct C ABI bindings to WinDivert.dll (linked via windivert-sys), avoiding
// the older windows 0.48 HANDLE type used internally by windivert-sys.
unsafe extern "C" {
    fn WinDivertOpen(
        filter: *const c_char,
        layer: WinDivertLayer,
        priority: i16,
        flags: WinDivertFlags,
    ) -> *mut c_void;

    fn WinDivertRecv(
        handle: *mut c_void,
        packet: *mut c_void,
        packet_len: u32,
        recv_len: *mut u32,
        addr: *mut WINDIVERT_ADDRESS,
    ) -> i32;

    fn WinDivertSend(
        handle: *mut c_void,
        packet: *const c_void,
        packet_len: u32,
        send_len: *mut u32,
        addr: *const WINDIVERT_ADDRESS,
    ) -> i32;

    fn WinDivertShutdown(
        handle: *mut c_void,
        how: WinDivertShutdownMode,
    ) -> i32;

    fn WinDivertClose(handle: *mut c_void) -> i32;

    fn WinDivertSetParam(
        handle: *mut c_void,
        param: WinDivertParam,
        value: u64,
    ) -> i32;
}

pub(crate) struct DivertHandle {
    raw: *mut c_void,
}

// SAFETY: WinDivert handles support concurrent Recv, Send, and Shutdown calls
// from separate threads; WinDivertClose only executes in Drop when the last
// Arc reference is released.
unsafe impl Send for DivertHandle {}
unsafe impl Sync for DivertHandle {}

impl DivertHandle {
    pub(crate) fn open(
        filter: &str,
        layer: WinDivertLayer,
        priority: i16,
        flags: WinDivertFlags,
    ) -> Result<Self, PlatformError> {
        let c_filter = CString::new(filter)
            .map_err(|err| PlatformError::WinDivertOpen(err.to_string()))?;
        let raw =
            unsafe { WinDivertOpen(c_filter.as_ptr(), layer, priority, flags) };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(map_raw_open_error(io::Error::last_os_error()));
        }
        Ok(Self { raw })
    }

    pub(crate) fn set_param(
        &self,
        param: WinDivertParam,
        value: u64,
    ) -> io::Result<()> {
        let ok = unsafe { WinDivertSetParam(self.raw, param, value) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn recv(
        &self,
        buf: &mut [u8],
    ) -> io::Result<(usize, WINDIVERT_ADDRESS)> {
        let mut recv_len = 0u32;
        let mut addr = MaybeUninit::<WINDIVERT_ADDRESS>::uninit();
        let ok = unsafe {
            WinDivertRecv(
                self.raw,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
                &mut recv_len,
                addr.as_mut_ptr(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: WinDivertRecv returned non-zero and initialized `addr`.
        Ok((recv_len as usize, unsafe { addr.assume_init() }))
    }

    pub(crate) fn send(
        &self,
        data: &[u8],
        addr: &WINDIVERT_ADDRESS,
    ) -> io::Result<u32> {
        let mut send_len = 0u32;
        let ok = unsafe {
            WinDivertSend(
                self.raw,
                data.as_ptr().cast::<c_void>(),
                data.len() as u32,
                &mut send_len,
                addr,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(send_len)
    }

    pub(crate) fn shutdown_recv(&self) {
        unsafe {
            WinDivertShutdown(self.raw, WinDivertShutdownMode::Recv);
        }
    }
}

impl Drop for DivertHandle {
    fn drop(&mut self) {
        unsafe {
            WinDivertClose(self.raw);
        }
    }
}

pub(crate) fn is_no_data(err: &io::Error) -> bool {
    err.raw_os_error() == Some(ERROR_NO_DATA)
}

fn map_raw_open_error(err: io::Error) -> PlatformError {
    match err.raw_os_error() {
        Some(2) => PlatformError::DriverFilesMissing,
        Some(5) => PlatformError::AccessDenied,
        _ => PlatformError::WinDivertOpen(err.to_string()),
    }
}
