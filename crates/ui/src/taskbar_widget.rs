//! Native Windows 10/11 embedded taskbar speed meter modeled after
//! TrafficMonitor's Win11 taskbar window (`SetParent` into `Shell_TrayWnd`,
//! `LWA_COLORKEY` transparency, and ClearType double-buffered GDI rendering).
//!
//! While the RustyFiles dock stands in for the taskbar, the meter is a floating
//! pill beside it instead (see [`crate::dock`]). A meter window serves one host
//! for its whole life: when the host changes, or takes the embedded window down
//! with it, the thread creates a new one.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use protocol::TaskbarDisplayMode;
use tracing::warn;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS,
    FONT_QUALITY, FW_NORMAL, FillRect, GetDC, GetDeviceCaps, GetMonitorInfoW,
    GetTextExtentPoint32W, InvalidateRect, LOGPIXELSY,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, OUT_TT_PRECIS,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, DispatchMessageW, FindWindowExW, FindWindowW, GA_ROOT,
    GW_HWNDPREV, GWLP_USERDATA, GetAncestor, GetCursorPos, GetForegroundWindow,
    GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
    IDC_ARROW, IsWindow, KillTimer, LWA_COLORKEY, LoadCursorW, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SW_HIDE,
    SW_SHOWNA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow,
    SetLayeredWindowAttributes, SetMenuDefaultItem, SetParent, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
};
use windows::core::PCWSTR;

use crate::bubble::{self, Line, Style};
use crate::dock::{self, Dock, DockState};

const WIDGET_CLASS: &str = "NetMonitorTaskbarSpeed";
const WM_APP_REFRESH: u32 = WM_APP + 10;
// The pointer comes and goes, and the dock hides, slides and resizes, without
// telling the meter, so it looks for itself.
const SYNC_MS: u32 = 250;
const RECREATE_DELAY: Duration = Duration::from_millis(500);

const MENU_OPEN: usize = 2001;
const MENU_TOGGLE_MODE: usize = 2002;
const MENU_TOGGLE_PAUSE: usize = 2003;
const MENU_HIDE: usize = 2004;
const MENU_QUIT: usize = 2005;

// Non-zero near-black avoids Windows 11 dark-mode right-click issues with
// pure RGB(0, 0, 0) color-keyed layered windows (same trick as TrafficMonitor).
const DARK_COLOR_KEY: u32 = 0x0000_0001;
const LIGHT_COLOR_KEY: u32 = 0x00D3_D2D2; // RGB(210, 210, 211)

/// User actions emitted from the embedded taskbar speed meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarCommand {
    /// The pointer came to rest on the meter: refresh its hover text.
    Hovered,
    /// Open and focus the NetMonitor main window.
    ShowWindow,
    /// Toggle between Download-only and Download+Upload display modes.
    ToggleMode,
    /// Toggle global shaping pause state.
    TogglePause,
    /// Hide the taskbar speed meter and persist the preference.
    HideWidget,
    /// Quit the NetMonitor desktop app completely.
    Quit,
}

/// Live data displayed inside the embedded taskbar speed meter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskbarWidgetState {
    /// Whether the taskbar meter should be shown.
    pub visible: bool,
    /// Single-line download or two-line download + upload display mode.
    pub mode: TaskbarDisplayMode,
    /// Compact formatted download speed (e.g. `"2.9 K/s"`).
    pub down_text: String,
    /// Compact formatted upload speed (e.g. `"1.2 K/s"`).
    pub up_text: String,
    /// Whether shaping is globally paused.
    pub paused: bool,
    /// Whether the background service is connected.
    pub connected: bool,
    /// Text of the tip shown while the pointer is over the meter.
    pub hover_text: String,
}

impl Default for TaskbarWidgetState {
    fn default() -> Self {
        Self {
            visible: true,
            mode: TaskbarDisplayMode::DownloadOnly,
            down_text: "0.0 K/s".to_string(),
            up_text: "0.0 K/s".to_string(),
            paused: false,
            connected: false,
            hover_text: String::new(),
        }
    }
}

