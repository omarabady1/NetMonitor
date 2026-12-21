//! Shared async runtime loop for console and Windows service modes.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use engine::aggregator::RateAggregator;
use engine::format::{format_bytes, format_speed};
use engine::policy::PolicySnapshot;
use engine::process::ProcessResolver;
use platform_windows::Monitor;
use protocol::{AppKey, PIPE_NAME, Snapshot};
use storage::Storage;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::ipc;
use crate::rules_file::RulesWatcher;
use crate::state::{ServiceState, unix_now_ms};

/// Default SQLite database path.
pub const DEFAULT_DB_PATH: &str = r"C:\ProgramData\NetMonitor\netmonitor.db";

/// Default rotating log directory for Windows Service mode.
pub const DEFAULT_LOG_DIR: &str = r"C:\ProgramData\NetMonitor\logs";

const TOP_APPS_LIMIT: usize = 15;
const TICK_INTERVAL: Duration = Duration::from_secs(1);
const USAGE_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(3600);
const MS_PER_MINUTE: u64 = 60_000;

/// Configuration for running the NetMonitor service runtime.
pub struct RuntimeConfig {
    /// Path to the SQLite database file.
    pub db_path: PathBuf,
    /// Named-pipe endpoint path.
    pub pipe_name: String,
    /// Optional console-mode `rules.json` file override.
    pub rules_file: Option<PathBuf>,
    /// Optional console tick limit.
    pub max_ticks: Option<u64>,
    /// Whether to render the live table to stdout.
    pub render_console: bool,
    /// Plain output mode (append with timestamps instead of clearing screen).
    pub plain: bool,
}

impl RuntimeConfig {
    /// Default configuration for Windows Service mode.
    pub fn for_service() -> Self {
        Self {
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            pipe_name: PIPE_NAME.to_string(),
            rules_file: None,
            max_ticks: None,
            render_console: false,
            plain: false,
        }
    }
}

/// Runs the monitoring, shaping, SQLite persistence, and named-pipe IPC server
/// loop until `shutdown` becomes `true` or `max_ticks` is reached.
pub async fn run(
    config: RuntimeConfig,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let storage =
        Arc::new(Storage::open(&config.db_path).with_context(|| {
            format!("failed to open {}", config.db_path.display())
        })?);
    let monitor =
        Monitor::start().context("failed to start network monitor")?;

    let mut watcher = config.rules_file.map(RulesWatcher::new);
    let initial_policy = if let Some(w) = watcher.as_mut() {
        w.load_initial()
    } else {
        storage
            .load_policy()
            .context("failed to load saved policy")?
    };

    let state = Arc::new(ServiceState::new(
        Arc::clone(&storage),
        monitor,
        initial_policy,
    )?);
    state.run_retention_maintenance(unix_now_ms());

    let (ipc_stop_tx, ipc_stop_rx) = watch::channel(false);
    let ipc_state = Arc::clone(&state);
    let pipe_name = config.pipe_name.clone();
    let ipc_task = tokio::spawn(async move {
        if let Err(err) =
            ipc::run_server(pipe_name, ipc_state, ipc_stop_rx).await
        {
            warn!(error = %err, "IPC server exited with error");
        }
    });

    let resolver = state.resolver();
    let mut aggregator = RateAggregator::new();
    let mut usage_acc = MinuteAccumulator::new();
    let mut interval = tokio::time::interval(TICK_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.tick().await;

    let mut last_tick = Instant::now();
    let mut last_maintenance = Instant::now();
    let mut tick_count = 0u64;

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = interval.tick() => {
                if let Some(w) = watcher.as_mut()
                    && let Some(updated) = w.poll_change()
                    && let Err(err) = state.apply_external_policy(updated)
                {
                    warn!(error = %err.message, "failed to apply rules file");
                }

                let now = Instant::now();
                let elapsed = now.duration_since(last_tick);
                last_tick = now;
                let now_ms = unix_now_ms();

                let counters = state.take_counters();
                if usage_acc.record(
                    &counters,
                    resolver.as_ref(),
                    now_ms,
                    state.storage(),
                ) {
                    state.evaluate_alerts(now_ms);
                }

                if last_maintenance.elapsed() >= MAINTENANCE_INTERVAL {
                    state.run_retention_maintenance(now_ms);
                    last_maintenance = Instant::now();
                }

                let snapshot =
                    aggregator.tick(counters, elapsed, resolver.as_ref(), now_ms);
                state.publish_snapshot(snapshot.clone());

                if config.render_console {
                    let policy = state.policy();
                    render_snapshot(
                        &snapshot,
                        &policy,
                        state.is_shaping_active(),
                        config.plain,
                    )?;
                }

                tick_count += 1;
                if let Some(limit) = config.max_ticks
                    && tick_count >= limit
                {
                    break;
                }
            }
        }
    }

    usage_acc.flush(state.storage());
    let _ = ipc_stop_tx.send(true);
    let _ = ipc_task.await;
    info!("NetMonitor runtime stopped cleanly");
    Ok(())
}

