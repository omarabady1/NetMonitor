#![windows_subsystem = "windows"]

//! Native Windows 11 Fluent desktop UI for NetMonitor built with Slint.

mod autostart;
mod bubble;
mod chart;
mod controller;
mod dock;

mod format;
mod icons;
mod ipc;
mod notify;
mod single_instance;
mod taskbar_widget;
mod tray;

use std::cell::RefCell;
use std::rc::Rc;

use slint::CloseRequestResponse;
use tracing_subscriber::EnvFilter;

use crate::controller::UiController;
use crate::ipc::IpcClient;
use crate::single_instance::SingleInstanceGuard;
use crate::taskbar_widget::{TaskbarCommand, TaskbarWidgetHandle};
use crate::tray::{TrayCommand, TrayHandle};

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let Some(_instance_guard) =
        SingleInstanceGuard::acquire_or_activate_existing()
    else {
        return Ok(());
    };

    let start_minimized =
        std::env::args().any(|arg| arg.eq_ignore_ascii_case("--minimized"));

    let win = MainWindow::new()?;
    let win_weak_ipc = win.as_weak();

    let ipc = IpcClient::start(move |event| {
        let win_weak = win_weak_ipc.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = win_weak.upgrade() {
                dispatch_event(&win, event);
            }
        });
    });

    let win_weak_tray = win.as_weak();
    let tray = TrayHandle::start(move |cmd| {
        let win_weak = win_weak_tray.clone();
        let _ = slint::invoke_from_event_loop(move || {
            handle_tray_command(&win_weak, cmd);
        });
    });

    let win_weak_tb = win.as_weak();
    let taskbar = TaskbarWidgetHandle::start(move |cmd| {
        let win_weak = win_weak_tb.clone();
        let _ = slint::invoke_from_event_loop(move || {
            handle_taskbar_command(&win_weak, cmd);
        });
    });

    let controller = Rc::new(RefCell::new(UiController::new(
        &win,
        ipc,
        tray.clone(),
        taskbar.clone(),
    )));
    EVENT_CONTROLLER.with(|cell| {
        *cell.borrow_mut() = Some(Rc::clone(&controller));
    });

    wire_callbacks(&win, &controller, &tray, &taskbar);
    wire_close_handler(&win, &controller);

    if !start_minimized {
        win.show()?;
    }
    slint::run_event_loop_until_quit()?;

    taskbar.shutdown();
    tray.shutdown();
    EVENT_CONTROLLER.with(|cell| {
        *cell.borrow_mut() = None;
    });
    Ok(())
}

thread_local! {
    static EVENT_CONTROLLER: RefCell<Option<Rc<RefCell<UiController>>>> =
        const { RefCell::new(None) };
}

fn dispatch_event(win: &MainWindow, event: ipc::UiEvent) {
    EVENT_CONTROLLER.with(|cell| {
        if let Some(ctrl) = cell.borrow().as_ref() {
            ctrl.borrow_mut().handle_event(win, event);
        }
    });
}

fn handle_tray_command(win_weak: &slint::Weak<MainWindow>, cmd: TrayCommand) {
    match cmd {
        TrayCommand::ShowWindow => {
            if let Some(win) = win_weak.upgrade() {
                win.window().set_minimized(false);
                let _ = win.show();
                single_instance::focus_main_window();
            }
        }
        TrayCommand::TogglePause => {
            EVENT_CONTROLLER.with(|cell| {
                if let Some(ctrl) = cell.borrow().as_ref() {
                    ctrl.borrow().toggle_pause_from_tray();
                }
            });
        }
        TrayCommand::Quit => {
            let _ = slint::quit_event_loop();
        }
    }
}

fn handle_taskbar_command(
    win_weak: &slint::Weak<MainWindow>,
    cmd: TaskbarCommand,
) {
    match cmd {
        TaskbarCommand::ShowWindow => {
            handle_tray_command(win_weak, TrayCommand::ShowWindow);
        }
        TaskbarCommand::Hovered => {
            EVENT_CONTROLLER.with(|cell| {
                if let Some(ctrl) = cell.borrow().as_ref() {
                    ctrl.borrow_mut().request_today_usage();
                }
            });
        }
        TaskbarCommand::ToggleMode => {
            if let Some(win) = win_weak.upgrade() {
                EVENT_CONTROLLER.with(|cell| {
                    if let Some(ctrl) = cell.borrow().as_ref() {
                        ctrl.borrow_mut().toggle_taskbar_mode(&win);
                    }
                });
            }
        }
        TaskbarCommand::TogglePause => {
            handle_tray_command(win_weak, TrayCommand::TogglePause);
        }
        TaskbarCommand::HideWidget => {
            if let Some(win) = win_weak.upgrade() {
                EVENT_CONTROLLER.with(|cell| {
                    if let Some(ctrl) = cell.borrow().as_ref() {
                        ctrl.borrow_mut()
                            .on_show_taskbar_speed_toggled(&win, false);
                    }
                });
            }
        }
        TaskbarCommand::Quit => {
            let _ = slint::quit_event_loop();
        }
    }
}

