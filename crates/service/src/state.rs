//! Shared mutable service state coordinating storage, shaper, and IPC.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use engine::policy::PolicySnapshot;
use parking_lot::RwLock;
use platform_windows::{MonitorHandle, WindowsProcessResolver};
use protocol::{
    AlertRule, ApiError, AppKey, GlobalLimit, PROTOCOL_VERSION, Rule,
    ServerEvent, ServiceStatus, Settings, Snapshot, UsageGranularity,
    UsageReport,
};
use storage::Storage;
use tokio::sync::broadcast;
use tracing::{info, warn};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Core state shared across the tick loop and all IPC client tasks.
pub struct ServiceState {
    storage: Arc<Storage>,
    monitor: MonitorHandle,
    policy: RwLock<PolicySnapshot>,
    latest_snapshot: RwLock<Snapshot>,
    known_names: RwLock<HashMap<AppKey, String>>,
    events_tx: broadcast::Sender<ServerEvent>,
}

impl ServiceState {
    /// Creates a new [`ServiceState`] and activates `initial_policy`.
    pub fn new(
        storage: Arc<Storage>,
        monitor: MonitorHandle,
        initial_policy: PolicySnapshot,
    ) -> anyhow::Result<Self> {
        monitor.apply_policy(initial_policy.clone())?;
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let empty = Snapshot {
            timestamp_ms: unix_now_ms(),
            total_down_bps: 0,
            total_up_bps: 0,
            apps: Vec::new(),
        };
        Ok(Self {
            storage,
            monitor,
            policy: RwLock::new(initial_policy),
            latest_snapshot: RwLock::new(empty),
            known_names: RwLock::new(HashMap::new()),
            events_tx,
        })
    }

    /// Returns the shared process resolver from the monitoring session.
    pub fn resolver(&self) -> Arc<WindowsProcessResolver> {
        self.monitor.resolver()
    }

    /// Drains accumulated per-PID byte counters since the last tick.
    pub fn take_counters(&self) -> HashMap<u32, (u64, u64)> {
        self.monitor.take_counters()
    }

    /// Returns a reference to the backing SQLite [`Storage`].
    pub fn storage(&self) -> &Arc<Storage> {
        &self.storage
    }

    /// Returns a snapshot of the current [`PolicySnapshot`].
    pub fn policy(&self) -> PolicySnapshot {
        self.policy.read().clone()
    }

    /// Returns `true` if the WinDivert intercepting shaper handle is open.
    pub fn is_shaping_active(&self) -> bool {
        self.monitor.is_shaping_active()
    }

    /// Returns a summary of the service's current runtime status.
    pub fn status(&self) -> ServiceStatus {
        let policy = self.policy.read();
        ServiceStatus {
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
            paused: policy.paused,
            shaping_active: self.monitor.is_shaping_active(),
            rule_count: policy.rules.len(),
            global_limit: policy.global,
        }
    }

    /// Returns the most recent live traffic [`Snapshot`].
    pub fn latest_snapshot(&self) -> Snapshot {
        self.latest_snapshot.read().clone()
    }

    /// Lists current global limit, pause state, and sorted per-app rules.
    pub fn list_rules(&self) -> (GlobalLimit, bool, Vec<Rule>) {
        let policy = self.policy.read();
        let mut rules: Vec<Rule> = policy.rules.values().cloned().collect();
        rules.sort_by(|a, b| a.app_key.cmp(&b.app_key));
        (policy.global, policy.paused, rules)
    }

    /// Persists and activates a per-application [`Rule`].
    pub fn set_rule(&self, mut rule: Rule) -> Result<(), ApiError> {
        rule.app_key = AppKey(rule.app_key.0.to_lowercase());
        let display_name = self.known_names.read().get(&rule.app_key).cloned();
        self.storage
            .upsert_rule(&rule, display_name.as_deref(), unix_now_ms())
            .map_err(storage_err)?;

        let updated_policy = {
            let mut policy = self.policy.write();
            policy.rules.insert(rule.app_key.clone(), rule);
            policy.clone()
        };
        self.apply_and_broadcast(updated_policy)
    }

    /// Removes a persisted per-application rule and updates the shaper.
    pub fn remove_rule(&self, app_key: &AppKey) -> Result<(), ApiError> {
        let key = AppKey(app_key.0.to_lowercase());
        self.storage.remove_rule(&key).map_err(storage_err)?;

        let updated_policy = {
            let mut policy = self.policy.write();
            policy.rules.remove(&key);
            policy.clone()
        };
        self.apply_and_broadcast(updated_policy)
    }

    /// Persists and activates new global bandwidth limits.
    pub fn set_global_limit(&self, limit: GlobalLimit) -> Result<(), ApiError> {
        self.storage.set_global_limit(limit).map_err(storage_err)?;

        let updated_policy = {
            let mut policy = self.policy.write();
            policy.global = limit;
            policy.clone()
        };
        self.apply_and_broadcast(updated_policy)
    }

