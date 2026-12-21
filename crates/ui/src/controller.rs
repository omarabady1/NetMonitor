//! UI state controller bridging IPC events, charts, icons, and Slint models.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use protocol::{
    AppKey, AppTraffic, GlobalLimit, RequestPayload, Rule, Settings, Snapshot,
    SpeedUnit, ThemePreference,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::chart::{RateSample, render_speed_chart};
use crate::format::{
    display_name_from_key, format_bytes, format_speed, parse_limit_input,
    split_limit_for_input,
};
use crate::icons::IconCache;
use crate::ipc::{IpcClient, UiEvent};
use crate::{AppRow, MainWindow, RuleRow};

const HISTORY_CAPACITY: usize = 300;
const HERO_CHART_W: u32 = 1200;
const HERO_CHART_H: u32 = 260;
const MINI_CHART_W: u32 = 960;
const MINI_CHART_H: u32 = 160;

/// Owns all UI-thread state for the Slint [`MainWindow`].
pub struct UiController {
    ipc: IpcClient,
    icons: IconCache,
    apps_model: Rc<VecModel<AppRow>>,
    rules_model: Rc<VecModel<RuleRow>>,

    snapshot: Option<Snapshot>,
    rules: HashMap<String, Rule>,
    global_limit: GlobalLimit,
    paused: bool,
    settings: Settings,

    known_names: HashMap<String, String>,
    known_exe_paths: HashMap<String, String>,
    total_history: VecDeque<RateSample>,
    app_history: HashMap<String, VecDeque<RateSample>>,

    search_query: String,
    active_only: bool,
    sort_col: i32,
    sort_desc: bool,
    selected_key: Option<String>,
}

impl UiController {
    /// Initializes models and empty charts on `win`.
    pub fn new(win: &MainWindow, ipc: IpcClient) -> Self {
        let apps_model = Rc::new(VecModel::default());
        let rules_model = Rc::new(VecModel::default());
        win.set_apps(ModelRc::from(apps_model.clone()));
        win.set_rules(ModelRc::from(rules_model.clone()));

        let controller = Self {
            ipc,
            icons: IconCache::new(),
            apps_model,
            rules_model,
            snapshot: None,
            rules: HashMap::new(),
            global_limit: GlobalLimit::default(),
            paused: false,
            settings: Settings::default(),
            known_names: HashMap::new(),
            known_exe_paths: HashMap::new(),
            total_history: VecDeque::with_capacity(HISTORY_CAPACITY),
            app_history: HashMap::new(),
            search_query: String::new(),
            active_only: false,
            sort_col: 1,
            sort_desc: true,
            selected_key: None,
        };
        controller.refresh_charts(win);
        controller
    }

    /// Handles a [`UiEvent`] delivered from the background IPC thread.
    pub fn handle_event(&mut self, win: &MainWindow, event: UiEvent) {
        match event {
            UiEvent::Connected(connected) => {
                win.set_connected(connected);
                if connected {
                    win.set_error_message(SharedString::new());
                }
            }
            UiEvent::Tick(snapshot) => {
                self.record_tick(snapshot);
                self.refresh_live_view(win);
                self.refresh_rules_model();
            }
            UiEvent::RulesChanged {
                global,
                paused,
                rules,
            } => {
                self.global_limit = global;
                self.paused = paused;
                self.rules = rules
                    .into_iter()
                    .map(|r| (r.app_key.0.to_lowercase(), r))
                    .collect();
                win.set_paused(paused);
                win.set_rules_count(self.rules.len() as i32);
                self.sync_global_inputs(win);
                self.refresh_apps_model();
                self.refresh_rules_model();
            }
            UiEvent::Status(status) => {
                self.paused = status.paused;
                self.global_limit = status.global_limit;
                win.set_paused(status.paused);
                win.set_shaping_active(status.shaping_active);
                win.set_rules_count(status.rule_count as i32);
                win.set_service_version(SharedString::from(format!(
                    "v{}",
                    status.version
                )));
                self.sync_global_inputs(win);
            }
            UiEvent::Settings(settings) => {
                self.settings = settings.clone();
                let theme_idx = theme_to_index(settings.theme);
                win.invoke_apply_theme_preference(theme_idx);
                win.set_speed_unit_index(unit_to_index(settings.speed_unit));
                self.refresh_live_view(win);
                self.refresh_rules_model();
            }
            UiEvent::Error(msg) => {
                win.set_error_message(SharedString::from(msg));
            }
        }
    }