fn wire_close_handler(
    win: &MainWindow,
    controller: &Rc<RefCell<UiController>>,
) {
    let ctrl = Rc::clone(controller);
    win.window().on_close_requested(move || {
        if ctrl.borrow().should_minimize_to_tray() {
            CloseRequestResponse::HideWindow
        } else {
            let _ = slint::quit_event_loop();
            CloseRequestResponse::HideWindow
        }
    });
}

fn wire_callbacks(
    win: &MainWindow,
    controller: &Rc<RefCell<UiController>>,
    tray: &TrayHandle,
    taskbar: &TaskbarWidgetHandle,
) {
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_tab_changed(move |idx| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_tab_changed(&w, idx);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_search_changed(move |q| {
            ctrl.borrow_mut().on_search_changed(q.to_string());
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_active_only_toggled(move |v| {
            ctrl.borrow_mut().on_active_only_toggled(v);
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_pause_toggled(move |paused| {
            ctrl.borrow_mut().on_pause_toggled(paused);
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_sort_clicked(move |col| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_sort_clicked(&w, col);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_row_clicked(move |key| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_row_clicked(&w, key.to_string());
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_close_inspector(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_close_inspector(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_block_clicked(move |key| {
            ctrl.borrow_mut().on_block_clicked(key.to_string());
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_open_limit_dialog(move |key| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_open_limit_dialog(&w, key.to_string());
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_save_limit_dialog(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_save_limit_dialog(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_remove_limit_dialog(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_remove_limit_dialog(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_save_global_limit(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_save_global_limit(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_clear_global_limit(move || {
            ctrl.borrow_mut().on_clear_global_limit();
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_toggle_rule_enabled(move |key, enabled| {
            ctrl.borrow_mut()
                .on_toggle_rule_enabled(key.to_string(), enabled);
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_delete_rule(move |key| {
            ctrl.borrow_mut().on_delete_rule(key.to_string());
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_usage_range_selected(move |idx| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_usage_range_selected(&w, idx);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_usage_app_selected(move |key| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_usage_app_selected(&w, key.to_string());
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_usage_clear_filter(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_usage_clear_filter(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_usage_refresh_clicked(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_usage_refresh(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_add_alert(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_add_alert(&w);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_toggle_alert_enabled(move |id, enabled| {
            ctrl.borrow_mut().on_toggle_alert_enabled(id, enabled);
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_delete_alert(move |id| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_delete_alert(&w, id);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        win.on_clear_recent_fired(move || {
            ctrl.borrow_mut().on_clear_recent_fired();
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_theme_selected(move |idx| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_theme_selected(&w, idx);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_speed_unit_selected(move |idx| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_speed_unit_selected(&w, idx);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_start_with_windows_toggled(move |enabled| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_start_with_windows_toggled(&w, enabled);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_minimize_to_tray_toggled(move |enabled| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_minimize_to_tray_toggled(&w, enabled);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_show_taskbar_speed_toggled(move |enabled| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_show_taskbar_speed_toggled(&w, enabled);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_taskbar_display_mode_selected(move |idx| {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_taskbar_display_mode_selected(&w, idx);
            }
        });
    }
    {
        let ctrl = Rc::clone(controller);
        let weak = win.as_weak();
        win.on_save_retention(move || {
            if let Some(w) = weak.upgrade() {
                ctrl.borrow_mut().on_save_retention(&w);
            }
        });
    }
    {
        let tray = tray.clone();
        let taskbar = taskbar.clone();
        win.on_quit_requested(move || {
            taskbar.shutdown();
            tray.shutdown();
            let _ = slint::quit_event_loop();
        });
    }
    {
        let weak = win.as_weak();
        win.on_dismiss_error(move || {
            if let Some(w) = weak.upgrade() {
                w.set_error_message(slint::SharedString::new());
            }
        });
    }
    {
        let weak = win.as_weak();
        win.on_dismiss_alert_banner(move || {
            if let Some(w) = weak.upgrade() {
                w.set_alert_banner_message(slint::SharedString::new());
            }
        });
    }
}