struct SharedWidget {
    state: TaskbarWidgetState,
    hwnd_raw: isize,
    shutdown: bool,
}

type CommandSink = Arc<dyn Fn(TaskbarCommand) + Send + Sync>;

/// What a meter window is attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    Taskbar,
    Dock,
}

/// Everything the dock pill's picture depends on.
#[derive(PartialEq, Eq)]
struct DrawnPill {
    rect: RECT,
    state: TaskbarWidgetState,
    light: bool,
}

/// Where the pointer is in relation to the meter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hover {
    Away,
    /// Just arrived; the tip follows if the pointer stays.
    Waiting,
    Showing,
    /// The meter was clicked; no tip until the pointer has left.
    Dismissed,
}

impl Hover {
    fn next(self, pointer_over: bool) -> Self {
        match (self, pointer_over) {
            (_, false) => Self::Away,
            (Self::Away, true) => Self::Waiting,
            (Self::Waiting | Self::Showing, true) => Self::Showing,
            (Self::Dismissed, true) => Self::Dismissed,
        }
    }
}

/// The tip's window, destroyed when dropped.
struct Tip {
    hwnd: HWND,
    drawn: Option<(RECT, String, bool)>,
}

impl Drop for Tip {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

struct WidgetUserData {
    shared: Arc<Mutex<SharedWidget>>,
    on_command: CommandSink,
    host: Host,
    drawn_pill: Option<DrawnPill>,
    hover: Hover,
    tip: Option<Tip>,
    shell_tray_raw: isize,
    embedded: bool,
    shown: bool,
    light_taskbar: bool,
    last_rect: (i32, i32, i32, i32),
    last_mode: TaskbarDisplayMode,
    taskbar_created_msg: u32,
}

/// Handle controlling the embedded Windows taskbar speed meter thread.
#[derive(Clone)]
pub struct TaskbarWidgetHandle {
    shared: Arc<Mutex<SharedWidget>>,
}

impl TaskbarWidgetHandle {
    /// Spawns the dedicated Win32 thread hosting the taskbar speed meter.
    pub fn start(
        on_command: impl Fn(TaskbarCommand) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Mutex::new(SharedWidget {
            state: TaskbarWidgetState::default(),
            hwnd_raw: 0,
            shutdown: false,
        }));
        let thread_shared = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("nm-taskbar-meter".to_string())
            .spawn(move || {
                run_widget_thread(thread_shared, Arc::new(on_command));
            });
        Self { shared }
    }

    /// Updates the displayed speeds, visibility, and mode.
    pub fn update(&self, next: TaskbarWidgetState) {
        let hwnd_raw = {
            let mut guard =
                self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.state == next {
                return;
            }
            guard.state = next;
            guard.hwnd_raw
        };
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = unsafe {
                PostMessageW(Some(hwnd), WM_APP_REFRESH, WPARAM(0), LPARAM(0))
            };
        }
    }

    /// Destroys the taskbar widget window and stops its background thread.
    pub fn shutdown(&self) {
        let hwnd_raw = {
            let mut guard =
                self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            guard.hwnd_raw
        };
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = unsafe {
                PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
            };
        }
    }
}

fn run_widget_thread(
    shared: Arc<Mutex<SharedWidget>>,
    on_command: CommandSink,
) {
    let hmodule = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => m,
        Err(err) => {
            warn!(error = %err, "GetModuleHandleW failed for taskbar widget");
            return;
        }
    };
    let hinstance = HINSTANCE(hmodule.0);

    let class_name = to_wide_nul(WIDGET_CLASS);
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(widget_wnd_proc),
        hInstance: hinstance,
        hCursor: cursor,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    while run_widget_window(hinstance, &class_name, &shared, &on_command) {
        std::thread::sleep(RECREATE_DELAY);
    }
}