struct MinuteAccumulator {
    bucket_ts_ms: u64,
    pending: HashMap<AppKey, (String, u64, u64)>,
    last_flush: Instant,
}

impl MinuteAccumulator {
    fn new() -> Self {
        Self {
            bucket_ts_ms: floor_minute(unix_now_ms()),
            pending: HashMap::new(),
            last_flush: Instant::now(),
        }
    }

    /// Records per-PID traffic and returns `true` if a flush to SQLite
    /// occurred during this tick.
    fn record(
        &mut self,
        per_pid: &HashMap<u32, (u64, u64)>,
        resolver: &dyn ProcessResolver,
        now_ms: u64,
        storage: &Storage,
    ) -> bool {
        let mut flushed = false;
        let minute = floor_minute(now_ms);
        if minute != self.bucket_ts_ms {
            flushed |= self.flush(storage);
            self.bucket_ts_ms = minute;
        }

        for (&pid, &(down, up)) in per_pid {
            if down == 0 && up == 0 {
                continue;
            }
            let info = resolver.resolve(pid);
            let entry = self
                .pending
                .entry(info.app_key)
                .or_insert_with(|| (info.display_name, 0, 0));
            entry.1 = entry.1.saturating_add(down);
            entry.2 = entry.2.saturating_add(up);
        }

        if self.last_flush.elapsed() >= USAGE_FLUSH_INTERVAL {
            flushed |= self.flush(storage);
        }
        flushed
    }

    fn flush(&mut self, storage: &Storage) -> bool {
        if self.pending.is_empty() {
            self.last_flush = Instant::now();
            return false;
        }
        let rows: Vec<(AppKey, String, u64, u64)> = self
            .pending
            .drain()
            .map(|(k, (name, down, up))| (k, name, down, up))
            .collect();
        let ok = match storage.record_usage_minute(self.bucket_ts_ms, &rows) {
            Ok(()) => true,
            Err(err) => {
                warn!(error = %err, "failed to flush per-minute usage to SQLite");
                false
            }
        };
        self.last_flush = Instant::now();
        ok
    }
}

fn floor_minute(ts_ms: u64) -> u64 {
    ts_ms - (ts_ms % MS_PER_MINUTE)
}

fn render_snapshot(
    snapshot: &Snapshot,
    policy: &PolicySnapshot,
    shaping_active: bool,
    plain: bool,
) -> Result<()> {
    let mut out = io::stdout().lock();
    if plain {
        writeln!(out, "=== tick ts={}ms ===", snapshot.timestamp_ms)?;
    } else {
        write!(out, "\x1B[2J\x1B[H")?;
    }

    let shaper_label = if policy.paused {
        "PAUSED"
    } else if shaping_active {
        "ACTIVE"
    } else {
        "OFF"
    };

    writeln!(
        out,
        "NetMonitor [Shaper: {}] | Down: {:>11} | Up: {:>11}",
        shaper_label,
        format_speed(snapshot.total_down_bps),
        format_speed(snapshot.total_up_bps),
    )?;
    writeln!(
        out,
        "{:<24} {:>11} {:>11} {:>10} {:>10}  {:<12} PIDs",
        "Application", "Down/s", "Up/s", "Sess Down", "Sess Up", "Limit"
    )?;
    writeln!(out, "{}", "-".repeat(92))?;

    for app in snapshot.apps.iter().take(TOP_APPS_LIMIT) {
        let name = truncate(&app.display_name, 24);
        let pids = format_pids(&app.pids);
        let limit = format_rule_tag(policy, &app.app_key);
        writeln!(
            out,
            "{:<24} {:>11} {:>11} {:>10} {:>10}  {:<12} {}",
            name,
            format_speed(app.down_bps),
            format_speed(app.up_bps),
            format_bytes(app.session_down),
            format_bytes(app.session_up),
            truncate(&limit, 12),
            pids,
        )?;
    }
    out.flush()?;
    Ok(())
}

fn format_rule_tag(policy: &PolicySnapshot, app_key: &AppKey) -> String {
    let Some(rule) = policy.rules.get(app_key).filter(|r| r.enabled) else {
        return "-".to_string();
    };
    if rule.blocked {
        return "BLOCKED".to_string();
    }
    match (rule.down_limit_bps, rule.up_limit_bps) {
        (Some(d), Some(u)) => {
            format!("D:{} U:{}", format_speed(d), format_speed(u))
        }
        (Some(d), None) => format!("D:{}", format_speed(d)),
        (None, Some(u)) => format!("U:{}", format_speed(u)),
        (None, None) => "-".to_string(),
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars >= 3 {
        let short: String = prefix.chars().take(max_chars - 3).collect();
        format!("{short}...")
    } else {
        prefix
    }
}

fn format_pids(pids: &[u32]) -> String {
    if pids.is_empty() {
        return "-".to_string();
    }
    let shown: Vec<String> =
        pids.iter().take(4).map(|p| p.to_string()).collect();
    if pids.len() > 4 {
        format!("{}, +{}", shown.join(","), pids.len() - 4)
    } else {
        shown.join(",")
    }
}
