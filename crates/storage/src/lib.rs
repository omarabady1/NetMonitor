//! SQLite persistence layer for NetMonitor rules, settings, usage, and alerts.

pub mod error;
mod migrations;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use engine::policy::PolicySnapshot;
use parking_lot::Mutex;
use protocol::{
    AlertPeriod, AlertRule, AppKey, AppUsageSummary, GlobalLimit, Rule,
    Settings, UsageGranularity, UsagePoint, UsageReport,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub use error::StorageError;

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

    /// Accumulates per-application traffic bytes into the `usage_minute` table
    /// for `minute_ts_ms` inside a single transaction.
    pub fn record_usage_minute(
        &self,
        minute_ts_ms: u64,
        rows: &[(AppKey, String, u64, u64)],
    ) -> Result<(), StorageError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for (app_key, display_name, down, up) in rows {
            if *down == 0 && *up == 0 {
                continue;
            }
            let canonical = app_key.0.to_lowercase();
            let app_id =
                ensure_app(&tx, &canonical, display_name, minute_ts_ms)?;
            tx.execute(
                "INSERT INTO usage_minute (app_id, ts, bytes_down, bytes_up) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(app_id, ts) DO UPDATE SET \
                    bytes_down = bytes_down + excluded.bytes_down, \
                    bytes_up = bytes_up + excluded.bytes_up",
                params![app_id, minute_ts_ms as i64, *down as i64, *up as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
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
                 SET app_id = ?1, period = ?2, threshold_bytes = ?3, enabled = ?4 \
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
    use protocol::{SpeedUnit, ThemePreference};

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
}