/// Runs one meter window until it is destroyed. Returns whether another one
/// should take its place.
fn run_widget_window(
    hinstance: HINSTANCE,
    class_name: &[u16],
    shared: &Arc<Mutex<SharedWidget>>,
    on_command: &CommandSink,
) -> bool {
    let host = wanted_host(&dock::locate());
    let mut ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    if host == Host::Dock {
        ex_style |= WS_EX_TOPMOST;
    }
    let hwnd = match unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            72,
            24,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            warn!(error = %err, "CreateWindowExW failed for taskbar widget");
            return false;
        }
    };

    {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown {
            let _ = unsafe { DestroyWindow(hwnd) };
            return false;
        }
        guard.hwnd_raw = hwnd.0 as isize;
    }

    let tb_msg = to_wide_nul("TaskbarCreated");
    let taskbar_created_msg =
        unsafe { RegisterWindowMessageW(PCWSTR(tb_msg.as_ptr())) };

    let light_taskbar = is_light_taskbar();
    // The dock's pill is composited per pixel, which a color key would prevent.
    if host == Host::Taskbar {
        apply_color_key(hwnd, light_taskbar);
    }

    let user_data = Box::new(WidgetUserData {
        shared: Arc::clone(shared),
        on_command: Arc::clone(on_command),
        host,
        drawn_pill: None,
        hover: Hover::Away,
        tip: None,
        shell_tray_raw: 0,
        embedded: false,
        shown: false,
        light_taskbar,
        last_rect: (0, 0, 0, 0),
        last_mode: TaskbarDisplayMode::DownloadOnly,
        taskbar_created_msg,
    });
    let user_ptr = Box::into_raw(user_data);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_ptr as isize);
    }
    // The timer belongs to the thread, not the window: when the process owning
    // the taskbar dies, the embedded window goes with it without a WM_DESTROY.
    let timer = unsafe { SetTimer(None, 0, SYNC_MS, None) };

    sync_layout(hwnd, unsafe { &mut *user_ptr }, true);

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if msg.message == WM_TIMER && msg.wParam.0 == timer {
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                break;
            }
            let data = unsafe { &mut *user_ptr };
            sync_layout(hwnd, data, false);
            sync_hover(hwnd, data);
            sync_tip(hwnd, data);
            continue;
        }
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }

    let _ = unsafe { KillTimer(None, timer) };
    let _ = unsafe { Box::from_raw(user_ptr) };
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    guard.hwnd_raw = 0;
    !guard.shutdown
}

fn wanted_host(dock: &DockState) -> Host {
    match dock {
        DockState::Absent => Host::Taskbar,
        DockState::Hidden | DockState::Visible(_) => Host::Dock,
    }
}

