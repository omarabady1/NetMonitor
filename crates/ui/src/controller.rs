//! UI state controller bridging IPC events, charts, icons, and Slint models.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use protocol::{
    AlertFiredEvent, AlertPeriod, AlertRule, AppKey, AppTraffic,
    AppUsageSummary, GlobalLimit, RequestPayload, Rule, Settings, Snapshot,
    SpeedUnit, TaskbarDisplayMode, ThemePreference, UsageGranularity,
    UsageReport,
};
use slint::{ModelRc, SharedString, VecModel};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{
    SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime,
};

use crate::autostart;
use crate::chart::{
    RateSample, UsageBucket, render_speed_chart, render_usage_bar_chart,
};
use crate::format::{
    display_name_from_key, format_alert_period, format_bytes, format_speed,
    format_speed_compact, format_utc_hms, parse_bytes_threshold,
    parse_limit_input, split_limit_for_input,
};
use crate::icons::IconCache;
use crate::ipc::{IpcClient, UiEvent};
use crate::notify;
use crate::taskbar_widget::{TaskbarWidgetHandle, TaskbarWidgetState};
use crate::tray::TrayHandle;
use crate::{
    AlertHistoryRow, AlertRow, AppRow, MainWindow, RuleRow, UsageAppRow,
};

const HISTORY_CAPACITY: usize = 300;
const HERO_CHART_W: u32 = 1200;
const HERO_CHART_H: u32 = 260;
const MINI_CHART_W: u32 = 960;
const MINI_CHART_H: u32 = 160;
const USAGE_CHART_W: u32 = 1200;
const USAGE_CHART_H: u32 = 240;
const MAX_RECENT_ALERTS: usize = 25;
const MS_PER_MINUTE: u64 = 60_000;
const MS_PER_HOUR: u64 = 3_600_000;
const MS_PER_DAY: u64 = 86_400_000;

/// Owns all UI-thread state for the Slint [`MainWindow`].
pub struct UiController {
    ipc: IpcClient,
    tray: TrayHandle,
    taskbar: TaskbarWidgetHandle,
    icons: IconCache,
    apps_model: Rc<VecModel<AppRow>>,
    rules_model: Rc<VecModel<RuleRow>>,
    usage_apps_model: Rc<VecModel<UsageAppRow>>,
    alerts_model: Rc<VecModel<AlertRow>>,
    recent_alerts_model: Rc<VecModel<AlertHistoryRow>>,
    alert_targets_model: Rc<VecModel<SharedString>>,

    connected: bool,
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

    usage_range_index: i32,
    usage_filter_app: Option<String>,
    usage_window_start_ms: u64,
    usage_window_step_ms: u64,
    usage_bucket_count: usize,
    usage_buckets: Vec<UsageBucket>,
    usage_all_top_apps: Vec<AppUsageSummary>,
    /// Bytes downloaded and uploaded since local midnight, as last queried.
    today_usage: Option<(u64, u64)>,

    alerts: Vec<AlertRule>,
    recent_fired: VecDeque<AlertFiredEvent>,
    alert_target_keys: Vec<Option<String>>,
}

