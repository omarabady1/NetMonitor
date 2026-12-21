//! Rate aggregation, per-app grouping, and rolling history buffers.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::Duration;

use protocol::{AppKey, AppTraffic, Snapshot};

use crate::process::{ProcessInfo, ProcessResolver};

/// Maximum number of 1-second samples retained in each history ring buffer.
pub const HISTORY_CAPACITY: usize = 300;

/// Single point in a rate history series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RatePoint {
    /// Unix timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Download rate in bytes per second.
    pub down_bps: u64,
    /// Upload rate in bytes per second.
    pub up_bps: u64,
}

#[derive(Debug)]
struct AppState {
    info: ProcessInfo,
    session_down: u64,
    session_up: u64,
    history: Option<VecDeque<RatePoint>>,
    idle_ticks: usize,
}

struct TickBucket {
    info: ProcessInfo,
    down_bytes: u64,
    up_bytes: u64,
    pids: BTreeSet<u32>,
}

/// Aggregates per-PID byte deltas into per-app speeds, totals, and history.
#[derive(Debug, Default)]
pub struct RateAggregator {
    total_history: VecDeque<RatePoint>,
    apps: HashMap<AppKey, AppState>,
}

impl RateAggregator {
    /// Creates an empty [`RateAggregator`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Processes one tick of byte counters and returns a [`Snapshot`].
    pub fn tick(
        &mut self,
        per_pid_bytes: HashMap<u32, (u64, u64)>,
        elapsed: Duration,
        resolver: &dyn ProcessResolver,
        now_ms: u64,
    ) -> Snapshot {
        let grouped = group_by_app(per_pid_bytes, resolver);
        let secs = elapsed.as_secs_f64();
        let mut total_down_bps = 0u64;
        let mut total_up_bps = 0u64;

        for (key, bucket) in &grouped {
            let down_bps = bytes_to_bps(bucket.down_bytes, secs);
            let up_bps = bytes_to_bps(bucket.up_bytes, secs);
            total_down_bps = total_down_bps.saturating_add(down_bps);
            total_up_bps = total_up_bps.saturating_add(up_bps);

            self.record_active(
                key,
                bucket,
                RatePoint {
                    timestamp_ms: now_ms,
                    down_bps,
                    up_bps,
                },
            );
        }

        self.advance_idle(&grouped, now_ms);
        push_capped(
            &mut self.total_history,
            RatePoint {
                timestamp_ms: now_ms,
                down_bps: total_down_bps,
                up_bps: total_up_bps,
            },
        );

        let apps = self.build_app_list(&grouped, secs);
        Snapshot {
            timestamp_ms: now_ms,
            total_down_bps,
            total_up_bps,
            apps,
        }
    }

    /// Returns the total traffic rate history ring buffer.
    pub fn total_history(&self) -> &VecDeque<RatePoint> {
        &self.total_history
    }

    /// Returns the rate history ring buffer for a specific application, if
    /// still retained.
    pub fn app_history(&self, key: &AppKey) -> Option<&VecDeque<RatePoint>> {
        self.apps.get(key).and_then(|state| state.history.as_ref())
    }

    fn record_active(
        &mut self,
        key: &AppKey,
        bucket: &TickBucket,
        point: RatePoint,
    ) {
        let state = self.apps.entry(key.clone()).or_insert_with(|| AppState {
            info: bucket.info.clone(),
            session_down: 0,
            session_up: 0,
            history: Some(VecDeque::with_capacity(HISTORY_CAPACITY)),
            idle_ticks: 0,
        });
        state.info = bucket.info.clone();
        state.session_down =
            state.session_down.saturating_add(bucket.down_bytes);
        state.session_up = state.session_up.saturating_add(bucket.up_bytes);
        state.idle_ticks = 0;
        let history = state
            .history
            .get_or_insert_with(|| VecDeque::with_capacity(HISTORY_CAPACITY));
        push_capped(history, point);
    }

    fn advance_idle(
        &mut self,
        active: &HashMap<AppKey, TickBucket>,
        now_ms: u64,
    ) {
        let zero = RatePoint {
            timestamp_ms: now_ms,
            down_bps: 0,
            up_bps: 0,
        };
        for (key, state) in &mut self.apps {
            if active.contains_key(key) {
                continue;
            }
            state.idle_ticks = state.idle_ticks.saturating_add(1);
            if state.idle_ticks >= HISTORY_CAPACITY {
                state.history = None;
            } else if let Some(history) = &mut state.history {
                push_capped(history, zero);
            }
        }
    }