    pub fn on_search_changed(&mut self, query: String) {
        self.search_query = query;
        self.refresh_apps_model();
    }

    pub fn on_active_only_toggled(&mut self, active_only: bool) {
        self.active_only = active_only;
        self.refresh_apps_model();
    }

    pub fn on_pause_toggled(&mut self, paused: bool) {
        self.ipc.send(RequestPayload::SetPaused { paused });
    }

    pub fn on_sort_clicked(&mut self, win: &MainWindow, col: i32) {
        if self.sort_col == col {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort_col = col;
            self.sort_desc = col != 0;
        }
        win.set_sort_col(self.sort_col);
        win.set_sort_desc(self.sort_desc);
        self.refresh_apps_model();
    }

    pub fn on_row_clicked(&mut self, win: &MainWindow, app_key: String) {
        let key = app_key.to_lowercase();
        if self.selected_key.as_deref() == Some(key.as_str()) {
            self.selected_key = None;
        } else {
            self.selected_key = Some(key);
        }
        self.refresh_apps_model();
        self.refresh_inspector(win);
    }

    pub fn on_close_inspector(&mut self, win: &MainWindow) {
        self.selected_key = None;
        self.refresh_apps_model();
        self.refresh_inspector(win);
    }

    pub fn on_block_clicked(&mut self, app_key: String) {
        let key = app_key.to_lowercase();
        let next = match self.rules.get(&key) {
            Some(existing) => Rule {
                blocked: !existing.blocked,
                enabled: true,
                ..existing.clone()
            },
            None => Rule {
                app_key: AppKey(key),
                down_limit_bps: None,
                up_limit_bps: None,
                blocked: true,
                enabled: true,
            },
        };
        self.ipc.send(RequestPayload::SetRule { rule: next });
    }

    pub fn on_open_limit_dialog(&mut self, win: &MainWindow, app_key: String) {
        let key = app_key.to_lowercase();
        let existing = self.rules.get(&key);
        let name = self
            .known_names
            .get(&key)
            .cloned()
            .unwrap_or_else(|| display_name_from_key(&key));
        let exe_path = self
            .known_exe_paths
            .get(&key)
            .cloned()
            .or_else(|| key.contains('\\').then(|| key.clone()));
        let icon = self.icons.icon_for(&key, exe_path.as_deref());

        let (down_val, down_unit) =
            split_limit_for_input(existing.and_then(|r| r.down_limit_bps));
        let (up_val, up_unit) =
            split_limit_for_input(existing.and_then(|r| r.up_limit_bps));

        win.set_dialog_app_key(SharedString::from(&key));
        win.set_dialog_display_name(SharedString::from(name));
        win.set_dialog_exe_path(SharedString::from(
            exe_path.unwrap_or_default(),
        ));
        win.set_dialog_icon(icon);
        win.set_dialog_has_existing(existing.is_some());
        win.set_dialog_down_value(SharedString::from(down_val));
        win.set_dialog_down_unit(down_unit);
        win.set_dialog_up_value(SharedString::from(up_val));
        win.set_dialog_up_unit(up_unit);
        win.set_dialog_rule_enabled(existing.is_none_or(|r| r.enabled));
        win.set_dialog_rule_blocked(existing.is_some_and(|r| r.blocked));
        win.set_dialog_open(true);
    }

    pub fn on_save_limit_dialog(&mut self, win: &MainWindow) {
        let key = win.get_dialog_app_key().to_string().to_lowercase();
        let down_limit_bps = parse_limit_input(
            &win.get_dialog_down_value(),
            win.get_dialog_down_unit(),
        );
        let up_limit_bps = parse_limit_input(
            &win.get_dialog_up_value(),
            win.get_dialog_up_unit(),
        );
        let rule = Rule {
            app_key: AppKey(key),
            down_limit_bps,
            up_limit_bps,
            blocked: win.get_dialog_rule_blocked(),
            enabled: win.get_dialog_rule_enabled(),
        };
        self.ipc.send(RequestPayload::SetRule { rule });
        win.set_dialog_open(false);
    }

