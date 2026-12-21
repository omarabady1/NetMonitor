#![windows_subsystem = "windows"]

//! Native Windows 11 Fluent desktop UI for NetMonitor built with Slint.

mod chart;
mod controller;
mod format;
mod icons;
mod ipc;
mod notify;

use std::cell::RefCell;
use std::rc::Rc;

use tracing_subscriber::EnvFilter;

use crate::controller::UiController;
use crate::ipc::IpcClient;

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let win = MainWindow::new()?;
    let win_weak = win.as_weak();

    let ipc = IpcClient::start(move |event| {
        let win_weak = win_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = win_weak.upgrade() {
                dispatch_event(&win, event);
            }
        });
    });

    let controller = Rc::new(RefCell::new(UiController::new(&win, ipc)));
    EVENT_CONTROLLER.with(|cell| {
        *cell.borrow_mut() = Some(Rc::clone(&controller));
    });

    wire_callbacks(&win, &controller);
    win.run()?;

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

fn wire_callbacks(win: &MainWindow, controller: &Rc<RefCell<UiController>>) {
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
