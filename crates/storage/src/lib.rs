//! SQLite persistence layer for NetMonitor rules, settings, usage, and alerts.

pub mod error;
mod migrations;
mod time_util;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use engine::policy::PolicySnapshot;
use parking_lot::Mutex;
use protocol::{
    AlertFiredEvent, AlertPeriod, AlertRule, AppKey, AppUsageSummary,
    GlobalLimit, Rule, Settings, UsageGranularity, UsagePoint, UsageReport,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use error::StorageError;
use time_util::{MS_PER_DAY, alert_period_window, floor_day, floor_hour};

/// Row counts removed during a usage retention pruning pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneStats {
    /// Expired rows deleted from `usage_minute`.
    pub deleted_minutes: usize,
    /// Expired rows deleted from `usage_hour`.
    pub deleted_hours: usize,
}

const KEY_GLOBAL_LIMIT: &str = "global_limit";
const KEY_PAUSED: &str = "paused";
const KEY_SETTINGS: &str = "app_settings";

/// Thread-safe SQLite repository backing the NetMonitor service.
pub struct Storage {
    conn: Mutex<Connection>,
}

impl Storage {
    /// Opens (or creates) the SQLite database at `path` and runs migrations.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(path)?;
        configure_connection(&mut conn)?;
        migrations::apply(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Opens an in-memory SQLite database with all migrations applied.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let mut conn = Connection::open_in_memory()?;
        configure_connection(&mut conn)?;
        migrations::apply(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Loads the complete persisted [`PolicySnapshot`] (rules, global limits,
    /// and pause state).
    pub fn load_policy(&self) -> Result<PolicySnapshot, StorageError> {
        let conn = self.conn.lock();
        let paused: bool =
            read_json_setting(&conn, KEY_PAUSED)?.unwrap_or(false);
        let global: GlobalLimit =
            read_json_setting(&conn, KEY_GLOBAL_LIMIT)?.unwrap_or_default();

        let mut stmt = conn.prepare(
            "SELECT a.exe_path, r.down_limit_bps, r.up_limit_bps, \
                    r.blocked, r.enabled \
             FROM rules r \
             JOIN apps a ON a.id = r.app_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let exe_path: String = row.get(0)?;
            let down: Option<i64> = row.get(1)?;
            let up: Option<i64> = row.get(2)?;
            let blocked: i64 = row.get(3)?;
            let enabled: i64 = row.get(4)?;
            Ok(Rule {
                app_key: AppKey(exe_path.to_lowercase()),
                down_limit_bps: down.and_then(|v| u64::try_from(v).ok()),
                up_limit_bps: up.and_then(|v| u64::try_from(v).ok()),
                blocked: blocked != 0,
                enabled: enabled != 0,
            })
        })?;

        let mut rules = HashMap::new();
        for item in rows {
            let rule = item?;
            rules.insert(rule.app_key.clone(), rule);
        }
        Ok(PolicySnapshot {
            paused,
            global,
            rules,
        })
    }

    /// Creates or updates a per-application [`Rule`].
    pub fn upsert_rule(
        &self,
        rule: &Rule,
        display_name: Option<&str>,
        now_ms: u64,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        let canonical = rule.app_key.0.to_lowercase();
        let fallback_name = display_name
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_display_name(&canonical));
        let app_id = ensure_app(&conn, &canonical, &fallback_name, now_ms)?;

        conn.execute(
            "INSERT INTO rules \
                (app_id, down_limit_bps, up_limit_bps, blocked, enabled, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(app_id) DO UPDATE SET \
                down_limit_bps = excluded.down_limit_bps, \
                up_limit_bps = excluded.up_limit_bps, \
                blocked = excluded.blocked, \
                enabled = excluded.enabled, \
                updated_at = excluded.updated_at",
            params![
                app_id,
                rule.down_limit_bps.map(|v| v as i64),
                rule.up_limit_bps.map(|v| v as i64),
                i64::from(rule.blocked),
                i64::from(rule.enabled),
                now_ms as i64,
            ],
        )?;
        Ok(())
    }

    /// Deletes a persisted per-application rule by [`AppKey`].
    pub fn remove_rule(&self, app_key: &AppKey) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        let canonical = app_key.0.to_lowercase();
        conn.execute(
            "DELETE FROM rules \
             WHERE app_id IN (SELECT id FROM apps WHERE exe_path = ?1)",
            params![canonical],
        )?;
        Ok(())
    }

