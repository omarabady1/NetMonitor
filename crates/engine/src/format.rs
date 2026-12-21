//! Human-readable formatting helpers for network rates and byte counts.

const KIB: f64 = 1024.0;
const MIB: f64 = KIB * 1024.0;
const GIB: f64 = MIB * 1024.0;

/// Formats a byte rate using base-1024 units (`B/s`, `KB/s`, `MB/s`, `GB/s`).
pub fn format_speed(bytes_per_sec: u64) -> String {
    let value = bytes_per_sec as f64;
    if value >= GIB {
        format!("{:.2} GB/s", value / GIB)
    } else if value >= MIB {
        format!("{:.2} MB/s", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KB/s", value / KIB)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

/// Formats a byte total using base-1024 units (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GB", value / GIB)
    } else if value >= MIB {
        format!("{:.2} MB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_speed_across_units() {
        assert_eq!(format_speed(0), "0 B/s");
        assert_eq!(format_speed(512), "512 B/s");
        assert_eq!(format_speed(1024), "1.0 KB/s");
        assert_eq!(format_speed(1536), "1.5 KB/s");
        assert_eq!(format_speed(1024 * 1024), "1.00 MB/s");
        assert_eq!(format_speed(1024 * 1024 * 1024), "1.00 GB/s");
    }

    #[test]
    fn formats_bytes_across_units() {
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MB");
    }
}