    pub fn on_remove_limit_dialog(&mut self, win: &MainWindow) {
        let key = win.get_dialog_app_key().to_string().to_lowercase();
        self.ipc.send(RequestPayload::RemoveRule {
            app_key: AppKey(key),
        });
        win.set_dialog_open(false);
    }

    pub fn on_save_global_limit(&mut self, win: &MainWindow) {
        let down_limit_bps = parse_limit_input(
            &win.get_global_down_value(),
            win.get_global_down_unit(),
        );
        let up_limit_bps = parse_limit_input(
            &win.get_global_up_value(),
            win.get_global_up_unit(),
        );
        self.ipc.send(RequestPayload::SetGlobalLimit {
            limit: GlobalLimit {
                down_limit_bps,
                up_limit_bps,
            },
        });
    }

    pub fn on_clear_global_limit(&mut self) {
        self.ipc.send(RequestPayload::SetGlobalLimit {
            limit: GlobalLimit::default(),
        });
    }

    pub fn on_toggle_rule_enabled(&mut self, app_key: String, enabled: bool) {
        let key = app_key.to_lowercase();
        if let Some(existing) = self.rules.get(&key) {
            let mut updated = existing.clone();
            updated.enabled = enabled;
            self.ipc.send(RequestPayload::SetRule { rule: updated });
        }
    }

    pub fn on_delete_rule(&mut self, app_key: String) {
        self.ipc.send(RequestPayload::RemoveRule {
            app_key: AppKey(app_key.to_lowercase()),
        });
    }