impl UiController {
    /// Initializes models and empty charts on `win`.
    pub fn new(
        win: &MainWindow,
        ipc: IpcClient,
        tray: TrayHandle,
        taskbar: TaskbarWidgetHandle,
    ) -> Self {
        let apps_model = Rc::new(VecModel::default());
        let rules_model = Rc::new(VecModel::default());
        let usage_apps_model = Rc::new(VecModel::default());
        let alerts_model = Rc::new(VecModel::default());
        let recent_alerts_model = Rc::new(VecModel::default());
        let alert_targets_model =
            Rc::new(VecModel::from(vec![SharedString::from(
                "All applications (Total)",
            )]));

        win.set_apps(ModelRc::from(apps_model.clone()));
        win.set_rules(ModelRc::from(rules_model.clone()));
        win.set_usage_top_apps(ModelRc::from(usage_apps_model.clone()));
        win.set_alerts(ModelRc::from(alerts_model.clone()));
        win.set_recent_fired_alerts(ModelRc::from(recent_alerts_model.clone()));
        win.set_alert_target_options(ModelRc::from(
            alert_targets_model.clone(),
        ));

        let initial_settings = Settings {
            start_with_windows: autostart::is_enabled(),
            ..Settings::default()
        };
        win.set_start_with_windows(initial_settings.start_with_windows);
        win.set_minimize_to_tray(initial_settings.minimize_to_tray);
        win.set_show_taskbar_speed(initial_settings.show_taskbar_speed);
        win.set_taskbar_display_mode_index(taskbar_mode_to_index(
            initial_settings.taskbar_display_mode,
        ));
        win.set_retention_minute_days(SharedString::from(
            initial_settings.retention_minute_days.to_string(),
        ));
        win.set_retention_hour_days(SharedString::from(
            initial_settings.retention_hour_days.to_string(),
        ));

        let controller = Self {
            ipc,
            tray,
            taskbar,
            icons: IconCache::new(),
            apps_model,
            rules_model,
            usage_apps_model,
            alerts_model,
            recent_alerts_model,
            alert_targets_model,
            connected: false,
            snapshot: None,
            rules: HashMap::new(),
            global_limit: GlobalLimit::default(),
            paused: false,
            settings: initial_settings,
            known_names: HashMap::new(),
            known_exe_paths: HashMap::new(),
            total_history: VecDeque::with_capacity(HISTORY_CAPACITY),
            app_history: HashMap::new(),
            search_query: String::new(),
            active_only: false,
            sort_col: 1,
            sort_desc: true,
            selected_key: None,
            usage_range_index: 1,
            usage_filter_app: None,
            usage_window_start_ms: 0,
            usage_window_step_ms: MS_PER_HOUR,
            usage_bucket_count: 24,
            usage_buckets: Vec::new(),
            usage_all_top_apps: Vec::new(),
            today_usage: None,
            alerts: Vec::new(),
            recent_fired: VecDeque::new(),
            alert_target_keys: vec![None],
        };
        controller.refresh_charts(win);
        controller.refresh_usage_chart(win);
        controller
    }

    /// Handles a [`UiEvent`] delivered from the background IPC thread.
    pub fn handle_event(&mut self, win: &MainWindow, event: UiEvent) {
        match event {
            UiEvent::Connected(connected) => {
                self.connected = connected;
                win.set_connected(connected);
                if connected {
                    win.set_error_message(SharedString::new());
                    self.request_usage(win);
                }
                self.update_tray();
            }
            UiEvent::Tick(snapshot) => {
                self.record_tick(snapshot);
                self.refresh_live_view(win);
                self.refresh_rules_model();
                self.refresh_alert_target_options();
                self.update_tray();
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
                self.update_tray();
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
                self.update_tray();
            }
            UiEvent::Settings(mut settings) => {
                settings.start_with_windows = autostart::is_enabled();
                self.settings = settings.clone();
                let theme_idx = theme_to_index(settings.theme);
                win.invoke_apply_theme_preference(theme_idx);
                win.set_speed_unit_index(unit_to_index(settings.speed_unit));
                win.set_start_with_windows(settings.start_with_windows);
                win.set_minimize_to_tray(settings.minimize_to_tray);
                win.set_show_taskbar_speed(settings.show_taskbar_speed);
                win.set_taskbar_display_mode_index(taskbar_mode_to_index(
                    settings.taskbar_display_mode,
                ));
                win.set_retention_minute_days(SharedString::from(
                    settings.retention_minute_days.to_string(),
                ));
                win.set_retention_hour_days(SharedString::from(
                    settings.retention_hour_days.to_string(),
                ));
                self.refresh_live_view(win);
                self.refresh_rules_model();
                self.refresh_usage_chart(win);
                self.update_tray();
            }
            UiEvent::Usage(report) => {
                self.apply_usage_report(win, report);
            }
            UiEvent::TodayUsage(report) => {
                self.today_usage = Some(report.series.iter().fold(
                    (0, 0),
                    |(down, up): (u64, u64), pt| {
                        (
                            down.saturating_add(pt.bytes_down),
                            up.saturating_add(pt.bytes_up),
                        )
                    },
                ));
                self.update_tray();
            }
            UiEvent::Alerts(alerts) => {
                self.alerts = alerts;
                self.refresh_alerts_model(win);
            }
            UiEvent::AlertSaved(saved) => {
                if let Some(slot) =
                    self.alerts.iter_mut().find(|a| a.id == saved.id)
                {
                    *slot = saved;
                } else {
                    self.alerts.push(saved);
                }
                self.refresh_alerts_model(win);
            }
            UiEvent::AlertFired(evt) => {
                self.handle_alert_fired(win, evt);
            }
            UiEvent::Error(msg) => {
                win.set_error_message(SharedString::from(msg));
            }
        }
    }