    fn build_app_list(
        &self,
        active: &HashMap<AppKey, TickBucket>,
        secs: f64,
    ) -> Vec<AppTraffic> {
        let mut list: Vec<AppTraffic> = self
            .apps
            .iter()
            .map(|(key, state)| {
                let (down_bps, up_bps, pids) = match active.get(key) {
                    Some(b) => (
                        bytes_to_bps(b.down_bytes, secs),
                        bytes_to_bps(b.up_bytes, secs),
                        b.pids.iter().copied().collect(),
                    ),
                    None => (0, 0, Vec::new()),
                };
                AppTraffic {
                    app_key: key.clone(),
                    display_name: state.info.display_name.clone(),
                    exe_path: state.info.exe_path.clone(),
                    down_bps,
                    up_bps,
                    session_down: state.session_down,
                    session_up: state.session_up,
                    pids,
                }
            })
            .collect();

        list.sort_by(|a, b| {
            let rate_cmp = b
                .down_bps
                .saturating_add(b.up_bps)
                .cmp(&a.down_bps.saturating_add(a.up_bps));
            let sess_cmp = b
                .session_down
                .saturating_add(b.session_up)
                .cmp(&a.session_down.saturating_add(a.session_up));
            rate_cmp
                .then(sess_cmp)
                .then_with(|| a.app_key.cmp(&b.app_key))
        });
        list
    }
}

fn group_by_app(
    per_pid_bytes: HashMap<u32, (u64, u64)>,
    resolver: &dyn ProcessResolver,
) -> HashMap<AppKey, TickBucket> {
    let mut grouped: HashMap<AppKey, TickBucket> = HashMap::new();
    for (pid, (down, up)) in per_pid_bytes {
        if down == 0 && up == 0 {
            continue;
        }
        let info = resolver.resolve(pid);
        let bucket =
            grouped
                .entry(info.app_key.clone())
                .or_insert_with(|| TickBucket {
                    info,
                    down_bytes: 0,
                    up_bytes: 0,
                    pids: BTreeSet::new(),
                });
        bucket.down_bytes = bucket.down_bytes.saturating_add(down);
        bucket.up_bytes = bucket.up_bytes.saturating_add(up);
        if pid != 0 {
            bucket.pids.insert(pid);
        }
    }
    grouped
}

fn bytes_to_bps(bytes: u64, secs: f64) -> u64 {
    if secs <= 0.0 {
        return 0;
    }
    (bytes as f64 / secs).round() as u64
}

fn push_capped(buf: &mut VecDeque<RatePoint>, point: RatePoint) {
    if buf.len() == HISTORY_CAPACITY {
        buf.pop_front();
    }
    buf.push_back(point);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeResolver(HashMap<u32, ProcessInfo>);

    impl ProcessResolver for FakeResolver {
        fn resolve(&self, pid: u32) -> ProcessInfo {
            if pid == 4 {
                return ProcessInfo::system();
            }
            if pid == 0 {
                return ProcessInfo::unknown();
            }
            self.0
                .get(&pid)
                .cloned()
                .unwrap_or_else(ProcessInfo::unknown)
        }
    }

    #[test]
    fn merges_multiple_pids_for_same_app_and_scales_by_elapsed() {
        let chrome_path = r"C:\Program Files\Google\Chrome\chrome.exe";
        let chrome_info = ProcessInfo {
            app_key: AppKey::from_exe_path(chrome_path),
            exe_path: Some(chrome_path.to_string()),
            display_name: "Google Chrome".to_string(),
        };
        let mut map = HashMap::new();
        map.insert(100, chrome_info.clone());
        map.insert(200, chrome_info);
        let resolver = FakeResolver(map);

        let mut agg = RateAggregator::new();
        let mut bytes = HashMap::new();
        bytes.insert(100, (1000, 200));
        bytes.insert(200, (3000, 600));

        let snap = agg.tick(bytes, Duration::from_secs(2), &resolver, 1000);
        assert_eq!(snap.apps.len(), 1);
        let app = &snap.apps[0];
        assert_eq!(app.down_bps, 2000);
        assert_eq!(app.up_bps, 400);
        assert_eq!(app.session_down, 4000);
        assert_eq!(app.session_up, 800);
        assert_eq!(app.pids, vec![100, 200]);
        assert_eq!(snap.total_down_bps, 2000);
        assert_eq!(snap.total_up_bps, 400);
    }

    #[test]
    fn drops_app_history_after_300_idle_ticks() {
        let key = AppKey::from_exe_path(r"C:\app.exe");
        let mut map = HashMap::new();
        map.insert(
            10,
            ProcessInfo {
                app_key: key.clone(),
                exe_path: Some(r"C:\app.exe".to_string()),
                display_name: "App".to_string(),
            },
        );
        let resolver = FakeResolver(map);
        let mut agg = RateAggregator::new();

        let mut first = HashMap::new();
        first.insert(10, (1024, 0));
        agg.tick(first, Duration::from_secs(1), &resolver, 1000);
        assert!(agg.app_history(&key).is_some());

        for i in 1..HISTORY_CAPACITY {
            agg.tick(
                HashMap::new(),
                Duration::from_secs(1),
                &resolver,
                1000 + (i as u64) * 1000,
            );
            assert!(agg.app_history(&key).is_some());
        }

        agg.tick(HashMap::new(), Duration::from_secs(1), &resolver, 1_000_000);
        assert!(agg.app_history(&key).is_none());
        assert_eq!(agg.total_history().len(), HISTORY_CAPACITY);
    }
}
