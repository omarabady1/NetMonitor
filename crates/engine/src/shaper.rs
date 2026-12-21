//! GCRA token-bucket rate limiter and ordered release-time delay heap.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use protocol::{AppKey, Direction};

use crate::policy::{PacketAction, PolicySnapshot};

const NANOS_PER_SEC: u128 = 1_000_000_000;
const MIN_BURST_BYTES: u64 = 6 * 1024;
const MIN_QUEUE_CAP_BYTES: u64 = 64 * 1024;

/// Computes the burst allowance in bytes: `max(6 KiB, rate * 0.1 s)`.
pub fn burst_bytes(rate_bps: u64) -> u64 {
    (rate_bps / 10).max(MIN_BURST_BYTES)
}

/// Computes the per-app queue byte cap: `max(64 KiB, rate * 0.2 s)`.
pub fn queue_cap_bytes(rate_bps: u64) -> u64 {
    (rate_bps / 5).max(MIN_QUEUE_CAP_BYTES)
}

fn duration_ns_for_bytes(bytes: u64, rate_bps: u64) -> u64 {
    let rate = rate_bps.max(1) as u128;
    ((bytes as u128).saturating_mul(NANOS_PER_SEC) / rate).min(u64::MAX as u128)
        as u64
}

/// Generic Cell Rate Algorithm (GCRA) token bucket operating on nanosecond
/// timestamps.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    rate_bps: u64,
    next_free_ns: u64,
}

impl TokenBucket {
    /// Creates a new idle [`TokenBucket`] with the given `rate_bps`.
    pub fn new(rate_bps: u64, now_ns: u64) -> Self {
        Self {
            rate_bps: rate_bps.max(1),
            next_free_ns: now_ns,
        }
    }

    /// Updates the rate if changed, clamping any excess future debt to the new
    /// burst window so rate increases take effect promptly.
    pub fn update_rate(&mut self, rate_bps: u64, now_ns: u64) {
        let rate = rate_bps.max(1);
        if self.rate_bps != rate {
            self.rate_bps = rate;
            let tau = duration_ns_for_bytes(burst_bytes(rate), rate);
            self.next_free_ns =
                self.next_free_ns.min(now_ns.saturating_add(tau));
        }
    }

    /// Reserves bandwidth for a packet of `len` bytes at `now_ns` and returns
    /// its scheduled release timestamp in nanoseconds.
    pub fn reserve(&mut self, len: u64, now_ns: u64) -> u64 {
        let tau =
            duration_ns_for_bytes(burst_bytes(self.rate_bps), self.rate_bps);
        let tat = self.next_free_ns.max(now_ns);
        let release_ns = tat.saturating_sub(tau).max(now_ns);
        self.next_free_ns =
            tat.saturating_add(duration_ns_for_bytes(len, self.rate_bps));
        release_ns
    }
}

/// Action returned by [`ShaperEngine::decide`] for an intercepted packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaperDecision {
    /// Re-inject the packet immediately.
    SendNow,
    /// Drop the packet (blocked or queue cap exceeded).
    Drop,
    /// Hold the packet until `release_ns` before re-injecting.
    Delay {
        /// Monotonic release timestamp in nanoseconds.
        release_ns: u64,
    },
}

/// Stateful per-app and global token-bucket shaper owned by the capture thread.
#[derive(Debug, Default)]
pub struct ShaperEngine {
    app_buckets: HashMap<(AppKey, Direction), TokenBucket>,
    global_down: Option<TokenBucket>,
    global_up: Option<TokenBucket>,
}

