//! Per-PID byte accumulation counters.

use std::collections::HashMap;
use std::mem;

use protocol::Direction;

/// Accumulates downloaded and uploaded bytes keyed by process ID.
#[derive(Debug, Default)]
pub struct TrafficCounters {
    by_pid: HashMap<u32, (u64, u64)>,
}

impl TrafficCounters {
    /// Creates an empty [`TrafficCounters`] instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `bytes` to `pid` for the given traffic `direction`.
    pub fn add(&mut self, pid: u32, direction: Direction, bytes: u64) {
        let entry = self.by_pid.entry(pid).or_insert((0, 0));
        match direction {
            Direction::Download => entry.0 = entry.0.saturating_add(bytes),
            Direction::Upload => entry.1 = entry.1.saturating_add(bytes),
        }
    }

    /// Drains and returns the accumulated `(down_bytes, up_bytes)` per PID.
    pub fn take(&mut self) -> HashMap<u32, (u64, u64)> {
        mem::take(&mut self.by_pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_and_drains_bytes() {
        let mut counters = TrafficCounters::new();
        counters.add(10, Direction::Download, 500);
        counters.add(10, Direction::Upload, 200);
        counters.add(10, Direction::Download, 300);

        let drained = counters.take();
        assert_eq!(drained.get(&10), Some(&(800, 200)));
        assert!(counters.take().is_empty());
    }
}
