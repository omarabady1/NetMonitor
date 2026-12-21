//! Shared domain types and IPC protocol definitions for NetMonitor.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Current named-pipe IPC protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Windows named-pipe endpoint exposed by `netmonitor-service`.
pub const PIPE_NAME: &str = r"\\.\pipe\netmonitor";

/// Maximum JSON IPC frame payload length in bytes (4 MiB).
pub const MAX_IPC_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Canonical identifier for an application.
///
/// Typically a lowercased full executable path, or one of the special keys
/// `"system"`, `"unknown"`, or `"name:<exe>"`.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    TS,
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
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS,
)]
pub enum Direction {
    /// Inbound traffic arriving at this host.
    Download,
    /// Outbound traffic leaving this host.
    Upload,
}

/// Per-application bandwidth limiting or blocking rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Rule {
    /// Canonical application identifier this rule targets.
    pub app_key: AppKey,
    /// Optional download speed limit in bytes per second.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub down_limit_bps: Option<u64>,
    /// Optional upload speed limit in bytes per second.
    #[serde(default)]
    #[ts(type = "number | null")]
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
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS,
)]
pub struct GlobalLimit {
    /// Optional total download speed limit in bytes per second.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub down_limit_bps: Option<u64>,
    /// Optional total upload speed limit in bytes per second.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub up_limit_bps: Option<u64>,
}

/// Per-application live speed and cumulative session statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppTraffic {
    /// Canonical application identifier.
    pub app_key: AppKey,
    /// Human-readable display name for the application.
    pub display_name: String,
    /// Full executable path, when available.
    pub exe_path: Option<String>,
    /// Current download rate in bytes per second.
    #[ts(type = "number")]
    pub down_bps: u64,
    /// Current upload rate in bytes per second.
    #[ts(type = "number")]
    pub up_bps: u64,
    /// Total downloaded bytes observed in this session.
    #[ts(type = "number")]
    pub session_down: u64,
    /// Total uploaded bytes observed in this session.
    #[ts(type = "number")]
    pub session_up: u64,
    /// Process IDs associated with this application in the current tick.
    pub pids: Vec<u32>,
}

/// Point-in-time network activity snapshot across all applications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Snapshot {
    /// Unix timestamp in milliseconds when the snapshot was taken.
    #[ts(type = "number")]
    pub timestamp_ms: u64,
    /// Aggregate download rate in bytes per second.
    #[ts(type = "number")]
    pub total_down_bps: u64,
    /// Aggregate upload rate in bytes per second.
    #[ts(type = "number")]
    pub total_up_bps: u64,
    /// Per-application traffic entries.
    pub apps: Vec<AppTraffic>,
}

/// Time granularity for historical usage queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub enum UsageGranularity {
    /// Per-minute buckets.
    Minute,
    /// Per-hour buckets.
    Hour,
    /// Per-day buckets.
    Day,
}

/// Single time bucket in a historical usage series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsagePoint {
    /// Bucket start Unix timestamp in milliseconds.
    #[ts(type = "number")]
    pub timestamp_ms: u64,
    /// Total downloaded bytes in this bucket.
    #[ts(type = "number")]
    pub bytes_down: u64,
    /// Total uploaded bytes in this bucket.
    #[ts(type = "number")]
    pub bytes_up: u64,
}

/// Aggregate historical usage for a single application over a queried range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AppUsageSummary {
    /// Canonical application identifier.
    pub app_key: AppKey,
    /// Display name recorded for the application.
    pub display_name: String,
    /// Full executable path, when known.
    pub exe_path: Option<String>,
    /// Total downloaded bytes in the queried window.
    #[ts(type = "number")]
    pub bytes_down: u64,
    /// Total uploaded bytes in the queried window.
    #[ts(type = "number")]
    pub bytes_up: u64,
}

/// Historical usage query response containing a time series and top apps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UsageReport {
    /// Granularity of the returned time series.
    pub granularity: UsageGranularity,
    /// Ordered usage buckets over the queried time range.
    pub series: Vec<UsagePoint>,
    /// Applications sorted by total bytes transferred in the queried range.
    pub top_apps: Vec<AppUsageSummary>,
}

/// UI color theme preference.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS,
)]
pub enum ThemePreference {
    /// Follow the Windows system setting.
    #[default]
    System,
    /// Always use dark mode.
    Dark,
    /// Always use light mode.
    Light,
}

/// Display unit preference for network transfer rates.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS,
)]
pub enum SpeedUnit {
    /// Bytes per second (KB/s, MB/s).
    #[default]
    BytesPerSec,
    /// Bits per second (Kbps, Mbps).
    BitsPerSec,
}

/// Display mode for the embedded Windows taskbar speed meter.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS,
)]
pub enum TaskbarDisplayMode {
    /// Show live download speed on a single compact line.
    #[default]
    DownloadOnly,
    /// Show live download and upload speeds on two compact lines.
    DownloadAndUpload,
}

