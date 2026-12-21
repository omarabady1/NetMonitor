//! Immutable traffic shaping policy snapshots and packet evaluation.

use std::collections::HashMap;

use protocol::{AppKey, Direction, GlobalLimit, Rule};

/// Immutable snapshot of all active shaping rules and global limits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicySnapshot {
    /// When `true`, all rules and global limits are temporarily bypassed.
    pub paused: bool,
    /// Machine-wide bandwidth limits.
    pub global: GlobalLimit,
    /// Per-application rules keyed by canonical [`AppKey`].
    pub rules: HashMap<AppKey, Rule>,
}

/// Effective shaping action for a single packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketAction {
    /// Re-inject the packet immediately without rate limiting.
    PassThrough,
    /// Drop the packet silently.
    Drop,
    /// Pace the packet using the active per-app and/or global limits.
    RateLimit {
        /// Per-application limit in bytes per second, if configured.
        app_limit_bps: Option<u64>,
        /// Machine-wide limit in bytes per second, if configured.
        global_limit_bps: Option<u64>,
    },
}

impl PolicySnapshot {
    /// Returns `true` if packet interception is required by this policy.
    pub fn is_shaping_needed(&self) -> bool {
        if self.paused {
            return false;
        }
        if self.global.down_limit_bps.is_some()
            || self.global.up_limit_bps.is_some()
        {
            return true;
        }
        self.rules.values().any(|rule| {
            rule.enabled
                && (rule.blocked
                    || rule.down_limit_bps.is_some()
                    || rule.up_limit_bps.is_some())
        })
    }

    /// Evaluates the effective [`PacketAction`] for a packet belonging to
    /// `app_key` moving in `direction`.
    pub fn evaluate(
        &self,
        app_key: &AppKey,
        direction: Direction,
    ) -> PacketAction {
        if self.paused {
            return PacketAction::PassThrough;
        }

        let app_rule = self.rules.get(app_key).filter(|r| r.enabled);
        if let Some(rule) = app_rule
            && rule.blocked
        {
            return PacketAction::Drop;
        }

        let app_limit_bps = app_rule.and_then(|r| match direction {
            Direction::Download => r.down_limit_bps,
            Direction::Upload => r.up_limit_bps,
        });
        let global_limit_bps = match direction {
            Direction::Download => self.global.down_limit_bps,
            Direction::Upload => self.global.up_limit_bps,
        };

        if app_limit_bps == Some(0) || global_limit_bps == Some(0) {
            return PacketAction::Drop;
        }

        if app_limit_bps.is_none() && global_limit_bps.is_none() {
            return PacketAction::PassThrough;
        }

        PacketAction::RateLimit {
            app_limit_bps,
            global_limit_bps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(
        key: &str,
        down: Option<u64>,
        blocked: bool,
        enabled: bool,
    ) -> Rule {
        Rule {
            app_key: AppKey::from_exe_path(key),
            down_limit_bps: down,
            up_limit_bps: None,
            blocked,
            enabled,
        }
    }

    #[test]
    fn empty_and_disabled_rules_need_no_shaping() {
        let mut policy = PolicySnapshot::default();
        assert!(!policy.is_shaping_needed());

        let r = rule(r"C:\a.exe", Some(100_000), false, false);
        policy.rules.insert(r.app_key.clone(), r);
        assert!(!policy.is_shaping_needed());
    }

    #[test]
    fn paused_bypasses_blocks_and_limits() {
        let mut policy = PolicySnapshot {
            paused: true,
            global: GlobalLimit {
                down_limit_bps: Some(500_000),
                up_limit_bps: None,
            },
            rules: HashMap::new(),
        };
        let r = rule(r"C:\a.exe", None, true, true);
        let key = r.app_key.clone();
        policy.rules.insert(key.clone(), r);

        assert!(!policy.is_shaping_needed());
        assert_eq!(
            policy.evaluate(&key, Direction::Download),
            PacketAction::PassThrough
        );
    }

    #[test]
    fn blocked_and_zero_limit_drop_packets() {
        let mut policy = PolicySnapshot::default();
        let blocked = rule(r"C:\blocked.exe", None, true, true);
        let zero = rule(r"C:\zero.exe", Some(0), false, true);
        let k_blocked = blocked.app_key.clone();
        let k_zero = zero.app_key.clone();
        policy.rules.insert(k_blocked.clone(), blocked);
        policy.rules.insert(k_zero.clone(), zero);

        assert!(policy.is_shaping_needed());
        assert_eq!(
            policy.evaluate(&k_blocked, Direction::Upload),
            PacketAction::Drop
        );
        assert_eq!(
            policy.evaluate(&k_zero, Direction::Download),
            PacketAction::Drop
        );
        assert_eq!(
            policy.evaluate(&k_zero, Direction::Upload),
            PacketAction::PassThrough
        );
    }
}