unsafe extern "system" fn widget_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
        as *mut WidgetUserData;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let data = unsafe { &mut *ptr };

    if data.taskbar_created_msg != 0 && msg == data.taskbar_created_msg {
        data.shell_tray_raw = 0;
        data.embedded = false;
        sync_layout(hwnd, data, true);
        return LRESULT(0);
    }

    match msg {
        WM_APP_REFRESH => {
            sync_layout(hwnd, data, true);
            sync_tip(hwnd, data);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT if data.host == Host::Taskbar => {
            paint_widget(hwnd, data);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
            dismiss_tip(data);
            (data.on_command)(TaskbarCommand::ShowWindow);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            dismiss_tip(data);
            show_context_menu(hwnd, data);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn sync_layout(hwnd: HWND, data: &mut WidgetUserData, force_redraw: bool) {
    let state = data
        .shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .state
        .clone();

    if !state.visible {
        hide_widget(hwnd, data);
        return;
    }

    let dock = dock::locate();
    if wanted_host(&dock) != data.host {
        // The widget thread puts up a window for the new host.
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    }
    match (data.host, dock) {
        (Host::Taskbar, _) => {
            sync_on_taskbar(hwnd, data, &state, force_redraw);
        }
        (Host::Dock, DockState::Visible(dock)) => {
            sync_beside_dock(hwnd, data, state, &dock);
        }
        (Host::Dock, _) => hide_widget(hwnd, data),
    }
}

fn hide_widget(hwnd: HWND, data: &mut WidgetUserData) {
    if data.shown {
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        data.shown = false;
    }
}

fn sync_beside_dock(
    hwnd: HWND,
    data: &mut WidgetUserData,
    state: TaskbarWidgetState,
    dock: &Dock,
) {
    let light = is_light_taskbar();
    let (lines, sample) = pill_lines(&state, light);
    let style = Style::pill(lines.len(), dock.height());
    let width = bubble::measure(&lines, sample, &style);
    let Some(rect) = dock.slot(width) else {
        hide_widget(hwnd, data);
        return;
    };

    let next = DrawnPill { rect, state, light };
    if data.drawn_pill.as_ref() != Some(&next) {
        if let Err(err) = bubble::draw(hwnd, rect, &lines, &style, light) {
            warn!(error = %err, "failed to draw the dock speed meter");
            return;
        }
        data.drawn_pill = Some(next);
    }
    if !data.shown {
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
        data.shown = true;
    }

    // Stay right above the island: over the bar the dock may draw behind it,
    // and under menus and other windows that belong on top.
    let above = unsafe { GetWindow(dock.right_hwnd, GW_HWNDPREV) }.ok();
    if above != Some(hwnd) {
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                Some(above.unwrap_or(HWND_TOPMOST)),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }
}

fn dismiss_tip(data: &mut WidgetUserData) {
    data.hover = Hover::Dismissed;
    data.tip = None;
}

fn sync_hover(hwnd: HWND, data: &mut WidgetUserData) {
    let next = data.hover.next(data.shown && is_pointer_over(hwnd, data));
    if next == Hover::Waiting {
        (data.on_command)(TaskbarCommand::Hovered);
    }
    data.hover = next;
}

/// Looks at the pointer instead of waiting for mouse messages, which the
/// taskbar meter only gets on the digits: its background is see-through.
fn is_pointer_over(hwnd: HWND, data: &WidgetUserData) -> bool {
    let mut pt = POINT::default();
    let mut rect = RECT::default();
    let located = unsafe {
        GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut rect).is_ok()
    };
    if !located
        || !(rect.left..rect.right).contains(&pt.x)
        || !(rect.top..rect.bottom).contains(&pt.y)
    {
        return false;
    }
    // Something else, such as a menu or a full-screen app, may be in front.
    let under = unsafe { WindowFromPoint(pt) };
    under == hwnd
        || (data.embedded
            && unsafe { GetAncestor(under, GA_ROOT) }.0 as isize
                == data.shell_tray_raw)
}

/// Shows, updates or removes the tip to match the hover state.
fn sync_tip(hwnd: HWND, data: &mut WidgetUserData) {
    let text = data
        .shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .state
        .hover_text
        .clone();
    let mut meter = RECT::default();
    if data.hover != Hover::Showing
        || !data.shown
        || text.is_empty()
        || unsafe { GetWindowRect(hwnd, &mut meter) }.is_err()
    {
        data.tip = None;
        return;
    }

    let light = is_light_taskbar();
    let dpi = system_dpi();
    let style = Style::tip(dpi);
    let color = if light {
        rgb(26, 26, 26)
    } else {
        rgb(255, 255, 255)
    };
    let lines: Vec<Line> = text
        .lines()
        .map(|line| Line {
            text: line.to_string(),
            color,
        })
        .collect();
    let size = SIZE {
        cx: bubble::measure(&lines, "", &style),
        cy: style.height(lines.len()),
    };
    let rect = place_tip(meter, size, monitor_rect(hwnd), scale_px(8, dpi));

    if data.tip.is_none() {
        data.tip = create_tip();
    }
    let Some(tip) = data.tip.as_mut() else {
        return;
    };
    let next = Some((rect, text, light));
    if tip.drawn == next {
        return;
    }
    if let Err(err) = bubble::draw(tip.hwnd, rect, &lines, &style, light) {
        warn!(error = %err, "failed to draw the speed meter tip");
        return;
    }
    if tip.drawn.is_none() {
        let _ = unsafe { ShowWindow(tip.hwnd, SW_SHOWNA) };
    }
    tip.drawn = next;
}

fn create_tip() -> Option<Tip> {
    // Without user data the window procedure leaves everything to Windows.
    let class_name = to_wide_nul(WIDGET_CLASS);
    let created = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )
    };
    match created {
        Ok(hwnd) => Some(Tip { hwnd, drawn: None }),
        Err(err) => {
            warn!(error = %err, "CreateWindowExW failed for the meter tip");
            None
        }
    }
}

