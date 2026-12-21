//! Error types for Windows network monitoring.

use thiserror::Error;
use windivert::error::{WinDivertError, WinDivertOpenError};

/// Errors returned by the Windows monitoring backend.
#[derive(Debug, Error)]
pub enum PlatformError {
    /// WinDivert could not be opened because the process is not elevated.
    #[error("Administrator rights required to open WinDivert")]
    AccessDenied,
    /// `WinDivert.dll` or `WinDivert64.sys` could not be located.
    #[error(
        "WinDivert driver files missing (place WinDivert.dll and \
         WinDivert64.sys next to the executable)"
    )]
    DriverFilesMissing,
    /// Another WinDivert open failure occurred.
    #[error("failed to open WinDivert handle: {0}")]
    WinDivertOpen(String),
}

pub(crate) fn map_open_error(err: WinDivertError) -> PlatformError {
    match err {
        WinDivertError::Open(WinDivertOpenError::AccessDenied) => {
            PlatformError::AccessDenied
        }
        WinDivertError::Open(WinDivertOpenError::MissingSYS) => {
            PlatformError::DriverFilesMissing
        }
        WinDivertError::IOError(ref io) if io.raw_os_error() == Some(5) => {
            PlatformError::AccessDenied
        }
        WinDivertError::IOError(ref io) if io.raw_os_error() == Some(2) => {
            PlatformError::DriverFilesMissing
        }
        other => PlatformError::WinDivertOpen(other.to_string()),
    }
}
