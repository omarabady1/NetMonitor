//! Versioned SQLite schema migrations.

use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

use crate::error::StorageError;

const INITIAL_SCHEMA: &str = r"
CREATE TABLE apps (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    exe_path TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    first_seen INTEGER NOT NULL
);

CREATE TABLE rules (
    app_id INTEGER PRIMARY KEY REFERENCES apps(id) ON DELETE CASCADE,
    down_limit_bps INTEGER,
    up_limit_bps INTEGER,
    blocked INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL
);

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE usage_minute (
    app_id INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
    ts INTEGER NOT NULL,
    bytes_down INTEGER NOT NULL DEFAULT 0,
    bytes_up INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (app_id, ts)
);

CREATE TABLE usage_hour (
    app_id INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
    ts INTEGER NOT NULL,
    bytes_down INTEGER NOT NULL DEFAULT 0,
    bytes_up INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (app_id, ts)
);

CREATE TABLE usage_day (
    app_id INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
    ts INTEGER NOT NULL,
    bytes_down INTEGER NOT NULL DEFAULT 0,
    bytes_up INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (app_id, ts)
);

CREATE TABLE alerts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id INTEGER REFERENCES apps(id) ON DELETE CASCADE,
    period TEXT NOT NULL,
    threshold_bytes INTEGER NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_fired_period TEXT
);

CREATE INDEX idx_usage_minute_ts ON usage_minute(ts);
CREATE INDEX idx_usage_hour_ts ON usage_hour(ts);
CREATE INDEX idx_usage_day_ts ON usage_day(ts);
";

const BACKFILL_ROLLUPS: &str = r"
INSERT INTO usage_hour (app_id, ts, bytes_down, bytes_up)
SELECT app_id, (ts / 3600000) * 3600000, SUM(bytes_down), SUM(bytes_up)
FROM usage_minute
GROUP BY app_id, (ts / 3600000) * 3600000
ON CONFLICT(app_id, ts) DO UPDATE SET
    bytes_down = MAX(usage_hour.bytes_down, excluded.bytes_down),
    bytes_up = MAX(usage_hour.bytes_up, excluded.bytes_up);

INSERT INTO usage_day (app_id, ts, bytes_down, bytes_up)
SELECT app_id, (ts / 86400000) * 86400000, SUM(bytes_down), SUM(bytes_up)
FROM usage_hour
GROUP BY app_id, (ts / 86400000) * 86400000
ON CONFLICT(app_id, ts) DO UPDATE SET
    bytes_down = MAX(usage_day.bytes_down, excluded.bytes_down),
    bytes_up = MAX(usage_day.bytes_up, excluded.bytes_up);
";

/// Applies all pending schema migrations to `conn`.
pub(crate) fn apply(conn: &mut Connection) -> Result<(), StorageError> {
    let migrations =
        Migrations::new(vec![M::up(INITIAL_SCHEMA), M::up(BACKFILL_ROLLUPS)]);
    migrations.to_latest(conn)?;
    Ok(())
}
