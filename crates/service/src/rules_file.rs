//! JSON rules file loader and change watcher for Phase 2 console shaping.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use engine::policy::PolicySnapshot;
use protocol::{AppKey, GlobalLimit, Rule};
use serde::Deserialize;
use tracing::{info, warn};

#[derive(Debug, Default, Deserialize)]
struct RulesFileData {
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    global: GlobalLimit,
    #[serde(default)]
    rules: Vec<Rule>,
}

/// Polls a JSON rules file for modifications and parses updated policies.
pub struct RulesWatcher {
    path: PathBuf,
    last_state: Option<FileStamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl RulesWatcher {
    /// Creates a new [`RulesWatcher`] targeting `path`.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            last_state: None,
        }
    }

    /// Loads the policy immediately at startup, defaulting to an empty policy
    /// if the file does not yet exist.
    pub fn load_initial(&mut self) -> PolicySnapshot {
        match self.read_stamp() {
            Some(stamp) => {
                self.last_state = Some(stamp);
                self.parse_file().unwrap_or_default()
            }
            None => {
                info!(
                    path = %self.path.display(),
                    "Rules file does not exist yet; starting with empty policy"
                );
                PolicySnapshot::default()
            }
        }
    }

    /// Checks whether the file was created, modified, or deleted since the
    /// previous check, returning the new [`PolicySnapshot`] if changed.
    pub fn poll_change(&mut self) -> Option<PolicySnapshot> {
        let current = self.read_stamp();
        if current == self.last_state {
            return None;
        }
        self.last_state = current;
        match current {
            Some(_) => self.parse_file(),
            None => {
                info!(
                    path = %self.path.display(),
                    "Rules file removed; clearing active policy"
                );
                Some(PolicySnapshot::default())
            }
        }
    }

    fn read_stamp(&self) -> Option<FileStamp> {
        let meta = fs::metadata(&self.path).ok()?;
        Some(FileStamp {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }

    fn parse_file(&self) -> Option<PolicySnapshot> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(err) => {
                warn!(
                    path = %self.path.display(),
                    error = %err,
                    "Failed to read rules file"
                );
                return None;
            }
        };
        let parsed: RulesFileData = match serde_json::from_str(&text) {
            Ok(data) => data,
            Err(err) => {
                warn!(
                    path = %self.path.display(),
                    error = %err,
                    "Failed to parse rules file JSON; keeping previous policy"
                );
                return None;
            }
        };

        let mut rules = HashMap::new();
        for mut rule in parsed.rules {
            rule.app_key = AppKey(rule.app_key.0.to_lowercase());
            rules.insert(rule.app_key.clone(), rule);
        }
        info!(
            path = %self.path.display(),
            rule_count = rules.len(),
            paused = parsed.paused,
            "Loaded shaping policy from rules file"
        );
        Some(PolicySnapshot {
            paused: parsed.paused,
            global: parsed.global,
            rules,
        })
    }
}
