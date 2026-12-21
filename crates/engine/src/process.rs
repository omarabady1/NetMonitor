//! Process metadata types and platform-independent resolver trait.

use protocol::AppKey;

/// Resolved identity of a running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Canonical application grouping key.
    pub app_key: AppKey,
    /// Full executable path, when available.
    pub exe_path: Option<String>,
    /// Human-readable application display name.
    pub display_name: String,
}

impl ProcessInfo {
    /// Returns the [`ProcessInfo`] for the Windows System process (PID 4).
    pub fn system() -> Self {
        Self {
            app_key: AppKey::system(),
            exe_path: None,
            display_name: "System".to_string(),
        }
    }

    /// Returns the [`ProcessInfo`] for unattributed traffic (PID 0).
    pub fn unknown() -> Self {
        Self {
            app_key: AppKey::unknown(),
            exe_path: None,
            display_name: "Unknown".to_string(),
        }
    }
}

/// Resolves a process ID into application identity metadata.
pub trait ProcessResolver {
    /// Resolves `pid` to its [`ProcessInfo`].
    ///
    /// Implementations should map PID 4 to System and PID 0 to Unknown.
    fn resolve(&self, pid: u32) -> ProcessInfo;
}