impl ShaperEngine {
    /// Creates an empty [`ShaperEngine`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Decides whether to send, drop, or delay a packet of `len` bytes.
    pub fn decide(
        &mut self,
        policy: &PolicySnapshot,
        app_key: &AppKey,
        direction: Direction,
        len: u64,
        queued_for_app_dir: u64,
        now_ns: u64,
    ) -> ShaperDecision {
        match policy.evaluate(app_key, direction) {
            PacketAction::PassThrough => ShaperDecision::SendNow,
            PacketAction::Drop => ShaperDecision::Drop,
            PacketAction::RateLimit {
                app_limit_bps,
                global_limit_bps,
            } => self.apply_rate_limit(
                app_key,
                direction,
                len,
                queued_for_app_dir,
                app_limit_bps,
                global_limit_bps,
                now_ns,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_rate_limit(
        &mut self,
        app_key: &AppKey,
        direction: Direction,
        len: u64,
        queued_for_app_dir: u64,
        app_limit_bps: Option<u64>,
        global_limit_bps: Option<u64>,
        now_ns: u64,
    ) -> ShaperDecision {
        let effective_rate = match (app_limit_bps, global_limit_bps) {
            (Some(a), Some(g)) => a.min(g),
            (Some(a), None) => a,
            (None, Some(g)) => g,
            (None, None) => return ShaperDecision::SendNow,
        };

        if queued_for_app_dir.saturating_add(len)
            > queue_cap_bytes(effective_rate)
        {
            return ShaperDecision::Drop;
        }

        let mut release_ns = now_ns;
        if let Some(rate) = app_limit_bps {
            let bucket = self
                .app_buckets
                .entry((app_key.clone(), direction))
                .or_insert_with(|| TokenBucket::new(rate, now_ns));
            bucket.update_rate(rate, now_ns);
            release_ns = release_ns.max(bucket.reserve(len, now_ns));
        }
        if let Some(rate) = global_limit_bps {
            let slot = match direction {
                Direction::Download => &mut self.global_down,
                Direction::Upload => &mut self.global_up,
            };
            let bucket =
                slot.get_or_insert_with(|| TokenBucket::new(rate, now_ns));
            bucket.update_rate(rate, now_ns);
            release_ns = release_ns.max(bucket.reserve(len, now_ns));
        }

        if release_ns <= now_ns {
            ShaperDecision::SendNow
        } else {
            ShaperDecision::Delay { release_ns }
        }
    }
}

struct ScheduledItem<T> {
    release_ns: u64,
    seq: u64,
    app_key: AppKey,
    direction: Direction,
    len: u64,
    item: T,
}

impl<T> PartialEq for ScheduledItem<T> {
    fn eq(&self, other: &Self) -> bool {
        self.release_ns == other.release_ns && self.seq == other.seq
    }
}

impl<T> Eq for ScheduledItem<T> {}

impl<T> PartialOrd for ScheduledItem<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for ScheduledItem<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.release_ns
            .cmp(&other.release_ns)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

/// Min-heap of delayed packets ordered by `(release_ns, seq)` with per-app
/// queued byte accounting.
pub struct DelayHeap<T> {
    heap: BinaryHeap<Reverse<ScheduledItem<T>>>,
    queued_bytes: HashMap<(AppKey, Direction), u64>,
    next_seq: u64,
}

impl<T> Default for DelayHeap<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DelayHeap<T> {
    /// Creates an empty [`DelayHeap`].
    pub fn new() -> Self {
        Self {
            heap: BinaryHeap::new(),
            queued_bytes: HashMap::new(),
            next_seq: 0,
        }
    }

    /// Returns currently queued bytes for `(app_key, direction)`.
    pub fn queued_bytes(&self, app_key: &AppKey, direction: Direction) -> u64 {
        self.queued_bytes
            .get(&(app_key.clone(), direction))
            .copied()
            .unwrap_or(0)
    }

    /// Pushes an item scheduled for `release_ns`. Returns `true` if this item
    /// is now the earliest entry in the heap.
    pub fn push(
        &mut self,
        release_ns: u64,
        app_key: AppKey,
        direction: Direction,
        len: u64,
        item: T,
    ) -> bool {
        let prev_top = self.next_release_ns();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);

        let entry = self
            .queued_bytes
            .entry((app_key.clone(), direction))
            .or_insert(0);
        *entry = entry.saturating_add(len);

        self.heap.push(Reverse(ScheduledItem {
            release_ns,
            seq,
            app_key,
            direction,
            len,
            item,
        }));

        prev_top.is_none_or(|top| release_ns < top)
    }

    /// Returns the earliest scheduled release timestamp, if the heap is
    /// non-empty.
    pub fn next_release_ns(&self) -> Option<u64> {
        self.heap.peek().map(|r| r.0.release_ns)
    }

    /// Pops and returns all items with `release_ns <= now_ns` in scheduled
    /// order.
    pub fn pop_due(&mut self, now_ns: u64) -> Vec<T> {
        let mut due = Vec::new();
        while let Some(top) = self.heap.peek() {
            if top.0.release_ns > now_ns {
                break;
            }
            if let Some(Reverse(entry)) = self.heap.pop() {
                self.decrement_queued(
                    &entry.app_key,
                    entry.direction,
                    entry.len,
                );
                due.push(entry.item);
            }
        }
        due
    }

    /// Drains and returns all queued items in scheduled order, clearing byte
    /// counters.
    pub fn drain_all(&mut self) -> Vec<T> {
        let mut items = Vec::with_capacity(self.heap.len());
        while let Some(Reverse(entry)) = self.heap.pop() {
            items.push(entry.item);
        }
        self.queued_bytes.clear();
        items
    }

    /// Returns `true` when no items are queued.
    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    fn decrement_queued(
        &mut self,
        app_key: &AppKey,
        direction: Direction,
        len: u64,
    ) {
        let key = (app_key.clone(), direction);
        if let Some(total) = self.queued_bytes.get_mut(&key) {
            *total = total.saturating_sub(len);
            if *total == 0 {
                self.queued_bytes.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{GlobalLimit, Rule};

    fn policy_with_app_down(key: &AppKey, rate_bps: u64) -> PolicySnapshot {
        let mut rules = HashMap::new();
        rules.insert(
            key.clone(),
            Rule {
                app_key: key.clone(),
                down_limit_bps: Some(rate_bps),
                up_limit_bps: None,
                blocked: false,
                enabled: true,
            },
        );
        PolicySnapshot {
            paused: false,
            global: GlobalLimit::default(),
            rules,
        }
    }

    #[test]
    fn burst_sends_immediately_and_steady_rate_matches_target() {
        let key = AppKey::from_exe_path(r"C:\curl.exe");
        let rate = 1_000_000;
        let policy = policy_with_app_down(&key, rate);
        let mut shaper = ShaperEngine::new();
        let pkt = 10_000;

        let mut immediate = 0u64;
        let mut last_release = 0u64;
        for _ in 0..100 {
            match shaper.decide(&policy, &key, Direction::Download, pkt, 0, 0) {
                ShaperDecision::SendNow => immediate += pkt,
                ShaperDecision::Delay { release_ns } => {
                    last_release = last_release.max(release_ns);
                }
                ShaperDecision::Drop => panic!("unexpected drop"),
            }
        }
        assert!(immediate >= burst_bytes(rate));
        let expected_ns = 890_000_000u64;
        let diff = last_release.abs_diff(expected_ns);
        assert!(diff <= 20_000_000, "last_release={last_release}");
    }

    #[test]
    fn queue_cap_drops_without_consuming_budget() {
        let key = AppKey::from_exe_path(r"C:\curl.exe");
        let rate = 100_000;
        let policy = policy_with_app_down(&key, rate);
        let mut shaper = ShaperEngine::new();
        let cap = queue_cap_bytes(rate);

        let dropped =
            shaper.decide(&policy, &key, Direction::Download, 1_500, cap, 0);
        assert_eq!(dropped, ShaperDecision::Drop);

        let next =
            shaper.decide(&policy, &key, Direction::Download, 1_500, 0, 0);
        assert_eq!(next, ShaperDecision::SendNow);
    }

    #[test]
    fn global_limit_enforces_shared_cap_across_apps() {
        let app_a = AppKey::from_exe_path(r"C:\a.exe");
        let app_b = AppKey::from_exe_path(r"C:\b.exe");
        let policy = PolicySnapshot {
            paused: false,
            global: GlobalLimit {
                down_limit_bps: Some(100_000),
                up_limit_bps: None,
            },
            rules: HashMap::new(),
        };
        let mut shaper = ShaperEngine::new();
        let mut max_rel = 0u64;
        for i in 0..40 {
            let key = if i % 2 == 0 { &app_a } else { &app_b };
            if let ShaperDecision::Delay { release_ns } =
                shaper.decide(&policy, key, Direction::Download, 5_000, 0, 0)
            {
                max_rel = max_rel.max(release_ns);
            }
        }
        assert!(max_rel >= 1_800_000_000);
    }

    #[test]
    fn rate_increase_clamps_old_debt() {
        let key = AppKey::from_exe_path(r"C:\curl.exe");
        let slow = policy_with_app_down(&key, 10_000);
        let fast = policy_with_app_down(&key, 10_000_000);
        let mut shaper = ShaperEngine::new();

        for _ in 0..20 {
            shaper.decide(&slow, &key, Direction::Download, 1_500, 0, 0);
        }
        let res = shaper.decide(&fast, &key, Direction::Download, 1_500, 0, 0);
        assert_eq!(res, ShaperDecision::SendNow);
    }

    #[test]
    fn delay_heap_preserves_fifo_and_tracks_queued_bytes() {
        let key = AppKey::from_exe_path(r"C:\curl.exe");
        let mut heap = DelayHeap::new();

        assert!(heap.push(200, key.clone(), Direction::Download, 100, "b"));
        assert!(!heap.push(200, key.clone(), Direction::Download, 100, "c"));
        assert!(heap.push(100, key.clone(), Direction::Download, 50, "a"));
        assert_eq!(heap.queued_bytes(&key, Direction::Download), 250);

        let due = heap.pop_due(200);
        assert_eq!(due, vec!["a", "b", "c"]);
        assert_eq!(heap.queued_bytes(&key, Direction::Download), 0);
        assert!(heap.is_empty());

        heap.push(500, key.clone(), Direction::Upload, 300, "x");
        heap.push(400, key.clone(), Direction::Upload, 200, "y");
        assert_eq!(heap.drain_all(), vec!["y", "x"]);
        assert_eq!(heap.queued_bytes(&key, Direction::Upload), 0);
    }
}