    pub fn on_theme_selected(&mut self, win: &MainWindow, idx: i32) {
        self.settings.theme = index_to_theme(idx);
        win.invoke_apply_theme_preference(idx);
        self.refresh_charts(win);
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    pub fn on_speed_unit_selected(&mut self, win: &MainWindow, idx: i32) {
        self.settings.speed_unit = index_to_unit(idx);
        self.refresh_live_view(win);
        self.refresh_rules_model();
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    fn record_tick(&mut self, snapshot: Snapshot) {
        push_ring(
            &mut self.total_history,
            RateSample {
                down_bps: snapshot.total_down_bps,
                up_bps: snapshot.total_up_bps,
            },
        );

        let mut seen = HashSet::with_capacity(snapshot.apps.len());
        for app in &snapshot.apps {
            let key = app.app_key.0.to_lowercase();
            seen.insert(key.clone());
            self.known_names
                .insert(key.clone(), app.display_name.clone());
            if let Some(path) = &app.exe_path {
                self.known_exe_paths.insert(key.clone(), path.clone());
            }
            let buf = self
                .app_history
                .entry(key)
                .or_insert_with(|| VecDeque::with_capacity(HISTORY_CAPACITY));
            push_ring(
                buf,
                RateSample {
                    down_bps: app.down_bps,
                    up_bps: app.up_bps,
                },
            );
        }
        for (key, buf) in &mut self.app_history {
            if !seen.contains(key) {
                push_ring(buf, RateSample::default());
            }
        }
        self.snapshot = Some(snapshot);
    }

    fn refresh_live_view(&mut self, win: &MainWindow) {
        let unit = self.settings.speed_unit;
        let (total_down, total_up) = self
            .snapshot
            .as_ref()
            .map_or((0, 0), |s| (s.total_down_bps, s.total_up_bps));
        win.set_total_down_text(SharedString::from(format_speed(
            total_down, unit,
        )));
        win.set_total_up_text(SharedString::from(format_speed(total_up, unit)));
        self.refresh_charts(win);
        self.refresh_apps_model();
        self.refresh_inspector(win);
    }

    fn refresh_charts(&self, win: &MainWindow) {
        let is_dark = win.get_is_dark_mode();
        let unit = self.settings.speed_unit;
        let samples: Vec<RateSample> =
            self.total_history.iter().copied().collect();
        let (img, y_max) = render_speed_chart(
            &samples,
            HISTORY_CAPACITY,
            HERO_CHART_W,
            HERO_CHART_H,
            is_dark,
        );
        win.set_total_chart(img);
        win.set_chart_max_label(SharedString::from(format_speed(y_max, unit)));
        win.set_chart_mid_label(SharedString::from(format_speed(
            y_max / 2,
            unit,
        )));

        if let Some(sel_key) = &self.selected_key {
            let app_samples: Vec<RateSample> = self
                .app_history
                .get(sel_key)
                .map(|b| b.iter().copied().collect())
                .unwrap_or_default();
            let (mini_img, mini_max) = render_speed_chart(
                &app_samples,
                HISTORY_CAPACITY,
                MINI_CHART_W,
                MINI_CHART_H,
                is_dark,
            );
            win.set_selected_chart(mini_img);
            win.set_selected_chart_max(SharedString::from(format_speed(
                mini_max, unit,
            )));
        }
    }

    fn refresh_inspector(&mut self, win: &MainWindow) {
        let Some(sel_key) = self.selected_key.clone() else {
            win.set_has_selected(false);
            return;
        };
        let app_opt = self
            .snapshot
            .as_ref()
            .and_then(|s| s.apps.iter().find(|a| a.app_key.0 == sel_key));

        let name = app_opt
            .map(|a| a.display_name.clone())
            .or_else(|| self.known_names.get(&sel_key).cloned())
            .unwrap_or_else(|| display_name_from_key(&sel_key));
        let path = app_opt
            .and_then(|a| a.exe_path.clone())
            .or_else(|| self.known_exe_paths.get(&sel_key).cloned())
            .unwrap_or_else(|| sel_key.clone());
        let pids = app_opt.map_or_else(
            || "None in last tick".to_string(),
            |a| format_pids(&a.pids),
        );
        let icon = self.icons.icon_for(
            &sel_key,
            self.known_exe_paths.get(&sel_key).map(String::as_str),
        );

        win.set_has_selected(true);
        win.set_selected_name(SharedString::from(name));
        win.set_selected_path(SharedString::from(path));
        win.set_selected_pids(SharedString::from(pids));
        win.set_selected_icon(icon);
        self.refresh_charts(win);
    }

    fn refresh_apps_model(&mut self) {
        let Some(snap) = &self.snapshot else {
            self.apps_model.set_vec(Vec::new());
            return;
        };
        let q = self.search_query.trim().to_lowercase();
        let mut filtered: Vec<&AppTraffic> = snap
            .apps
            .iter()
            .filter(|app| {
                let key = app.app_key.0.to_lowercase();
                let has_rule = self.rules.contains_key(&key);
                if self.active_only
                    && !has_rule
                    && app.down_bps == 0
                    && app.up_bps == 0
                {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                app.display_name.to_lowercase().contains(&q) || key.contains(&q)
            })
            .collect();

        let sort_col = self.sort_col;
        let sort_desc = self.sort_desc;
        let rules = &self.rules;
        filtered.sort_by(|a, b| compare_apps(a, b, rules, sort_col, sort_desc));

        let unit = self.settings.speed_unit;
        let rows: Vec<AppRow> = filtered
            .into_iter()
            .map(|app| {
                let key = app.app_key.0.to_lowercase();
                let rule = self.rules.get(&key);
                let (has_rule, is_blocked, is_disabled, rule_text) =
                    summarize_rule(rule, unit);
                let icon = self.icons.icon_for(&key, app.exe_path.as_deref());
                AppRow {
                    app_key: SharedString::from(&key),
                    display_name: SharedString::from(&app.display_name),
                    exe_path: SharedString::from(
                        app.exe_path.as_deref().unwrap_or(""),
                    ),
                    icon,
                    down_text: SharedString::from(format_speed(
                        app.down_bps,
                        unit,
                    )),
                    up_text: SharedString::from(format_speed(app.up_bps, unit)),
                    down_active: app.down_bps > 0,
                    up_active: app.up_bps > 0,
                    session_down_text: SharedString::from(format_bytes(
                        app.session_down,
                    )),
                    session_up_text: SharedString::from(format_bytes(
                        app.session_up,
                    )),
                    rule_text: SharedString::from(rule_text),
                    has_rule,
                    is_blocked,
                    is_disabled,
                    is_selected: self.selected_key.as_deref()
                        == Some(key.as_str()),
                    pids_text: SharedString::from(format_pids(&app.pids)),
                }
            })
            .collect();

        self.apps_model.set_vec(rows);
    }

    fn refresh_rules_model(&mut self) {
        let active_keys: HashSet<String> = self
            .snapshot
            .as_ref()
            .map(|s| {
                s.apps.iter().map(|a| a.app_key.0.to_lowercase()).collect()
            })
            .unwrap_or_default();

        let mut rules_sorted: Vec<&Rule> = self.rules.values().collect();
        rules_sorted.sort_by(|a, b| a.app_key.cmp(&b.app_key));

        let unit = self.settings.speed_unit;
        let rows: Vec<RuleRow> = rules_sorted
            .into_iter()
            .map(|rule| {
                let key = rule.app_key.0.to_lowercase();
                let name = self
                    .known_names
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| display_name_from_key(&key));
                let exe_path = self
                    .known_exe_paths
                    .get(&key)
                    .cloned()
                    .or_else(|| key.contains('\\').then(|| key.clone()));
                let icon = self.icons.icon_for(&key, exe_path.as_deref());
                RuleRow {
                    app_key: SharedString::from(&key),
                    display_name: SharedString::from(name),
                    exe_path: SharedString::from(exe_path.unwrap_or_default()),
                    icon,
                    is_running: active_keys.contains(&key),
                    down_limit_text: SharedString::from(
                        rule.down_limit_bps.map_or_else(
                            || "Unlimited".to_string(),
                            |v| format_speed(v, unit),
                        ),
                    ),
                    up_limit_text: SharedString::from(
                        rule.up_limit_bps.map_or_else(
                            || "Unlimited".to_string(),
                            |v| format_speed(v, unit),
                        ),
                    ),
                    is_blocked: rule.blocked,
                    enabled: rule.enabled,
                }
            })
            .collect();

        self.rules_model.set_vec(rows);
    }

    fn sync_global_inputs(&self, win: &MainWindow) {
        let (down_val, down_unit) =
            split_limit_for_input(self.global_limit.down_limit_bps);
        let (up_val, up_unit) =
            split_limit_for_input(self.global_limit.up_limit_bps);
        win.set_global_down_value(SharedString::from(down_val));
        win.set_global_down_unit(down_unit);
        win.set_global_up_value(SharedString::from(up_val));
        win.set_global_up_unit(up_unit);
    }
}

fn push_ring(buf: &mut VecDeque<RateSample>, sample: RateSample) {
    if buf.len() == HISTORY_CAPACITY {
        buf.pop_front();
    }
    buf.push_back(sample);
}

fn summarize_rule(
    rule: Option<&Rule>,
    unit: SpeedUnit,
) -> (bool, bool, bool, String) {
    let Some(rule) = rule else {
        return (false, false, false, String::new());
    };
    if !rule.enabled {
        return (true, false, true, "Disabled".to_string());
    }
    if rule.blocked {
        return (true, true, false, "Blocked".to_string());
    }
    let text = match (rule.down_limit_bps, rule.up_limit_bps) {
        (Some(d), Some(u)) => {
            format!("↓{} ↑{}", format_speed(d, unit), format_speed(u, unit))
        }
        (Some(d), None) => format!("↓ {}", format_speed(d, unit)),
        (None, Some(u)) => format!("↑ {}", format_speed(u, unit)),
        (None, None) => return (false, false, false, String::new()),
    };
    (true, false, false, text)
}

fn format_pids(pids: &[u32]) -> String {
    if pids.is_empty() {
        return "None in last tick".to_string();
    }
    let shown: Vec<String> =
        pids.iter().take(6).map(|p| p.to_string()).collect();
    if pids.len() > 6 {
        format!("{}, +{}", shown.join(", "), pids.len() - 6)
    } else {
        shown.join(", ")
    }
}

fn theme_to_index(theme: ThemePreference) -> i32 {
    match theme {
        ThemePreference::System => 0,
        ThemePreference::Dark => 1,
        ThemePreference::Light => 2,
    }
}

fn index_to_theme(idx: i32) -> ThemePreference {
    match idx {
        1 => ThemePreference::Dark,
        2 => ThemePreference::Light,
        _ => ThemePreference::System,
    }
}

fn unit_to_index(unit: SpeedUnit) -> i32 {
    match unit {
        SpeedUnit::BytesPerSec => 0,
        SpeedUnit::BitsPerSec => 1,
    }
}

fn index_to_unit(idx: i32) -> SpeedUnit {
    match idx {
        1 => SpeedUnit::BitsPerSec,
        _ => SpeedUnit::BytesPerSec,
    }
}

fn rule_pin_rank(rule: Option<&Rule>) -> u8 {
    match rule {
        Some(r) if r.enabled && r.blocked => 0,
        Some(r)
            if r.enabled
                && (r.down_limit_bps.is_some() || r.up_limit_bps.is_some()) =>
        {
            1
        }
        Some(_) => 2,
        None => 3,
    }
}

fn compare_apps(
    a: &AppTraffic,
    b: &AppTraffic,
    rules: &HashMap<String, Rule>,
    sort_col: i32,
    sort_desc: bool,
) -> std::cmp::Ordering {
    let rank_a = rule_pin_rank(rules.get(&a.app_key.0.to_lowercase()));
    let rank_b = rule_pin_rank(rules.get(&b.app_key.0.to_lowercase()));
    let pin_cmp = rank_a.cmp(&rank_b);
    if pin_cmp != std::cmp::Ordering::Equal {
        return pin_cmp;
    }

    let ord = match sort_col {
        0 => a
            .display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase()),
        1 => a.down_bps.cmp(&b.down_bps).then(a.up_bps.cmp(&b.up_bps)),
        2 => a.up_bps.cmp(&b.up_bps).then(a.down_bps.cmp(&b.down_bps)),
        3 => a.session_down.cmp(&b.session_down),
        4 => a.session_up.cmp(&b.session_up),
        _ => std::cmp::Ordering::Equal,
    };
    let ordered = if sort_desc { ord.reverse() } else { ord };
    ordered.then_with(|| a.app_key.cmp(&b.app_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_app(key: &str, name: &str, down_bps: u64) -> AppTraffic {
        AppTraffic {
            app_key: AppKey::from_exe_path(key),
            display_name: name.to_string(),
            exe_path: Some(key.to_string()),
            down_bps,
            up_bps: 0,
            session_down: down_bps,
            session_up: 0,
            pids: vec![1],
        }
    }

    #[test]
    fn pins_blocked_and_limited_apps_above_unruled_traffic() {
        let fast = sample_app(r"C:\fast.exe", "Fast", 5_000_000);
        let limited = sample_app(r"C:\limited.exe", "Limited", 100_000);
        let blocked = sample_app(r"C:\blocked.exe", "Blocked", 0);

        let mut rules = HashMap::new();
        rules.insert(
            limited.app_key.0.clone(),
            Rule {
                app_key: limited.app_key.clone(),
                down_limit_bps: Some(100_000),
                up_limit_bps: None,
                blocked: false,
                enabled: true,
            },
        );
        rules.insert(
            blocked.app_key.0.clone(),
            Rule {
                app_key: blocked.app_key.clone(),
                down_limit_bps: None,
                up_limit_bps: None,
                blocked: true,
                enabled: true,
            },
        );

        let mut apps = [&fast, &limited, &blocked];
        apps.sort_by(|a, b| compare_apps(a, b, &rules, 1, true));
        let order: Vec<&str> =
            apps.iter().map(|a| a.display_name.as_str()).collect();
        assert_eq!(order, vec!["Blocked", "Limited", "Fast"]);
    }
}
