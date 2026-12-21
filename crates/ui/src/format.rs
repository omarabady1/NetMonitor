//! Formatting and parsing helpers for speeds, byte totals, and limit inputs.

use std::path::Path;

use protocol::{AlertPeriod, AppKey, SpeedUnit};

const KIB: f64 = 1024.0;
const MIB: f64 = KIB * 1024.0;
const GIB: f64 = MIB * 1024.0;

/// Formats a byte rate using either Bytes/s (base 1024) or Bits/s (base 1000).
pub fn format_speed(bytes_per_sec: u64, unit: SpeedUnit) -> String {
    match unit {
        SpeedUnit::BitsPerSec => {
            let bits = (bytes_per_sec as f64) * 8.0;
            if bits >= 1_000_000_000.0 {
                format!("{:.2} Gbps", bits / 1_000_000_000.0)
            } else if bits >= 1_000_000.0 {
                format!("{:.2} Mbps", bits / 1_000_000.0)
            } else if bits >= 1_000.0 {
                format!("{:.1} Kbps", bits / 1_000.0)
            } else {
                format!("{} bps", bits.round() as u64)
            }
        }
        SpeedUnit::BytesPerSec => {
            let v = bytes_per_sec as f64;
            if v >= GIB {
                format!("{:.2} GB/s", v / GIB)
            } else if v >= MIB {
                format!("{:.2} MB/s", v / MIB)
            } else if v >= KIB {
                format!("{:.1} KB/s", v / KIB)
            } else {
                format!("{bytes_per_sec} B/s")
            }
        }
    }
}

/// Formats a byte rate compactly for the narrow Windows taskbar widget,
/// matching TrafficMonitor's short format (starting at `0.0 K/s` / `0.0 Kb/s`,
/// never showing raw `B/s`).
pub fn format_speed_compact(bytes_per_sec: u64, unit: SpeedUnit) -> String {
    match unit {
        SpeedUnit::BitsPerSec => {
            let bits = (bytes_per_sec as f64) * 8.0;
            if bits >= 1_000_000_000.0 {
                format!("{:.2} Gb/s", bits / 1_000_000_000.0)
            } else if bits >= 1_000_000.0 {
                format!("{:.1} Mb/s", bits / 1_000_000.0)
            } else if bits >= 10_000.0 {
                format!("{:.0} Kb/s", bits / 1_000.0)
            } else {
                format!("{:.1} Kb/s", bits / 1_000.0)
            }
        }
        SpeedUnit::BytesPerSec => {
            let v = bytes_per_sec as f64;
            if v >= 1000.0 * MIB {
                format!("{:.2} G/s", v / GIB)
            } else if v >= 1000.0 * KIB {
                format!("{:.1} M/s", v / MIB)
            } else if v >= 10.0 * KIB {
                format!("{:.0} K/s", v / KIB)
            } else {
                format!("{:.1} K/s", v / KIB)
            }
        }
    }
}

/// Formats cumulative byte totals using base-1024 units.
pub fn format_bytes(bytes: u64) -> String {
    engine::format::format_bytes(bytes)
}

/// Splits an optional bytes/s limit into `(value_text, unit_index)` where
/// `0 = KB/s` and `1 = MB/s`.
pub fn split_limit_for_input(bytes_per_sec: Option<u64>) -> (String, i32) {
    let Some(bps) = bytes_per_sec.filter(|&v| v > 0) else {
        return (String::new(), 0);
    };
    if (bps as f64) >= MIB {
        let mb = (bps as f64) / MIB;
        (trim_float(mb, 2), 1)
    } else {
        let kb = (bps as f64) / KIB;
        (trim_float(kb, 1), 0)
    }
}

/// Parses a numeric string and unit index (`0 = KB/s`, `1 = MB/s`) into
/// bytes/s. Empty or non-positive values return `None` (unlimited).
pub fn parse_limit_input(raw: &str, unit_index: i32) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: f64 = trimmed.parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let factor = if unit_index == 1 { MIB } else { KIB };
    Some((val * factor).round() as u64)
}