    /// Persists and applies the global shaping pause flag.
    pub fn set_paused(&self, paused: bool) -> Result<(), ApiError> {
        self.storage.set_paused(paused).map_err(storage_err)?;

        let updated_policy = {
            let mut policy = self.policy.write();
            policy.paused = paused;
            policy.clone()
        };
        self.apply_and_broadcast(updated_policy)
    }

    /// Replaces the in-memory policy from an external source (e.g. `rules.json`
    /// in console mode) without overwriting SQLite.
    pub fn apply_external_policy(
        &self,
        policy: PolicySnapshot,
    ) -> Result<(), ApiError> {
        *self.policy.write() = policy.clone();
        self.apply_and_broadcast(policy)
    }

    /// Queries historical usage from SQLite.
    pub fn query_usage(
        &self,
        app_key: Option<&AppKey>,
        from_ms: u64,
        to_ms: u64,
        granularity: UsageGranularity,
    ) -> Result<UsageReport, ApiError> {
        self.storage
            .query_usage(app_key, from_ms, to_ms, granularity)
            .map_err(storage_err)
    }

    /// Reads persisted user settings.
    pub fn get_settings(&self) -> Result<Settings, ApiError> {
        self.storage.get_settings().map_err(storage_err)
    }

    /// Persists updated user settings.
    pub fn update_settings(&self, settings: &Settings) -> Result<(), ApiError> {
        self.storage.update_settings(settings).map_err(storage_err)
    }

    /// Lists all configured usage alert rules.
    pub fn list_alerts(&self) -> Result<Vec<AlertRule>, ApiError> {
        self.storage.list_alerts().map_err(storage_err)
    }

    /// Inserts or updates a usage alert rule and evaluates alerts immediately
    /// if the saved rule is enabled.
    pub fn set_alert(&self, alert: &AlertRule) -> Result<AlertRule, ApiError> {
        let now_ms = unix_now_ms();
        let saved = self
            .storage
            .upsert_alert(alert, now_ms)
            .map_err(storage_err)?;
        if saved.enabled {
            self.evaluate_alerts(now_ms);
        }
        Ok(saved)
    }

    /// Deletes a usage alert rule.
    pub fn delete_alert(&self, id: i64) -> Result<(), ApiError> {
        self.storage.delete_alert(id).map_err(storage_err)
    }

    /// Evaluates enabled usage alerts against SQLite totals and broadcasts
    /// [`ServerEvent::AlertFired`] for each newly crossed threshold.
    pub fn evaluate_alerts(&self, now_ms: u64) {
        match self.storage.evaluate_alerts(now_ms) {
            Ok(fired) => {
                for event in fired {
                    info!(
                        alert_id = event.alert_id,
                        target = %event.display_name,
                        used_bytes = event.used_bytes,
                        threshold_bytes = event.threshold_bytes,
                        "usage alert triggered"
                    );
                    let _ = self.events_tx.send(ServerEvent::AlertFired(event));
                }
            }
            Err(err) => {
                warn!(error = %err, "failed to evaluate usage alerts");
            }
        }
    }

    /// Prunes expired per-minute and per-hour usage buckets using the user's
    /// configured retention settings.
    pub fn run_retention_maintenance(&self, now_ms: u64) {
        let settings = match self.storage.get_settings() {
            Ok(s) => s,
            Err(err) => {
                warn!(error = %err, "failed to read settings for pruning");
                return;
            }
        };
        match self.storage.prune_old_usage(
            now_ms,
            settings.retention_minute_days,
            settings.retention_hour_days,
        ) {
            Ok(stats)
                if stats.deleted_minutes > 0 || stats.deleted_hours > 0 =>
            {
                info!(
                    deleted_minutes = stats.deleted_minutes,
                    deleted_hours = stats.deleted_hours,
                    "pruned expired usage history buckets"
                );
            }
            Ok(_) => {}
            Err(err) => {
                warn!(error = %err, "failed to prune expired usage buckets");
            }
        }
    }

    /// Subscribes to live [`ServerEvent`] broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
    }

    /// Records the latest 1 Hz snapshot and broadcasts it to subscribers.
    pub fn publish_snapshot(&self, snapshot: Snapshot) {
        {
            let mut names = self.known_names.write();
            for app in &snapshot.apps {
                names.insert(app.app_key.clone(), app.display_name.clone());
            }
        }
        *self.latest_snapshot.write() = snapshot.clone();
        let _ = self.events_tx.send(ServerEvent::Tick(snapshot));
    }

    fn apply_and_broadcast(
        &self,
        policy: PolicySnapshot,
    ) -> Result<(), ApiError> {
        self.monitor.apply_policy(policy).map_err(|err| ApiError {
            code: "shaper".to_string(),
            message: err.to_string(),
        })?;
        let (global, paused, rules) = self.list_rules();
        let _ = self.events_tx.send(ServerEvent::RulesChanged {
            global,
            paused,
            rules,
        });
        let _ = self
            .events_tx
            .send(ServerEvent::ServiceState(self.status()));
        Ok(())
    }
}

fn storage_err(err: storage::StorageError) -> ApiError {
    ApiError {
        code: "storage".to_string(),
        message: err.to_string(),
    }
}

/// Returns the current Unix timestamp in milliseconds.
pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