/// Persistent user-configurable application settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Settings {
    /// Visual theme preference.
    #[serde(default)]
    pub theme: ThemePreference,
    /// Rate display unit preference.
    #[serde(default)]
    pub speed_unit: SpeedUnit,
    /// Days to retain per-minute usage detail.
    #[serde(default = "default_minute_days")]
    pub retention_minute_days: u32,
    /// Days to retain per-hour usage detail.
    #[serde(default = "default_hour_days")]
    pub retention_hour_days: u32,
    /// Whether the UI should launch automatically at Windows sign-in.
    #[serde(default)]
    pub start_with_windows: bool,
    /// Whether closing the UI window hides it to the system tray.
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    /// Whether to display a live speed readout in the Windows taskbar.
    #[serde(default = "default_true")]
    pub show_taskbar_speed: bool,
    /// Display mode for the embedded Windows taskbar speed readout.
    #[serde(default)]
    pub taskbar_display_mode: TaskbarDisplayMode,
}

fn default_minute_days() -> u32 {
    7
}

fn default_hour_days() -> u32 {
    90
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            speed_unit: SpeedUnit::BytesPerSec,
            retention_minute_days: default_minute_days(),
            retention_hour_days: default_hour_days(),
            start_with_windows: false,
            minimize_to_tray: true,
            show_taskbar_speed: true,
            taskbar_display_mode: TaskbarDisplayMode::DownloadOnly,
        }
    }
}

/// Time window over which a data-usage alert threshold is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub enum AlertPeriod {
    /// Calendar day (UTC).
    Daily,
    /// Calendar week.
    Weekly,
    /// Calendar month.
    Monthly,
}

/// User-configured data usage threshold alert rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AlertRule {
    /// Database identifier (`0` when creating a new alert).
    #[ts(type = "number")]
    pub id: i64,
    /// Target application, or `None` for total machine usage.
    pub app_key: Option<AppKey>,
    /// Evaluation period.
    pub period: AlertPeriod,
    /// Combined download + upload byte threshold that triggers the alert.
    #[ts(type = "number")]
    pub threshold_bytes: u64,
    /// Whether this alert rule is active.
    pub enabled: bool,
}

/// Event emitted when an [`AlertRule`] crosses its threshold for a period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AlertFiredEvent {
    /// Identifier of the triggered alert rule.
    #[ts(type = "number")]
    pub alert_id: i64,
    /// Target application, or `None` for total machine usage.
    pub app_key: Option<AppKey>,
    /// Display name of the app, or `"Total"` for global alerts.
    pub display_name: String,
    /// Evaluation period.
    pub period: AlertPeriod,
    /// Bytes observed so far in the period.
    #[ts(type = "number")]
    pub used_bytes: u64,
    /// Configured threshold in bytes.
    #[ts(type = "number")]
    pub threshold_bytes: u64,
    /// Unix timestamp in milliseconds when the alert fired.
    #[ts(type = "number")]
    pub timestamp_ms: u64,
}

/// Summary of the background service's current runtime state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ServiceStatus {
    /// Service crate version string.
    pub version: String,
    /// IPC protocol version.
    pub protocol_version: u32,
    /// Whether shaping is globally paused.
    pub paused: bool,
    /// Whether the WinDivert intercepting shaper handle is currently open.
    pub shaping_active: bool,
    /// Number of stored per-app rules.
    pub rule_count: usize,
    /// Current global bandwidth limits.
    pub global_limit: GlobalLimit,
}

/// Structured error returned for a failed IPC request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApiError {
    /// Machine-readable error code (e.g. `"invalid_protocol"`, `"storage"`).
    pub code: String,
    /// Human-readable error description.
    pub message: String,
}

/// Client-to-service IPC frame message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "data")]
pub enum ClientMessage {
    /// Mandatory initial handshake sent by every client upon connecting.
    Hello {
        /// Client protocol version.
        protocol_version: u32,
    },
    /// Tagged request expecting a matching [`ServerMessage::Response`].
    Request {
        /// Client-chosen correlation identifier.
        #[ts(type = "number")]
        id: u64,
        /// Request operation and arguments.
        payload: RequestPayload,
    },
}