/// Parses a numeric string and unit index (`0 = MB`, `1 = GB`) into bytes.
/// Empty or non-positive values return `None`.
pub fn parse_bytes_threshold(raw: &str, unit_index: i32) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: f64 = trimmed.parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let factor = if unit_index == 1 { GIB } else { MIB };
    Some((val * factor).round() as u64)
}

/// Human-readable label for an [`AlertPeriod`].
pub fn format_alert_period(period: AlertPeriod) -> &'static str {
    match period {
        AlertPeriod::Daily => "Daily",
        AlertPeriod::Weekly => "Weekly",
        AlertPeriod::Monthly => "Monthly",
    }
}

/// Formats a Unix millisecond timestamp as `HH:MM:SS UTC`.
pub fn format_utc_hms(ts_ms: u64) -> String {
    let secs_in_day = (ts_ms / 1_000) % 86_400;
    let h = secs_in_day / 3_600;
    let m = (secs_in_day % 3_600) / 60;
    let s = secs_in_day % 60;
    format!("{h:02}:{m:02}:{s:02} UTC")
}

/// Derives a readable fallback application name from a canonical [`AppKey`].
pub fn display_name_from_key(app_key: &str) -> String {
    if app_key == AppKey::SYSTEM {
        return "System".to_string();
    }
    if app_key == AppKey::UNKNOWN {
        return "Unknown".to_string();
    }
    let stripped = app_key.strip_prefix("name:").unwrap_or(app_key);
    Path::new(stripped)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(stripped)
        .to_string()
}

fn trim_float(value: f64, decimals: usize) -> String {
    let s = format!("{value:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_and_bits_per_second() {
        assert_eq!(format_speed(0, SpeedUnit::BytesPerSec), "0 B/s");
        assert_eq!(format_speed(1024, SpeedUnit::BytesPerSec), "1.0 KB/s");
        assert_eq!(
            format_speed(1_048_576, SpeedUnit::BytesPerSec),
            "1.00 MB/s"
        );
        assert_eq!(format_speed(125_000, SpeedUnit::BitsPerSec), "1.00 Mbps");
        assert_eq!(format_speed(500, SpeedUnit::BitsPerSec), "4.0 Kbps");
    }

    #[test]
    fn parses_and_splits_limit_inputs() {
        assert_eq!(parse_limit_input("500", 0), Some(512_000));
        assert_eq!(parse_limit_input("1.5", 1), Some(1_572_864));
        assert_eq!(parse_limit_input("", 0), None);
        assert_eq!(split_limit_for_input(Some(1_048_576)), ("1".into(), 1));
        assert_eq!(split_limit_for_input(Some(512_000)), ("500".into(), 0));
    }

    #[test]
    fn parses_byte_thresholds_and_formats_time() {
        assert_eq!(parse_bytes_threshold("500", 0), Some(524_288_000));
        assert_eq!(parse_bytes_threshold("2", 1), Some(2_147_483_648));
        assert_eq!(parse_bytes_threshold("0", 0), None);
        assert_eq!(format_utc_hms(3_661_000), "01:01:01 UTC");
    }

    #[test]
    fn formats_compact_taskbar_speeds() {
        assert_eq!(format_speed_compact(0, SpeedUnit::BytesPerSec), "0.0 K/s");
        assert_eq!(
            format_speed_compact(410, SpeedUnit::BytesPerSec),
            "0.4 K/s"
        );
        assert_eq!(
            format_speed_compact(2970, SpeedUnit::BytesPerSec),
            "2.9 K/s"
        );
        assert_eq!(
            format_speed_compact(25_600, SpeedUnit::BytesPerSec),
            "25 K/s"
        );
        assert_eq!(
            format_speed_compact(3_500_000, SpeedUnit::BytesPerSec),
            "3.3 M/s"
        );
        assert_eq!(format_speed_compact(0, SpeedUnit::BitsPerSec), "0.0 Kb/s");
        assert_eq!(
            format_speed_compact(125_000, SpeedUnit::BitsPerSec),
            "1.0 Mb/s"
        );
    }
}
