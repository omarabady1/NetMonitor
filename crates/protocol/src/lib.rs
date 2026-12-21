//! Shared domain types and IPC protocol definitions for NetMonitor.

use serde::{Deserialize, Serialize};

/// Canonical identifier for an application.
///
/// Typically a lowercased full executable path, or one of the special keys
/// `"system"`, `"unknown"`, or `"name:<exe>"`.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub struct AppKey(pub String);

impl AppKey {
    /// Special key for the Windows System process (PID 4).
    pub const SYSTEM: &'static str = "system";

    /// Special key for traffic that cannot be attributed to a process.
    pub const UNKNOWN: &'static str = "unknown";

    /// Creates an [`AppKey`] from a full executable path by lowercasing it.
    pub fn from_exe_path(path: &str) -> Self {
        Self(path.to_lowercase())
    }

    /// Creates an [`AppKey`] from an executable file name when the full path
    /// is unavailable.
    pub fn from_name(name: &str) -> Self {
        Self(format!("name:{}", name.to_lowercase()))
    }

    /// Returns the special `"system"` key.
    pub fn system() -> Self {
        Self(Self::SYSTEM.to_string())
    }

    /// Returns the special `"unknown"` key.
    pub fn unknown() -> Self {
        Self(Self::UNKNOWN.to_string())
    }

    /// Returns the underlying string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Direction of network traffic relative to this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    /// Inbound traffic arriving at this host.
    Download,
    /// Outbound traffic leaving this host.
    Upload,
}

/// Per-application bandwidth limiting or blocking rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// Canonical application identifier this rule targets.
    pub app_key: AppKey,
    /// Optional download speed limit in bytes per second.
    #[serde(default)]
    pub down_limit_bps: Option<u64>,
    /// Optional upload speed limit in bytes per second.
    #[serde(default)]
    pub up_limit_bps: Option<u64>,
    /// When `true`, all traffic for this application is dropped.
    #[serde(default)]
    pub blocked: bool,
    /// Whether this rule is currently active.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// Machine-wide bandwidth caps applied across all applications.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
pub struct GlobalLimit {
    /// Optional total download speed limit in bytes per second.
    #[serde(default)]
    pub down_limit_bps: Option<u64>,
    /// Optional total upload speed limit in bytes per second.
    #[serde(default)]
    pub up_limit_bps: Option<u64>,
}

/// Per-application live speed and cumulative session statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppTraffic {
    /// Canonical application identifier.
    pub app_key: AppKey,
    /// Human-readable display name for the application.
    pub display_name: String,
    /// Full executable path, when available.
    pub exe_path: Option<String>,
    /// Current download rate in bytes per second.
    pub down_bps: u64,
    /// Current upload rate in bytes per second.
    pub up_bps: u64,
    /// Total downloaded bytes observed in this session.
    pub session_down: u64,
    /// Total uploaded bytes observed in this session.
    pub session_up: u64,
    /// Process IDs associated with this application in the current tick.
    pub pids: Vec<u32>,
}

/// Point-in-time network activity snapshot across all applications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Unix timestamp in milliseconds when the snapshot was taken.
    pub timestamp_ms: u64,
    /// Aggregate download rate in bytes per second.
    pub total_down_bps: u64,
    /// Aggregate upload rate in bytes per second.
    pub total_up_bps: u64,
    /// Per-application traffic entries.
    pub apps: Vec<AppTraffic>,
}