/// Centers the tip above the meter, or below it when the taskbar is at the
/// top, without leaving the monitor.
fn place_tip(meter: RECT, size: SIZE, monitor: RECT, gap: i32) -> RECT {
    let centered = (meter.left + meter.right - size.cx) / 2;
    let left = centered
        .min(monitor.right - gap - size.cx)
        .max(monitor.left + gap);
    let above = meter.top - gap - size.cy;
    let top = if above >= monitor.top {
        above
    } else {
        meter.bottom + gap
    };
    RECT {
        left,
        top,
        right: left + size.cx,
        bottom: top + size.cy,
    }
}

fn monitor_rect(hwnd: HWND) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcMonitor
}

/// The pill's lines, and the widest text they normally hold.
fn pill_lines(
    state: &TaskbarWidgetState,
    light: bool,
) -> (Vec<Line>, &'static str) {
    let (down_color, up_color) = pick_text_colors(state, light);
    let speed = |text: &str| {
        if state.connected {
            text.to_string()
        } else {
            "—".to_string()
        }
    };
    let down = speed(&state.down_text);
    match state.mode {
        TaskbarDisplayMode::DownloadOnly => (
            vec![Line {
                text: down,
                color: down_color,
            }],
            "999.9 K/s",
        ),
        TaskbarDisplayMode::DownloadAndUpload => (
            vec![
                Line {
                    text: format!("↓ {down}"),
                    color: down_color,
                },
                Line {
                    text: format!("↑ {}", speed(&state.up_text)),
                    color: up_color,
                },
            ],
            "↓ 999.9 K/s",
        ),
    }
}