    /// Persists the machine-wide [`GlobalLimit`].
    pub fn set_global_limit(
        &self,
        limit: GlobalLimit,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        write_json_setting(&conn, KEY_GLOBAL_LIMIT, &limit)
    }

    /// Persists the global pause state.
    pub fn set_paused(&self, paused: bool) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        write_json_setting(&conn, KEY_PAUSED, &paused)
    }

    /// Reads persisted user [`Settings`], returning defaults if unset.
    pub fn get_settings(&self) -> Result<Settings, StorageError> {
        let conn = self.conn.lock();
        Ok(read_json_setting(&conn, KEY_SETTINGS)?.unwrap_or_default())
    }

    /// Persists updated user [`Settings`].
    pub fn update_settings(
        &self,
        settings: &Settings,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        write_json_setting(&conn, KEY_SETTINGS, settings)
    }

    /// Accumulates per-application traffic bytes into `usage_minute`,
    /// `usage_hour`, and `usage_day` inside a single atomic transaction.
    pub fn record_usage_minute(
        &self,
        minute_ts_ms: u64,
        rows: &[(AppKey, String, u64, u64)],
    ) -> Result<(), StorageError> {
        if rows.is_empty() {
            return Ok(());
        }
        let hour_ts_ms = floor_hour(minute_ts_ms);
        let day_ts_ms = floor_day(minute_ts_ms);

        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for (app_key, display_name, down, up) in rows {
            if *down == 0 && *up == 0 {
                continue;
            }
            let canonical = app_key.0.to_lowercase();
            let app_id =
                ensure_app(&tx, &canonical, display_name, minute_ts_ms)?;
            upsert_usage_bucket(
                &tx,
                "usage_minute",
                app_id,
                minute_ts_ms,
                *down,
                *up,
            )?;
            upsert_usage_bucket(
                &tx,
                "usage_hour",
                app_id,
                hour_ts_ms,
                *down,
                *up,
            )?;
            upsert_usage_bucket(
                &tx,
                "usage_day",
                app_id,
                day_ts_ms,
                *down,
                *up,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Prunes expired `usage_minute` and `usage_hour` rows according to the
    /// configured retention windows while preserving `usage_day` indefinitely.
    pub fn prune_old_usage(
        &self,
        now_ms: u64,
        retention_minute_days: u32,
        retention_hour_days: u32,
    ) -> Result<PruneStats, StorageError> {
        let min_window =
            u64::from(retention_minute_days.max(1)).saturating_mul(MS_PER_DAY);
        let hour_window =
            u64::from(retention_hour_days.max(1)).saturating_mul(MS_PER_DAY);
        let minute_cutoff = now_ms.saturating_sub(min_window);
        let hour_cutoff = now_ms.saturating_sub(hour_window);

        let conn = self.conn.lock();
        let deleted_minutes = conn.execute(
            "DELETE FROM usage_minute WHERE ts < ?1",
            params![minute_cutoff as i64],
        )?;
        let deleted_hours = conn.execute(
            "DELETE FROM usage_hour WHERE ts < ?1",
            params![hour_cutoff as i64],
        )?;
        Ok(PruneStats {
            deleted_minutes,
            deleted_hours,
        })
    }

    /// Queries historical usage series and top-app breakdown over
    /// `[from_ms, to_ms]`.
    pub fn query_usage(
        &self,
        app_key: Option<&AppKey>,
        from_ms: u64,
        to_ms: u64,
        granularity: UsageGranularity,
    ) -> Result<UsageReport, StorageError> {
        let conn = self.conn.lock();
        let table = match granularity {
            UsageGranularity::Minute => "usage_minute",
            UsageGranularity::Hour => "usage_hour",
            UsageGranularity::Day => "usage_day",
        };
        let series = query_series(&conn, table, app_key, from_ms, to_ms)?;
        let top_apps = query_top_apps(&conn, table, app_key, from_ms, to_ms)?;
        Ok(UsageReport {
            granularity,
            series,
            top_apps,
        })
    }

    /// Returns all persisted [`AlertRule`] entries.
    pub fn list_alerts(&self) -> Result<Vec<AlertRule>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT al.id, a.exe_path, al.period, al.threshold_bytes, al.enabled \
             FROM alerts al \
             LEFT JOIN apps a ON a.id = al.app_id \
             ORDER BY al.id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            let exe_path: Option<String> = row.get(1)?;
            let period_str: String = row.get(2)?;
            let threshold: i64 = row.get(3)?;
            let enabled: i64 = row.get(4)?;
            Ok(AlertRule {
                id,
                app_key: exe_path.map(|p| AppKey(p.to_lowercase())),
                period: parse_alert_period(&period_str),
                threshold_bytes: u64::try_from(threshold).unwrap_or(0),
                enabled: enabled != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Inserts (`id == 0`) or updates an [`AlertRule`] and returns the saved
    /// record with its assigned ID.
    pub fn upsert_alert(
        &self,
        alert: &AlertRule,
        now_ms: u64,
    ) -> Result<AlertRule, StorageError> {
        let conn = self.conn.lock();
        let app_id = match &alert.app_key {
            Some(key) => {
                let canonical = key.0.to_lowercase();
                let name = default_display_name(&canonical);
                Some(ensure_app(&conn, &canonical, &name, now_ms)?)
            }
            None => None,
        };
        let period_str = alert_period_str(alert.period);
        let id = if alert.id <= 0 {
            conn.execute(
                "INSERT INTO alerts (app_id, period, threshold_bytes, enabled) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    app_id,
                    period_str,
                    alert.threshold_bytes as i64,
                    i64::from(alert.enabled),
                ],
            )?;
            conn.last_insert_rowid()
        } else {
            conn.execute(
                "UPDATE alerts \
                 SET app_id = ?1, \
                     period = ?2, \
                     threshold_bytes = ?3, \
                     enabled = ?4, \
                     last_fired_period = CASE \
                         WHEN app_id IS NOT ?1 \
                              OR period != ?2 \
                              OR threshold_bytes != ?3 \
                         THEN NULL \
                         ELSE last_fired_period \
                     END \
                 WHERE id = ?5",
                params![
                    app_id,
                    period_str,
                    alert.threshold_bytes as i64,
                    i64::from(alert.enabled),
                    alert.id,
                ],
            )?;
            alert.id
        };
        Ok(AlertRule {
            id,
            app_key: alert.app_key.as_ref().map(|k| AppKey(k.0.to_lowercase())),
            period: alert.period,
            threshold_bytes: alert.threshold_bytes,
            enabled: alert.enabled,
        })
    }

    /// Deletes an alert rule by identifier.
    pub fn delete_alert(&self, id: i64) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM alerts WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Evaluates all enabled alert rules against accumulated usage for the
    /// current period, marking newly triggered alerts so each fires at most
    /// once per period.
    pub fn evaluate_alerts(
        &self,
        now_ms: u64,
    ) -> Result<Vec<AlertFiredEvent>, StorageError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;

        let alerts = load_enabled_alerts(&tx)?;
        let mut fired = Vec::new();

        for row in alerts {
            if row.threshold_bytes == 0 {
                continue;
            }
            let (period_start_ms, period_key) =
                alert_period_window(row.period, now_ms);
            if row.last_fired_period.as_deref() == Some(period_key.as_str()) {
                continue;
            }
            let used_bytes =
                sum_usage_bytes(&tx, row.app_id, period_start_ms, now_ms)?;
            if used_bytes >= row.threshold_bytes {
                tx.execute(
                    "UPDATE alerts SET last_fired_period = ?1 WHERE id = ?2",
                    params![period_key, row.id],
                )?;
                fired.push(AlertFiredEvent {
                    alert_id: row.id,
                    app_key: row.exe_path.map(|p| AppKey(p.to_lowercase())),
                    display_name: row
                        .display_name
                        .unwrap_or_else(|| "Total".to_string()),
                    period: row.period,
                    used_bytes,
                    threshold_bytes: row.threshold_bytes,
                    timestamp_ms: now_ms,
                });
            }
        }

        tx.commit()?;
        Ok(fired)
    }
}

struct EnabledAlertRow {
    id: i64,
    app_id: Option<i64>,
    exe_path: Option<String>,
    display_name: Option<String>,
    period: AlertPeriod,
    threshold_bytes: u64,
    last_fired_period: Option<String>,
}

fn upsert_usage_bucket(
    conn: &Connection,
    table: &str,
    app_id: i64,
    ts_ms: u64,
    down: u64,
    up: u64,
) -> Result<(), StorageError> {
    let sql = format!(
        "INSERT INTO {table} (app_id, ts, bytes_down, bytes_up) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT(app_id, ts) DO UPDATE SET \
            bytes_down = bytes_down + excluded.bytes_down, \
            bytes_up = bytes_up + excluded.bytes_up"
    );
    conn.execute(&sql, params![app_id, ts_ms as i64, down as i64, up as i64])?;
    Ok(())
}

fn load_enabled_alerts(
    conn: &Connection,
) -> Result<Vec<EnabledAlertRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT al.id, al.app_id, a.exe_path, a.display_name, \
                al.period, al.threshold_bytes, al.last_fired_period \
         FROM alerts al \
         LEFT JOIN apps a ON a.id = al.app_id \
         WHERE al.enabled = 1 \
         ORDER BY al.id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let period_str: String = row.get(4)?;
        let threshold: i64 = row.get(5)?;
        Ok(EnabledAlertRow {
            id: row.get(0)?,
            app_id: row.get(1)?,
            exe_path: row.get(2)?,
            display_name: row.get(3)?,
            period: parse_alert_period(&period_str),
            threshold_bytes: u64::try_from(threshold).unwrap_or(0),
            last_fired_period: row.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn sum_usage_bytes(
    conn: &Connection,
    app_id: Option<i64>,
    from_ms: u64,
    to_ms: u64,
) -> Result<u64, StorageError> {
    let total: i64 = match app_id {
        Some(id) => conn.query_row(
            "SELECT COALESCE(SUM(bytes_down + bytes_up), 0) \
             FROM usage_day \
             WHERE app_id = ?1 AND ts >= ?2 AND ts <= ?3",
            params![id, from_ms as i64, to_ms as i64],
            |row| row.get(0),
        )?,
        None => conn.query_row(
            "SELECT COALESCE(SUM(bytes_down + bytes_up), 0) \
             FROM usage_day \
             WHERE ts >= ?1 AND ts <= ?2",
            params![from_ms as i64, to_ms as i64],
            |row| row.get(0),
        )?,
    };
    Ok(u64::try_from(total).unwrap_or(0))
}

fn configure_connection(conn: &mut Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;
    Ok(())
}

fn ensure_app(
    conn: &Connection,
    canonical_key: &str,
    display_name: &str,
    now_ms: u64,
) -> Result<i64, StorageError> {
    conn.execute(
        "INSERT INTO apps (exe_path, display_name, first_seen) \
         VALUES (?1, ?2, ?3) \
         ON CONFLICT(exe_path) DO UPDATE SET \
            display_name = CASE \
                WHEN excluded.display_name != '' THEN excluded.display_name \
                ELSE apps.display_name \
            END",
        params![canonical_key, display_name, now_ms as i64],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM apps WHERE exe_path = ?1",
        params![canonical_key],
        |row| row.get(0),
    )?;
    Ok(id)
}

fn read_json_setting<T: DeserializeOwned>(
    conn: &Connection,
    key: &str,
) -> Result<Option<T>, StorageError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    match raw {
        Some(text) => Ok(Some(serde_json::from_str(&text)?)),
        None => Ok(None),
    }
}

fn write_json_setting<T: Serialize>(
    conn: &Connection,
    key: &str,
    value: &T,
) -> Result<(), StorageError> {
    let text = serde_json::to_string(value)?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, text],
    )?;
    Ok(())
}

fn query_series(
    conn: &Connection,
    table: &str,
    app_key: Option<&AppKey>,
    from_ms: u64,
    to_ms: u64,
) -> Result<Vec<UsagePoint>, StorageError> {
    let mut points = Vec::new();
    if let Some(key) = app_key {
        let sql = format!(
            "SELECT u.ts, SUM(u.bytes_down), SUM(u.bytes_up) \
             FROM {table} u \
             JOIN apps a ON a.id = u.app_id \
             WHERE a.exe_path = ?1 AND u.ts >= ?2 AND u.ts <= ?3 \
             GROUP BY u.ts \
             ORDER BY u.ts ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![key.0.to_lowercase(), from_ms as i64, to_ms as i64],
            map_usage_point,
        )?;
        for row in rows {
            points.push(row?);
        }
    } else {
        let sql = format!(
            "SELECT ts, SUM(bytes_down), SUM(bytes_up) \
             FROM {table} \
             WHERE ts >= ?1 AND ts <= ?2 \
             GROUP BY ts \
             ORDER BY ts ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![from_ms as i64, to_ms as i64],
            map_usage_point,
        )?;
        for row in rows {
            points.push(row?);
        }
    }
    Ok(points)
}

fn query_top_apps(
    conn: &Connection,
    table: &str,
    app_key: Option<&AppKey>,
    from_ms: u64,
    to_ms: u64,
) -> Result<Vec<AppUsageSummary>, StorageError> {
    let mut out = Vec::new();
    if let Some(key) = app_key {
        let sql = format!(
            "SELECT a.exe_path, a.display_name, \
                    SUM(u.bytes_down), SUM(u.bytes_up) \
             FROM {table} u \
             JOIN apps a ON a.id = u.app_id \
             WHERE a.exe_path = ?1 AND u.ts >= ?2 AND u.ts <= ?3 \
             GROUP BY a.id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![key.0.to_lowercase(), from_ms as i64, to_ms as i64],
            map_app_summary,
        )?;
        for row in rows {
            out.push(row?);
        }
    } else {
        let sql = format!(
            "SELECT a.exe_path, a.display_name, \
                    SUM(u.bytes_down) AS down_sum, SUM(u.bytes_up) AS up_sum \
             FROM {table} u \
             JOIN apps a ON a.id = u.app_id \
             WHERE u.ts >= ?1 AND u.ts <= ?2 \
             GROUP BY a.id \
             ORDER BY (down_sum + up_sum) DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![from_ms as i64, to_ms as i64],
            map_app_summary,
        )?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

fn map_usage_point(row: &rusqlite::Row<'_>) -> rusqlite::Result<UsagePoint> {
    let ts: i64 = row.get(0)?;
    let down: i64 = row.get(1)?;
    let up: i64 = row.get(2)?;
    Ok(UsagePoint {
        timestamp_ms: u64::try_from(ts).unwrap_or(0),
        bytes_down: u64::try_from(down).unwrap_or(0),
        bytes_up: u64::try_from(up).unwrap_or(0),
    })
}

fn map_app_summary(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<AppUsageSummary> {
    let exe_path: String = row.get(0)?;
    let display_name: String = row.get(1)?;
    let down: i64 = row.get(2)?;
    let up: i64 = row.get(3)?;
    let is_special = exe_path == AppKey::SYSTEM
        || exe_path == AppKey::UNKNOWN
        || exe_path.starts_with("name:");
    Ok(AppUsageSummary {
        app_key: AppKey(exe_path.clone()),
        display_name,
        exe_path: (!is_special).then_some(exe_path),
        bytes_down: u64::try_from(down).unwrap_or(0),
        bytes_up: u64::try_from(up).unwrap_or(0),
    })
}

fn default_display_name(canonical: &str) -> String {
    if canonical == AppKey::SYSTEM {
        return "System".to_string();
    }
    if canonical == AppKey::UNKNOWN {
        return "Unknown".to_string();
    }
    Path::new(canonical)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(canonical)
        .to_string()
}

fn alert_period_str(period: AlertPeriod) -> &'static str {
    match period {
        AlertPeriod::Daily => "daily",
        AlertPeriod::Weekly => "weekly",
        AlertPeriod::Monthly => "monthly",
    }
}

fn parse_alert_period(raw: &str) -> AlertPeriod {
    match raw {
        "weekly" => AlertPeriod::Weekly,
        "monthly" => AlertPeriod::Monthly,
        _ => AlertPeriod::Daily,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{SpeedUnit, TaskbarDisplayMode, ThemePreference};

    #[test]
    fn rules_global_and_paused_persist_in_policy() {
        let store = Storage::open_in_memory().expect("open in memory");
        let rule = Rule {
            app_key: AppKey::from_exe_path(r"C:\Windows\System32\curl.exe"),
            down_limit_bps: Some(500_000),
            up_limit_bps: Some(100_000),
            blocked: false,
            enabled: true,
        };
        store
            .upsert_rule(&rule, Some("curl"), 1000)
            .expect("upsert rule");
        store
            .set_global_limit(GlobalLimit {
                down_limit_bps: Some(2_000_000),
                up_limit_bps: None,
            })
            .expect("set global");
        store.set_paused(true).expect("set paused");

        let policy = store.load_policy().expect("load policy");
        assert!(policy.paused);
        assert_eq!(policy.global.down_limit_bps, Some(2_000_000));
        assert_eq!(policy.rules.get(&rule.app_key), Some(&rule));

        store.remove_rule(&rule.app_key).expect("remove rule");
        let after = store.load_policy().expect("reload policy");
        assert!(after.rules.is_empty());
    }

    #[test]
    fn settings_round_trip() {
        let store = Storage::open_in_memory().expect("open");
        assert_eq!(
            store.get_settings().expect("defaults"),
            Settings::default()
        );

        let updated = Settings {
            theme: ThemePreference::Dark,
            speed_unit: SpeedUnit::BitsPerSec,
            retention_minute_days: 14,
            retention_hour_days: 180,
            start_with_windows: true,
            minimize_to_tray: false,
            show_taskbar_speed: false,
            taskbar_display_mode: TaskbarDisplayMode::DownloadAndUpload,
        };
        store.update_settings(&updated).expect("save settings");
        assert_eq!(store.get_settings().expect("reload"), updated);
    }

    #[test]
    fn minute_usage_accumulates_and_queries() {
        let store = Storage::open_in_memory().expect("open");
        let app_a = AppKey::from_exe_path(r"C:\a.exe");
        let app_b = AppKey::from_exe_path(r"C:\b.exe");

        store
            .record_usage_minute(
                60_000,
                &[
                    (app_a.clone(), "App A".to_string(), 1000, 200),
                    (app_b.clone(), "App B".to_string(), 500, 50),
                ],
            )
            .expect("first batch");
        store
            .record_usage_minute(
                60_000,
                &[(app_a.clone(), "App A".to_string(), 2000, 300)],
            )
            .expect("second batch");

        let report = store
            .query_usage(None, 0, 120_000, UsageGranularity::Minute)
            .expect("query total");
        assert_eq!(report.series.len(), 1);
        assert_eq!(report.series[0].bytes_down, 3500);
        assert_eq!(report.series[0].bytes_up, 550);
        assert_eq!(report.top_apps.len(), 2);
        assert_eq!(report.top_apps[0].app_key, app_a);
        assert_eq!(report.top_apps[0].bytes_down, 3000);
    }

    #[test]
    fn alerts_crud_works() {
        let store = Storage::open_in_memory().expect("open");
        let created = store
            .upsert_alert(
                &AlertRule {
                    id: 0,
                    app_key: None,
                    period: AlertPeriod::Daily,
                    threshold_bytes: 1_000_000_000,
                    enabled: true,
                },
                1000,
            )
            .expect("insert alert");
        assert!(created.id > 0);
        assert_eq!(store.list_alerts().expect("list").len(), 1);

        let updated = store
            .upsert_alert(
                &AlertRule {
                    enabled: false,
                    ..created
                },
                2000,
            )
            .expect("update alert");
        assert!(!updated.enabled);

        store.delete_alert(updated.id).expect("delete alert");
        assert!(store.list_alerts().expect("list empty").is_empty());
    }

    #[test]
    fn minute_usage_rolls_up_to_hour_and_day() {
        let store = Storage::open_in_memory().expect("open");
        let app = AppKey::from_exe_path(r"C:\app.exe");
        let base_day = 20_000 * MS_PER_DAY;

        store
            .record_usage_minute(
                base_day + 60_000,
                &[(app.clone(), "App".to_string(), 1_000, 200)],
            )
            .expect("first minute");
        store
            .record_usage_minute(
                base_day + 120_000,
                &[(app.clone(), "App".to_string(), 3_000, 400)],
            )
            .expect("second minute");
        store
            .record_usage_minute(
                base_day + 3_660_000,
                &[(app.clone(), "App".to_string(), 5_000, 600)],
            )
            .expect("next hour");

        let hourly = store
            .query_usage(
                None,
                base_day,
                base_day + MS_PER_DAY,
                UsageGranularity::Hour,
            )
            .expect("query hour");
        assert_eq!(hourly.series.len(), 2);
        assert_eq!(hourly.series[0].bytes_down, 4_000);
        assert_eq!(hourly.series[1].bytes_down, 5_000);

        let daily = store
            .query_usage(
                None,
                base_day,
                base_day + MS_PER_DAY,
                UsageGranularity::Day,
            )
            .expect("query day");
        assert_eq!(daily.series.len(), 1);
        assert_eq!(daily.series[0].bytes_down, 9_000);
        assert_eq!(daily.series[0].bytes_up, 1_200);
    }

    #[test]
    fn prune_old_usage_respects_retention_and_keeps_days() {
        let store = Storage::open_in_memory().expect("open");
        let app = AppKey::from_exe_path(r"C:\app.exe");
        let now_ms = 20_500 * MS_PER_DAY;
        let old_100d = now_ms - 100 * MS_PER_DAY;
        let old_10d = now_ms - 10 * MS_PER_DAY;
        let recent = now_ms - MS_PER_DAY;

        for ts in [old_100d, old_10d, recent] {
            store
                .record_usage_minute(
                    ts,
                    &[(app.clone(), "App".to_string(), 100, 50)],
                )
                .expect("record");
        }

        let stats = store.prune_old_usage(now_ms, 7, 90).expect("prune");
        assert_eq!(stats.deleted_minutes, 2);
        assert_eq!(stats.deleted_hours, 1);

        let mins = store
            .query_usage(None, 0, now_ms, UsageGranularity::Minute)
            .expect("mins");
        let hours = store
            .query_usage(None, 0, now_ms, UsageGranularity::Hour)
            .expect("hours");
        let days = store
            .query_usage(None, 0, now_ms, UsageGranularity::Day)
            .expect("days");
        assert_eq!(mins.series.len(), 1);
        assert_eq!(hours.series.len(), 2);
        assert_eq!(days.series.len(), 3);
    }

    #[test]
    fn evaluate_alerts_fires_once_per_period_and_re_arms() {
        let store = Storage::open_in_memory().expect("open");
        let app = AppKey::from_exe_path(r"C:\chrome.exe");
        let day1 = 20_500 * MS_PER_DAY + 3_600_000;
        let day2 = day1 + MS_PER_DAY;

        let alert = store
            .upsert_alert(
                &AlertRule {
                    id: 0,
                    app_key: Some(app.clone()),
                    period: AlertPeriod::Daily,
                    threshold_bytes: 1_000,
                    enabled: true,
                },
                day1,
            )
            .expect("create alert");

        store
            .record_usage_minute(
                day1,
                &[(app.clone(), "Chrome".to_string(), 600, 200)],
            )
            .expect("below threshold");
        assert!(store.evaluate_alerts(day1).expect("eval 1").is_empty());

        store
            .record_usage_minute(
                day1 + 60_000,
                &[(app.clone(), "Chrome".to_string(), 300, 0)],
            )
            .expect("cross threshold");
        let fired = store.evaluate_alerts(day1 + 60_000).expect("eval 2");
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].alert_id, alert.id);
        assert_eq!(fired[0].used_bytes, 1_100);
        assert_eq!(fired[0].display_name, "Chrome");

        // Second check in same day must not re-fire.
        assert!(
            store
                .evaluate_alerts(day1 + 120_000)
                .expect("eval 3")
                .is_empty()
        );

        // Next day crosses threshold again -> fires once more.
        store
            .record_usage_minute(
                day2,
                &[(app.clone(), "Chrome".to_string(), 1_500, 0)],
            )
            .expect("day 2 traffic");
        let fired_day2 = store.evaluate_alerts(day2).expect("eval day 2");
        assert_eq!(fired_day2.len(), 1);
        assert_eq!(fired_day2[0].used_bytes, 1_500);
    }
}
