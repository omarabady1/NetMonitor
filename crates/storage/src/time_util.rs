//! UTC calendar and bucket alignment helpers for usage rollups and alerts.

use protocol::AlertPeriod;

/// Milliseconds in one hour.
pub(crate) const MS_PER_HOUR: u64 = 3_600_000;

/// Milliseconds in one UTC day.
pub(crate) const MS_PER_DAY: u64 = 86_400_000;

/// Floors a Unix millisecond timestamp to the start of its UTC hour.
pub(crate) fn floor_hour(ts_ms: u64) -> u64 {
    ts_ms - (ts_ms % MS_PER_HOUR)
}

/// Floors a Unix millisecond timestamp to the start of its UTC day.
pub(crate) fn floor_day(ts_ms: u64) -> u64 {
    ts_ms - (ts_ms % MS_PER_DAY)
}

/// Computes the inclusive UTC start timestamp (ms) and deduplication key for
/// an [`AlertPeriod`] containing `now_ms`.
pub(crate) fn alert_period_window(
    period: AlertPeriod,
    now_ms: u64,
) -> (u64, String) {
    let days = (now_ms / MS_PER_DAY) as i64;
    match period {
        AlertPeriod::Daily => {
            let (y, m, d) = civil_from_days(days);
            let start_ms = (days as u64).saturating_mul(MS_PER_DAY);
            (start_ms, format!("daily:{y:04}-{m:02}-{d:02}"))
        }
        AlertPeriod::Weekly => {
            // 1970-01-01 was Thursday (index 3 when Monday = 0).
            let weekday_mon0 = (days + 3).rem_euclid(7);
            let week_start_days = days - weekday_mon0;
            let (y, m, d) = civil_from_days(week_start_days);
            let start_ms =
                u64::try_from(week_start_days).unwrap_or(0) * MS_PER_DAY;
            (start_ms, format!("weekly:{y:04}-{m:02}-{d:02}"))
        }
        AlertPeriod::Monthly => {
            let (y, m, _) = civil_from_days(days);
            let month_start_days = days_from_civil(y, m, 1);
            let start_ms =
                u64::try_from(month_start_days).unwrap_or(0) * MS_PER_DAY;
            (start_ms, format!("monthly:{y:04}-{m:02}"))
        }
    }
}

/// Howard Hinnant's civil-from-days algorithm: converts days since 1970-01-01
/// to `(year, month 1..=12, day 1..=31)`.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Inverse of [`civil_from_days`]: converts `(year, month, day)` to days since
/// 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_round_trips_key_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(1970, 1, 1), 0);

        let leap = days_from_civil(2024, 2, 29);
        assert_eq!(civil_from_days(leap), (2024, 2, 29));
        assert_eq!(civil_from_days(leap + 1), (2024, 3, 1));

        let dec21 = days_from_civil(2026, 12, 21);
        assert_eq!(civil_from_days(dec21), (2026, 12, 21));
    }

    #[test]
    fn alert_period_windows_align_to_utc_boundaries() {
        // 2026-12-23 is a Wednesday; Monday of that week is 2026-12-21.
        let wed_days = days_from_civil(2026, 12, 23) as u64;
        let now_ms = wed_days * MS_PER_DAY + 15 * MS_PER_HOUR;

        let (day_start, day_key) =
            alert_period_window(AlertPeriod::Daily, now_ms);
        assert_eq!(day_start, wed_days * MS_PER_DAY);
        assert_eq!(day_key, "daily:2026-12-23");

        let mon_days = days_from_civil(2026, 12, 21) as u64;
        let (week_start, week_key) =
            alert_period_window(AlertPeriod::Weekly, now_ms);
        assert_eq!(week_start, mon_days * MS_PER_DAY);
        assert_eq!(week_key, "weekly:2026-12-21");

        let month_days = days_from_civil(2026, 12, 1) as u64;
        let (month_start, month_key) =
            alert_period_window(AlertPeriod::Monthly, now_ms);
        assert_eq!(month_start, month_days * MS_PER_DAY);
        assert_eq!(month_key, "monthly:2026-12");
    }
}