fn sync_on_taskbar(
    hwnd: HWND,
    data: &mut WidgetUserData,
    state: &TaskbarWidgetState,
    force_redraw: bool,
) {
    let Some(shell_tray) = find_shell_tray() else {
        hide_widget(hwnd, data);
        return;
    };

    let tray_raw = shell_tray.0 as isize;
    let mut need_move = force_redraw || state.mode != data.last_mode;
    let mut need_redraw = force_redraw || state.mode != data.last_mode;

    if data.shell_tray_raw != tray_raw || !data.embedded {
        let embedded = unsafe { SetParent(hwnd, Some(shell_tray)) }.is_ok();
        data.shell_tray_raw = tray_raw;
        data.embedded = embedded;
        need_move = true;
        need_redraw = true;
    }

    let light_now = is_light_taskbar();
    if light_now != data.light_taskbar {
        data.light_taskbar = light_now;
        apply_color_key(hwnd, light_now);
        need_redraw = true;
    }

    data.last_mode = state.mode;

    if let Some((rel_x, rel_y, w, h, shell_rect)) =
        compute_taskbar_rect(shell_tray, state.mode)
    {
        let (x, y) = if data.embedded {
            (rel_x, rel_y)
        } else {
            (rel_x + shell_rect.left, rel_y + shell_rect.top)
        };
        let rect = (x, y, w, h);
        if need_move || rect != data.last_rect {
            data.last_rect = rect;
            let _ = unsafe { MoveWindow(hwnd, x, y, w, h, true) };
            need_redraw = true;
        }
        if !data.embedded && unsafe { GetForegroundWindow() } == shell_tray {
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
    }

    if !data.shown {
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
        data.shown = true;
        need_redraw = true;
    }

    if need_redraw {
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

fn compute_taskbar_rect(
    shell_tray: HWND,
    mode: TaskbarDisplayMode,
) -> Option<(i32, i32, i32, i32, RECT)> {
    let mut shell_rect = RECT::default();
    unsafe { GetWindowRect(shell_tray, &mut shell_rect) }.ok()?;
    let shell_w = shell_rect.right - shell_rect.left;
    let shell_h = shell_rect.bottom - shell_rect.top;
    if shell_w <= 0 || shell_h <= 0 {
        return None;
    }

    let dpi = system_dpi();
    let (w, h) = measure_widget_size(mode, dpi);

    // Match TrafficMonitor's Win11TaskbarDlg positioning: right against
    // TrayNotifyWnd (the '^' overflow chevron), vertically centered against
    // the Start button height.
    let notify_name = to_wide_nul("TrayNotifyWnd");
    let notify_hwnd = unsafe {
        FindWindowExW(
            Some(shell_tray),
            None,
            PCWSTR(notify_name.as_ptr()),
            None,
        )
    }
    .ok();

    let notify_x = if let Some(nh) = notify_hwnd
        && unsafe { IsWindow(Some(nh)) }.as_bool()
    {
        let mut nr = RECT::default();
        if unsafe { GetWindowRect(nh, &mut nr) }.is_ok()
            && nr.left > shell_rect.left
        {
            nr.left - shell_rect.left
        } else {
            shell_w - scale_px(260, dpi)
        }
    } else {
        shell_w - scale_px(260, dpi)
    };

    let start_name = to_wide_nul("Start");
    let start_h = unsafe {
        FindWindowExW(Some(shell_tray), None, PCWSTR(start_name.as_ptr()), None)
    }
    .ok()
    .and_then(|sh| {
        let mut sr = RECT::default();
        unsafe { GetWindowRect(sh, &mut sr) }
            .ok()
            .map(|()| sr.bottom - sr.top)
    })
    .filter(|&sh| sh > 0 && sh <= shell_h)
    .unwrap_or(shell_h);

    let x = (notify_x - w - scale_px(4, dpi)).max(0);
    let y = ((start_h - h) / 2 + (shell_h - start_h)).max(0);

    Some((x, y, w, h, shell_rect))
}

fn measure_widget_size(mode: TaskbarDisplayMode, dpi: i32) -> (i32, i32) {
    let (sample, pt_size, height) = match mode {
        TaskbarDisplayMode::DownloadOnly => {
            ("999.9 K/s", 11, scale_px(24, dpi))
        }
        TaskbarDisplayMode::DownloadAndUpload => {
            ("↓ 999.9 K/s", 9, scale_px(32, dpi))
        }
    };

    let dc = unsafe { GetDC(None) };
    let font = create_segoe_font(points_to_px(pt_size, dpi), CLEARTYPE_QUALITY);
    let old = unsafe { SelectObject(dc, font.into()) };
    let wide: Vec<u16> = sample.encode_utf16().collect();
    let mut extent = SIZE::default();
    let ok = unsafe { GetTextExtentPoint32W(dc, &wide, &mut extent) }.as_bool();
    unsafe {
        let _ = SelectObject(dc, old);
        let _ = DeleteObject(font.into());
        ReleaseDC(None, dc);
    }

    let text_w = if ok && extent.cx > 0 {
        extent.cx
    } else {
        scale_px(64, dpi)
    };
    (text_w + scale_px(8, dpi), height)
}

fn paint_widget(hwnd: HWND, data: &WidgetUserData) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }

    let state = data
        .shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .state
        .clone();
    let w = data.last_rect.2.max(1);
    let h = data.last_rect.3.max(1);
    let dpi = system_dpi();
    let color_key = color_key_for_theme(data.light_taskbar);

    let mem_dc = unsafe { CreateCompatibleDC(Some(hdc)) };
    let bmp = unsafe { CreateCompatibleBitmap(hdc, w, h) };
    let old_bmp = unsafe { SelectObject(mem_dc, bmp.into()) };

    let bg_brush = unsafe { CreateSolidBrush(COLORREF(color_key)) };
    let full_rect = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    unsafe {
        FillRect(mem_dc, &full_rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());
        let _ = SetBkMode(mem_dc, TRANSPARENT);
    }

    let (top_rgb, bottom_rgb) = pick_text_colors(&state, data.light_taskbar);
    let pad_r = scale_px(4, dpi);

    match state.mode {
        TaskbarDisplayMode::DownloadOnly => {
            let font =
                create_segoe_font(points_to_px(11, dpi), CLEARTYPE_QUALITY);
            let old_font = unsafe { SelectObject(mem_dc, font.into()) };
            let text = if state.connected {
                state.down_text.as_str()
            } else {
                "—"
            };
            draw_cleartype_line(
                mem_dc,
                text,
                top_rgb,
                RECT {
                    left: 0,
                    top: 0,
                    right: w - pad_r,
                    bottom: h,
                },
            );
            unsafe {
                let _ = SelectObject(mem_dc, old_font);
                let _ = DeleteObject(font.into());
            }
        }
        TaskbarDisplayMode::DownloadAndUpload => {
            let font =
                create_segoe_font(points_to_px(9, dpi), CLEARTYPE_QUALITY);
            let old_font = unsafe { SelectObject(mem_dc, font.into()) };
            let mid = h / 2;
            let down_line = if state.connected {
                format!("↓ {}", state.down_text)
            } else {
                "↓ —".to_string()
            };
            let up_line = if state.connected {
                format!("↑ {}", state.up_text)
            } else {
                "↑ —".to_string()
            };
            draw_cleartype_line(
                mem_dc,
                &down_line,
                top_rgb,
                RECT {
                    left: 0,
                    top: 0,
                    right: w - pad_r,
                    bottom: mid,
                },
            );
            draw_cleartype_line(
                mem_dc,
                &up_line,
                bottom_rgb,
                RECT {
                    left: 0,
                    top: mid,
                    right: w - pad_r,
                    bottom: h,
                },
            );
            unsafe {
                let _ = SelectObject(mem_dc, old_font);
                let _ = DeleteObject(font.into());
            }
        }
    }

    unsafe {
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn draw_cleartype_line(
    dc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    color_bgr: u32,
    mut rect: RECT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let _ = SetTextColor(dc, COLORREF(color_bgr));
        let _ = DrawTextW(
            dc,
            &mut wide,
            &mut rect,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}

fn points_to_px(point_size: i32, dpi: i32) -> i32 {
    (point_size * dpi + 36) / 72
}

/// Creates the readout's font with an em height of `px` pixels.
pub fn create_segoe_font(
    px: i32,
    quality: FONT_QUALITY,
) -> windows::Win32::Graphics::Gdi::HFONT {
    let face = to_wide_nul("Segoe UI");
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            quality,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn apply_color_key(hwnd: HWND, light_taskbar: bool) {
    let key = color_key_for_theme(light_taskbar);
    let _ = unsafe {
        SetLayeredWindowAttributes(hwnd, COLORREF(key), 0, LWA_COLORKEY)
    };
}

fn color_key_for_theme(light_taskbar: bool) -> u32 {
    if light_taskbar {
        LIGHT_COLOR_KEY
    } else {
        DARK_COLOR_KEY
    }
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

fn pick_text_colors(
    state: &TaskbarWidgetState,
    light_taskbar: bool,
) -> (u32, u32) {
    if !state.connected {
        let c = if light_taskbar {
            rgb(100, 116, 139)
        } else {
            rgb(160, 174, 192)
        };
        return (c, c);
    }
    if state.paused {
        let c = if light_taskbar {
            rgb(180, 83, 9)
        } else {
            rgb(251, 191, 36)
        };
        return (c, c);
    }
    if light_taskbar {
        (rgb(0, 0, 0), rgb(30, 41, 59))
    } else {
        (rgb(255, 255, 255), rgb(226, 232, 240))
    }
}

fn show_context_menu(hwnd: HWND, data: &WidgetUserData) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let state = data
        .shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .state
        .clone();

    let open_label = to_wide_nul("Open NetMonitor");
    let mode_label = to_wide_nul(match state.mode {
        TaskbarDisplayMode::DownloadOnly => "Show Download && Upload",
        TaskbarDisplayMode::DownloadAndUpload => "Show Download only",
    });
    let pause_label = to_wide_nul(if state.paused {
        "Resume all limits"
    } else {
        "Pause all limits"
    });
    let hide_label = to_wide_nul("Hide speed meter");
    let quit_label = to_wide_nul("Quit NetMonitor");

    let pause_flags = if !state.connected {
        MF_STRING | MF_GRAYED
    } else if state.paused {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };

    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_OPEN,
            PCWSTR(open_label.as_ptr()),
        );
        let _ = SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_TOGGLE_MODE,
            PCWSTR(mode_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            pause_flags,
            MENU_TOGGLE_PAUSE,
            PCWSTR(pause_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_HIDE,
            PCWSTR(hide_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_QUIT,
            PCWSTR(quit_label.as_ptr()),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match selected.0 as usize {
            MENU_OPEN => (data.on_command)(TaskbarCommand::ShowWindow),
            MENU_TOGGLE_MODE => (data.on_command)(TaskbarCommand::ToggleMode),
            MENU_TOGGLE_PAUSE => (data.on_command)(TaskbarCommand::TogglePause),
            MENU_HIDE => (data.on_command)(TaskbarCommand::HideWidget),
            MENU_QUIT => (data.on_command)(TaskbarCommand::Quit),
            _ => {}
        }
    }
}

fn find_shell_tray() -> Option<HWND> {
    let class = to_wide_nul("Shell_TrayWnd");
    unsafe { FindWindowW(PCWSTR(class.as_ptr()), None) }
        .ok()
        .filter(|h| !h.is_invalid())
}

fn system_dpi() -> i32 {
    let dc = unsafe { GetDC(None) };
    let dpi = unsafe { GetDeviceCaps(Some(dc), LOGPIXELSY) };
    unsafe { ReleaseDC(None, dc) };
    if dpi > 0 { dpi } else { 96 }
}

fn scale_px(px_at_96: i32, dpi: i32) -> i32 {
    (px_at_96 * dpi + 48) / 96
}

fn is_light_taskbar() -> bool {
    let subkey = to_wide_nul(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
    );
    let value = to_wide_nul("SystemUsesLightTheme");
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return false;
    }
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value.as_ptr()),
            None,
            None,
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut size),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };
    res.is_ok() && data != 0
}

fn to_wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_pixels_accurately_across_dpis() {
        assert_eq!(scale_px(32, 96), 32);
        assert_eq!(scale_px(32, 120), 40);
        assert_eq!(scale_px(32, 144), 48);
    }

    #[test]
    fn tip_waits_for_the_pointer_to_rest_and_stays_away_after_a_click() {
        assert_eq!(Hover::Away.next(true), Hover::Waiting);
        assert_eq!(Hover::Waiting.next(true), Hover::Showing);
        assert_eq!(Hover::Showing.next(true), Hover::Showing);
        assert_eq!(Hover::Showing.next(false), Hover::Away);
        assert_eq!(Hover::Dismissed.next(true), Hover::Dismissed);
        assert_eq!(Hover::Dismissed.next(false), Hover::Away);
    }

    #[test]
    fn tip_is_centered_above_the_meter_and_kept_on_the_monitor() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let monitor = rect(0, 0, 1920, 1080);
        let size = SIZE { cx: 160, cy: 52 };
        assert_eq!(
            place_tip(rect(1494, 1033, 1574, 1076), size, monitor, 8),
            rect(1454, 973, 1614, 1025)
        );
        assert_eq!(
            place_tip(rect(1850, 1033, 1920, 1076), size, monitor, 8).right,
            1912
        );
        assert_eq!(
            place_tip(rect(900, 0, 980, 48), size, monitor, 8).top,
            56,
            "below a taskbar at the top"
        );
    }

    #[test]
    fn packs_win32_colorref_as_bgr() {
        assert_eq!(rgb(255, 255, 255), 0x00FF_FFFF);
        assert_eq!(rgb(1, 0, 0), DARK_COLOR_KEY);
        assert_eq!(rgb(210, 210, 211), LIGHT_COLOR_KEY);
    }
}