/// Request operations accepted by `netmonitor-service`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "op", content = "args")]
pub enum RequestPayload {
    /// Queries current service state and policy summary.
    GetStatus,
    /// Returns the most recent live traffic snapshot.
    GetSnapshot,
    /// Subscribes this connection to live [`ServerEvent`] broadcasts.
    Subscribe,
    /// Lists all saved per-app rules, global limits, and pause state.
    ListRules,
    /// Creates or updates a per-app rule.
    SetRule {
        /// Rule to persist and activate.
        rule: Rule,
    },
    /// Deletes a per-app rule by canonical [`AppKey`].
    RemoveRule {
        /// Target application key.
        app_key: AppKey,
    },
    /// Updates the global download/upload speed limits.
    SetGlobalLimit {
        /// New global limits.
        limit: GlobalLimit,
    },
    /// Globally pauses or resumes all traffic shaping.
    SetPaused {
        /// `true` to pause all shaping, `false` to resume.
        paused: bool,
    },
    /// Queries historical usage totals over a time range.
    GetUsage {
        /// Optional app filter (`None` queries total usage).
        app_key: Option<AppKey>,
        /// Inclusive range start in Unix milliseconds.
        #[ts(type = "number")]
        from_ms: u64,
        /// Inclusive range end in Unix milliseconds.
        #[ts(type = "number")]
        to_ms: u64,
        /// Bucket granularity.
        granularity: UsageGranularity,
    },
    /// Reads persisted application settings.
    GetSettings,
    /// Persists updated application settings.
    UpdateSettings {
        /// Updated settings payload.
        settings: Settings,
    },
    /// Lists all configured usage alert rules.
    ListAlerts,
    /// Creates or updates a usage alert rule.
    SetAlert {
        /// Alert rule definition (`id == 0` inserts a new alert).
        alert: AlertRule,
    },
    /// Deletes a usage alert rule by identifier.
    DeleteAlert {
        /// Alert rule identifier.
        #[ts(type = "number")]
        id: i64,
    },
}

/// Success payload carried inside [`ServerMessage::Response`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "value")]
pub enum ResponseData {
    /// Handshake acknowledgment returned in response to [`ClientMessage::Hello`].
    HelloAck {
        /// Negotiated protocol version.
        protocol_version: u32,
        /// Service version string.
        server_version: String,
    },
    /// Service status response.
    Status(ServiceStatus),
    /// Latest live traffic snapshot.
    Snapshot(Snapshot),
    /// Subscription confirmed.
    Subscribed,
    /// Full rule set and global shaping state.
    Rules {
        /// Global bandwidth limits.
        global: GlobalLimit,
        /// Whether shaping is globally paused.
        paused: bool,
        /// Persisted per-application rules.
        rules: Vec<Rule>,
    },
    /// Historical usage report.
    Usage(UsageReport),
    /// Persisted user settings.
    Settings(Settings),
    /// Configured usage alert rules.
    Alerts(Vec<AlertRule>),
    /// Single created or updated alert rule.
    Alert(AlertRule),
    /// Generic success acknowledgment.
    Ack,
}

/// Asynchronous server-to-client broadcast event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "event", content = "data")]
pub enum ServerEvent {
    /// 1 Hz live traffic snapshot.
    Tick(Snapshot),
    /// Emitted whenever rules, global limits, or pause state change.
    RulesChanged {
        /// Global bandwidth limits.
        global: GlobalLimit,
        /// Whether shaping is globally paused.
        paused: bool,
        /// Updated list of per-app rules.
        rules: Vec<Rule>,
    },
    /// Emitted when a usage alert crosses its threshold.
    AlertFired(AlertFiredEvent),
    /// Emitted when service runtime status changes.
    ServiceState(ServiceStatus),
}

/// Service-to-client IPC frame message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "data")]
pub enum ServerMessage {
    /// Response correlated to a client request (`id == 0` for `Hello`).
    Response {
        /// Request correlation identifier.
        #[ts(type = "number")]
        id: u64,
        /// Operation result.
        result: Result<ResponseData, ApiError>,
    },
    /// Pushed broadcast event for subscribed clients.
    Event(ServerEvent),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_and_server_messages_round_trip_json() {
        let req = ClientMessage::Request {
            id: 7,
            payload: RequestPayload::SetRule {
                rule: Rule {
                    app_key: AppKey::from_exe_path(r"C:\curl.exe"),
                    down_limit_bps: Some(1_048_576),
                    up_limit_bps: None,
                    blocked: false,
                    enabled: true,
                },
            },
        };
        let raw = serde_json::to_string(&req).expect("serialize request");
        let back: ClientMessage =
            serde_json::from_str(&raw).expect("deserialize request");
        assert_eq!(req, back);

        let resp = ServerMessage::Response {
            id: 7,
            result: Ok(ResponseData::Ack),
        };
        let raw_resp =
            serde_json::to_string(&resp).expect("serialize response");
        let back_resp: ServerMessage =
            serde_json::from_str(&raw_resp).expect("deserialize response");
        assert_eq!(resp, back_resp);
    }

    #[test]
    fn ts_rs_generates_typescript_definitions() {
        let cfg = ts_rs::Config::default();
        let client_ts = ClientMessage::decl(&cfg);
        let server_ts = ServerMessage::decl(&cfg);
        assert!(client_ts.contains("Hello"));
        assert!(server_ts.contains("Response"));
        assert!(server_ts.contains("Event"));
    }

    #[test]
    fn settings_deserializes_legacy_json_with_taskbar_defaults() {
        let legacy = r#"{"theme":"Dark","speed_unit":"BytesPerSec"}"#;
        let parsed: Settings =
            serde_json::from_str(legacy).expect("parse legacy settings");
        assert!(parsed.show_taskbar_speed);
        assert_eq!(
            parsed.taskbar_display_mode,
            TaskbarDisplayMode::DownloadOnly
        );
    }
}