    pub fn on_tab_changed(&mut self, win: &MainWindow, idx: i32) {
        if idx == 2 {
            self.request_usage(win);
        } else if idx == 3 {
            self.refresh_alert_target_options();
            self.ipc.send(RequestPayload::ListAlerts);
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
        self.refresh_usage_chart(win);
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    pub fn on_usage_range_selected(&mut self, win: &MainWindow, idx: i32) {
        self.usage_range_index = idx.clamp(0, 3);
        self.usage_filter_app = None;
        win.set_usage_range_index(self.usage_range_index);
        win.set_usage_filter_app_name(SharedString::new());
        self.request_usage(win);
    }

    pub fn on_usage_app_selected(&mut self, win: &MainWindow, app_key: String) {
        let key = app_key.to_lowercase();
        if self.usage_filter_app.as_deref() == Some(key.as_str()) {
            self.usage_filter_app = None;
            win.set_usage_filter_app_name(SharedString::new());
        } else {
            let name = self
                .known_names
                .get(&key)
                .cloned()
                .unwrap_or_else(|| display_name_from_key(&key));
            self.usage_filter_app = Some(key);
            win.set_usage_filter_app_name(SharedString::from(name));
        }
        self.refresh_usage_top_apps_model();
        self.request_usage(win);
    }

    pub fn on_usage_clear_filter(&mut self, win: &MainWindow) {
        self.usage_filter_app = None;
        win.set_usage_filter_app_name(SharedString::new());
        self.refresh_usage_top_apps_model();
        self.request_usage(win);
    }

    pub fn on_usage_refresh(&mut self, win: &MainWindow) {
        self.request_usage(win);
    }

    pub fn on_add_alert(&mut self, win: &MainWindow) {
        let raw_threshold = win.get_alert_draft_threshold_value();
        let unit = win.get_alert_draft_threshold_unit();
        let Some(threshold_bytes) = parse_bytes_threshold(&raw_threshold, unit)
        else {
            win.set_error_message(SharedString::from(
                "Enter a positive alert threshold (e.g. 500 MB or 5 GB).",
            ));
            return;
        };

        let target_idx = win.get_alert_draft_target_index().max(0) as usize;
        let app_key = self
            .alert_target_keys
            .get(target_idx)
            .and_then(|k| k.clone())
            .map(AppKey);
        let period = index_to_alert_period(win.get_alert_draft_period_index());

        self.ipc.send(RequestPayload::SetAlert {
            alert: AlertRule {
                id: 0,
                app_key,
                period,
                threshold_bytes,
                enabled: true,
            },
        });
        win.set_error_message(SharedString::new());
    }

    pub fn on_toggle_alert_enabled(&mut self, id: i32, enabled: bool) {
        let id64 = i64::from(id);
        if let Some(existing) = self.alerts.iter().find(|a| a.id == id64) {
            let mut updated = existing.clone();
            updated.enabled = enabled;
            self.ipc.send(RequestPayload::SetAlert { alert: updated });
        }
    }

    pub fn on_delete_alert(&mut self, win: &MainWindow, id: i32) {
        let id64 = i64::from(id);
        self.alerts.retain(|a| a.id != id64);
        self.refresh_alerts_model(win);
        self.ipc.send(RequestPayload::DeleteAlert { id: id64 });
    }

    pub fn on_clear_recent_fired(&mut self) {
        self.recent_fired.clear();
        self.recent_alerts_model.set_vec(Vec::new());
    }

    pub fn on_speed_unit_selected(&mut self, win: &MainWindow, idx: i32) {
        self.settings.speed_unit = index_to_unit(idx);
        self.refresh_live_view(win);
        self.refresh_rules_model();
        self.update_tray();
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    pub fn on_start_with_windows_toggled(
        &mut self,
        win: &MainWindow,
        enabled: bool,
    ) {
        match autostart::set_enabled(enabled) {
            Ok(()) => {
                self.settings.start_with_windows = enabled;
                win.set_start_with_windows(enabled);
                win.set_error_message(SharedString::new());
                self.ipc.send(RequestPayload::UpdateSettings {
                    settings: self.settings.clone(),
                });
            }
            Err(err) => {
                win.set_start_with_windows(self.settings.start_with_windows);
                win.set_error_message(SharedString::from(format!(
                    "Failed to update Windows startup setting: {err}"
                )));
            }
        }
    }

    pub fn on_minimize_to_tray_toggled(
        &mut self,
        win: &MainWindow,
        enabled: bool,
    ) {
        self.settings.minimize_to_tray = enabled;
        win.set_minimize_to_tray(enabled);
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    pub fn on_show_taskbar_speed_toggled(
        &mut self,
        win: &MainWindow,
        enabled: bool,
    ) {
        self.settings.show_taskbar_speed = enabled;
        win.set_show_taskbar_speed(enabled);
        self.update_tray();
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    pub fn on_taskbar_display_mode_selected(
        &mut self,
        win: &MainWindow,
        idx: i32,
    ) {
        self.settings.taskbar_display_mode = index_to_taskbar_mode(idx);
        win.set_taskbar_display_mode_index(idx);
        self.update_tray();
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    /// Cycles the taskbar speed display mode from the taskbar context menu.
    pub fn toggle_taskbar_mode(&mut self, win: &MainWindow) {
        let next_idx = match self.settings.taskbar_display_mode {
            TaskbarDisplayMode::DownloadOnly => 1,
            TaskbarDisplayMode::DownloadAndUpload => 0,
        };
        self.on_taskbar_display_mode_selected(win, next_idx);
    }

    pub fn on_save_retention(&mut self, win: &MainWindow) {
        let min_days = win
            .get_retention_minute_days()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&d| (1..=365).contains(&d));
        let hour_days = win
            .get_retention_hour_days()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&d| (1..=3650).contains(&d));

        let (Some(min_days), Some(hour_days)) = (min_days, hour_days) else {
            win.set_retention_saved_notice(SharedString::new());
            win.set_error_message(SharedString::from(
                "Enter valid day counts (per-minute: 1–365, per-hour: 1–3650).",
            ));
            return;
        };

        self.settings.retention_minute_days = min_days;
        self.settings.retention_hour_days = hour_days;
        win.set_error_message(SharedString::new());
        win.set_retention_saved_notice(SharedString::from(format!(
            "Saved ({min_days}d minute / {hour_days}d hourly)"
        )));
        self.ipc.send(RequestPayload::UpdateSettings {
            settings: self.settings.clone(),
        });
    }

    /// Returns `true` when closing the main window should hide to the system
    /// tray instead of quitting the application.
    pub fn should_minimize_to_tray(&self) -> bool {
        self.settings.minimize_to_tray
    }

    /// Toggles global shaping pause when invoked from the system tray menu.
    pub fn toggle_pause_from_tray(&self) {
        if self.connected {
            self.ipc.send(RequestPayload::SetPaused {
                paused: !self.paused,
            });
        }
    }

    fn update_tray(&self) {
        let unit = self.settings.speed_unit;
        let (down, up) = self
            .snapshot
            .as_ref()
            .map_or((0, 0), |s| (s.total_down_bps, s.total_up_bps));

        let tooltip = if !self.connected {
            "NetMonitor (Service disconnected)".to_string()
        } else {
            let suffix = if self.paused { " [Paused]" } else { "" };
            format!(
                "NetMonitor{suffix}\n↓ {}  ↑ {}",
                format_speed(down, unit),
                format_speed(up, unit),
            )
        };
        self.tray.update_state(tooltip, self.paused, self.connected);

        self.taskbar.update(TaskbarWidgetState {
            visible: self.settings.show_taskbar_speed,
            mode: self.settings.taskbar_display_mode,
            down_text: format_speed_compact(down, unit),
            up_text: format_speed_compact(up, unit),
            paused: self.paused,
            connected: self.connected,
            hover_text: self.today_usage_text(),
        });
    }

    fn today_usage_text(&self) -> String {
        if !self.connected {
            return "NetMonitor service is not connected".to_string();
        }
        match self.today_usage {
            Some((down, up)) => format!(
                "Today: {}\n↓ {}   ↑ {}",
                format_bytes(down.saturating_add(up)),
                format_bytes(down),
                format_bytes(up),
            ),
            None => "Today: …".to_string(),
        }
    }

    /// Queries the traffic since local midnight for the speed meter's hover tip.
    pub fn request_today_usage(&mut self) {
        if !self.connected {
            return;
        }
        // An old total may be yesterday's, so never show it as today's.
        self.today_usage = None;
        let now_ms = unix_now_ms();
        let from_ms =
            local_midnight_ms().unwrap_or(now_ms - now_ms % MS_PER_DAY);
        // Hourly buckets start on UTC hours, which local midnight misses in
        // time zones with a half-hour offset.
        let granularity = if from_ms.is_multiple_of(MS_PER_HOUR) {
            UsageGranularity::Hour
        } else {
            UsageGranularity::Minute
        };
        self.ipc.send_today_usage(RequestPayload::GetUsage {
            app_key: None,
            from_ms,
            to_ms: now_ms,
            granularity,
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

    fn request_usage(&mut self, win: &MainWindow) {
        let now_ms = unix_now_ms();
        let (granularity, step_ms, count, labels) = match self.usage_range_index
        {
            0 => (
                UsageGranularity::Minute,
                MS_PER_MINUTE,
                60usize,
                ("-60m", "-30m", "Now"),
            ),
            2 => (
                UsageGranularity::Day,
                MS_PER_DAY,
                7usize,
                ("7d ago", "3d ago", "Today"),
            ),
            3 => (
                UsageGranularity::Day,
                MS_PER_DAY,
                30usize,
                ("30d ago", "15d ago", "Today"),
            ),
            _ => (
                UsageGranularity::Hour,
                MS_PER_HOUR,
                24usize,
                ("-24h", "-12h", "Now"),
            ),
        };

        let end_bucket = now_ms - (now_ms % step_ms);
        let start_bucket =
            end_bucket.saturating_sub(((count - 1) as u64) * step_ms);
        self.usage_window_start_ms = start_bucket;
        self.usage_window_step_ms = step_ms;
        self.usage_bucket_count = count;

        win.set_usage_axis_start_label(SharedString::from(labels.0));
        win.set_usage_axis_mid_label(SharedString::from(labels.1));
        win.set_usage_axis_end_label(SharedString::from(labels.2));

        self.ipc.send(RequestPayload::GetUsage {
            app_key: self.usage_filter_app.clone().map(AppKey),
            from_ms: start_bucket,
            to_ms: now_ms,
            granularity,
        });
    }

    fn apply_usage_report(&mut self, win: &MainWindow, report: UsageReport) {
        for app in &report.top_apps {
            let key = app.app_key.0.to_lowercase();
            self.known_names
                .entry(key.clone())
                .or_insert_with(|| app.display_name.clone());
            if let Some(path) = &app.exe_path {
                self.known_exe_paths
                    .entry(key)
                    .or_insert_with(|| path.clone());
            }
        }
        self.refresh_alert_target_options();

        if self.usage_filter_app.is_none() {
            self.usage_all_top_apps = report.top_apps;
        }

        let mut total_down = 0u64;
        let mut total_up = 0u64;
        let mut buckets = vec![UsageBucket::default(); self.usage_bucket_count];
        for pt in &report.series {
            total_down = total_down.saturating_add(pt.bytes_down);
            total_up = total_up.saturating_add(pt.bytes_up);
            if pt.timestamp_ms >= self.usage_window_start_ms
                && self.usage_window_step_ms > 0
            {
                let idx = ((pt.timestamp_ms - self.usage_window_start_ms)
                    / self.usage_window_step_ms)
                    as usize;
                if let Some(slot) = buckets.get_mut(idx) {
                    slot.bytes_down =
                        slot.bytes_down.saturating_add(pt.bytes_down);
                    slot.bytes_up = slot.bytes_up.saturating_add(pt.bytes_up);
                }
            }
        }

        self.usage_buckets = buckets;
        let total = total_down.saturating_add(total_up);
        win.set_usage_total_bytes_text(SharedString::from(format_bytes(total)));
        win.set_usage_down_bytes_text(SharedString::from(format_bytes(
            total_down,
        )));
        win.set_usage_up_bytes_text(SharedString::from(format_bytes(total_up)));

        self.refresh_usage_chart(win);
        self.refresh_usage_top_apps_model();
    }

    fn refresh_usage_chart(&self, win: &MainWindow) {
        let is_dark = win.get_is_dark_mode();
        let (img, y_max) = render_usage_bar_chart(
            &self.usage_buckets,
            USAGE_CHART_W,
            USAGE_CHART_H,
            is_dark,
        );
        win.set_usage_chart(img);
        win.set_usage_chart_max_label(SharedString::from(format_bytes(y_max)));
        win.set_usage_chart_mid_label(SharedString::from(format_bytes(
            y_max / 2,
        )));
    }

    fn refresh_usage_top_apps_model(&mut self) {
        let grand_total: u64 = self
            .usage_all_top_apps
            .iter()
            .map(|a| a.bytes_down.saturating_add(a.bytes_up))
            .sum();

        let rows: Vec<UsageAppRow> = self
            .usage_all_top_apps
            .iter()
            .map(|app| {
                let key = app.app_key.0.to_lowercase();
                let total = app.bytes_down.saturating_add(app.bytes_up);
                let share = if grand_total > 0 {
                    total as f32 / grand_total as f32
                } else {
                    0.0
                };
                let icon = self.icons.icon_for(&key, app.exe_path.as_deref());
                UsageAppRow {
                    app_key: SharedString::from(&key),
                    display_name: SharedString::from(&app.display_name),
                    exe_path: SharedString::from(
                        app.exe_path.as_deref().unwrap_or(""),
                    ),
                    icon,
                    down_text: SharedString::from(format_bytes(app.bytes_down)),
                    up_text: SharedString::from(format_bytes(app.bytes_up)),
                    total_text: SharedString::from(format_bytes(total)),
                    share_percent: share,
                    share_text: SharedString::from(format!(
                        "{:.0}%",
                        share * 100.0
                    )),
                    is_selected: self.usage_filter_app.as_deref()
                        == Some(key.as_str()),
                }
            })
            .collect();
        self.usage_apps_model.set_vec(rows);
    }

    fn refresh_alerts_model(&mut self, win: &MainWindow) {
        let active_count = self.alerts.iter().filter(|a| a.enabled).count();
        win.set_alerts_count(active_count as i32);

        let rows: Vec<AlertRow> = self
            .alerts
            .iter()
            .map(|alert| match &alert.app_key {
                Some(app_key) => {
                    let key = app_key.0.to_lowercase();
                    let name = self
                        .known_names
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| display_name_from_key(&key));
                    let exe_path =
                        self.known_exe_paths.get(&key).cloned().or_else(|| {
                            key.contains('\\').then(|| key.clone())
                        });
                    let icon = self.icons.icon_for(&key, exe_path.as_deref());
                    AlertRow {
                        id: alert.id as i32,
                        target_name: SharedString::from(name),
                        target_subtitle: SharedString::from(
                            exe_path.unwrap_or(key),
                        ),
                        icon,
                        period_text: SharedString::from(format_alert_period(
                            alert.period,
                        )),
                        threshold_text: SharedString::from(format_bytes(
                            alert.threshold_bytes,
                        )),
                        enabled: alert.enabled,
                    }
                }
                None => AlertRow {
                    id: alert.id as i32,
                    target_name: SharedString::from("All applications (Total)"),
                    target_subtitle: SharedString::from(
                        "Combined machine download + upload",
                    ),
                    icon: self.icons.icon_for("system", None),
                    period_text: SharedString::from(format_alert_period(
                        alert.period,
                    )),
                    threshold_text: SharedString::from(format_bytes(
                        alert.threshold_bytes,
                    )),
                    enabled: alert.enabled,
                },
            })
            .collect();
        self.alerts_model.set_vec(rows);
    }

    fn refresh_alert_target_options(&mut self) {
        let mut entries: Vec<(String, String)> = self
            .known_names
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        entries.sort_by(|a, b| {
            a.1.to_lowercase()
                .cmp(&b.1.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut new_keys: Vec<Option<String>> =
            Vec::with_capacity(entries.len() + 1);
        new_keys.push(None);
        for (k, _) in &entries {
            new_keys.push(Some(k.clone()));
        }

        if new_keys == self.alert_target_keys {
            return;
        }

        let mut labels: Vec<SharedString> =
            Vec::with_capacity(entries.len() + 1);
        labels.push(SharedString::from("All applications (Total)"));
        for (_, name) in entries {
            labels.push(SharedString::from(name));
        }

        self.alert_target_keys = new_keys;
        self.alert_targets_model.set_vec(labels);
    }

    fn handle_alert_fired(&mut self, win: &MainWindow, evt: AlertFiredEvent) {
        let period_label = format_alert_period(evt.period);
        let used_text = format_bytes(evt.used_bytes);
        let thresh_text = format_bytes(evt.threshold_bytes);

        let title = format!("NetMonitor alert: {}", evt.display_name);
        let body = format!(
            "{period_label} usage reached {used_text} (limit: {thresh_text})"
        );
        notify::show_toast(title, body.clone());

        win.set_alert_banner_message(SharedString::from(format!(
            "{} — {body}",
            evt.display_name
        )));

        self.recent_fired.push_front(evt);
        while self.recent_fired.len() > MAX_RECENT_ALERTS {
            self.recent_fired.pop_back();
        }
        let rows: Vec<AlertHistoryRow> = self
            .recent_fired
            .iter()
            .map(|item| AlertHistoryRow {
                target_name: SharedString::from(&item.display_name),
                period_text: SharedString::from(format_alert_period(
                    item.period,
                )),
                detail_text: SharedString::from(format!(
                    "Used {} (threshold: {})",
                    format_bytes(item.used_bytes),
                    format_bytes(item.threshold_bytes),
                )),
                time_text: SharedString::from(format_utc_hms(
                    item.timestamp_ms,
                )),
            })
            .collect();
        self.recent_alerts_model.set_vec(rows);
    }
}

/// Unix time of the last local midnight, honoring daylight saving changes.
fn local_midnight_ms() -> Option<u64> {
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    const FILETIME_TICKS_PER_MS: u64 = 10_000;

    let now = unsafe { GetLocalTime() };
    let midnight = SYSTEMTIME {
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
        ..now
    };
    let mut utc = SYSTEMTIME::default();
    let mut file_time = FILETIME::default();
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &midnight, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut file_time).ok()?;
    }
    let ticks = (u64::from(file_time.dwHighDateTime) << 32)
        | u64::from(file_time.dwLowDateTime);
    Some(ticks.checked_sub(UNIX_EPOCH_AS_FILETIME)? / FILETIME_TICKS_PER_MS)
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn index_to_alert_period(idx: i32) -> AlertPeriod {
    match idx {
        1 => AlertPeriod::Weekly,
        2 => AlertPeriod::Monthly,
        _ => AlertPeriod::Daily,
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

fn taskbar_mode_to_index(mode: TaskbarDisplayMode) -> i32 {
    match mode {
        TaskbarDisplayMode::DownloadOnly => 0,
        TaskbarDisplayMode::DownloadAndUpload => 1,
    }
}

fn index_to_taskbar_mode(idx: i32) -> TaskbarDisplayMode {
    match idx {
        1 => TaskbarDisplayMode::DownloadAndUpload,
        _ => TaskbarDisplayMode::DownloadOnly,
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

    #[test]
    fn local_midnight_is_the_last_one() {
        let midnight = local_midnight_ms().expect("local midnight");
        let since = unix_now_ms() - midnight;
        // The day daylight saving time ends is 25 hours long.
        assert!(since < 25 * MS_PER_HOUR, "{since} ms ago");
        assert!(midnight.is_multiple_of(15 * MS_PER_MINUTE));
    }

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
