//! Locates the RustyFiles dock, which hides the Windows taskbar and replaces it
//! with three floating "islands", and finds room for the speed meter beside it.
//!
//! RustyFiles publishes no integration contract, so the islands are recognized
//! by what sets them apart from every other window: they belong to
//! `rustyfiles.exe`, are topmost non-activating tool windows, and carry a
//! window region cut to the visible glass. Anything that stops matching is
//! reported as [`DockState::Absent`], which puts the meter back on the taskbar.

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetWindowRgnBox, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    MonitorFromPoint, MonitorFromWindow, NULLREGION, RGN_ERROR,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PWSTR};

const DOCK_EXE: &str = "rustyfiles.exe";
const ISLAND_CLASS: &str = "GPUI::Window";

/// RustyFiles grows each region this far past the glass it draws.
const REGION_SLACK: i32 = 1;
/// Dock windows taller than this many island heights are open panels.
const PANEL_HEIGHT_RATIO: i32 = 3;
/// How far apart two right edges may be and still count as the same edge.
const EDGE_TOLERANCE: i32 = 16;

/// What the RustyFiles dock is doing on the primary monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockState {
    /// No dock is running; the Windows taskbar is in charge.
    Absent,
    /// The dock is running but out of sight (full-screen app, auto-hide) or
    /// stands on a side edge, where the meter does not fit.
    Hidden,
    /// The dock is on screen.
    Visible(Dock),
}

/// The visible dock on the primary monitor, in physical screen pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dock {
    /// Window of the right island (tray icons and clock).
    pub right_hwnd: HWND,
    /// Glass of the right island.
    pub right: RECT,
    others: Vec<RECT>,
}

#[derive(Debug, Clone, Copy)]
struct Island {
    hwnd: HWND,
    glass: RECT,
    visible: bool,
}

/// Looks for the dock among the current top-level windows.
pub fn locate() -> DockState {
    let mut islands: Vec<Island> = Vec::new();
    let _ = unsafe {
        EnumWindows(
            Some(collect_island),
            LPARAM(&raw mut islands as *mut _ as isize),
        )
    };
    classify(&islands)
}

fn classify(islands: &[Island]) -> DockState {
    let Some(edge) = islands.iter().map(|i| i.glass.right).max() else {
        return DockState::Absent;
    };
    // A panel opened from the right island shares its right edge but is taller.
    let Some(right) = islands
        .iter()
        .filter(|i| i.glass.right >= edge - EDGE_TOLERANCE)
        .min_by_key(|i| height(&i.glass))
    else {
        return DockState::Absent;
    };
    let on_side_edge = height(&right.glass) > width(&right.glass);
    if !right.visible || on_side_edge {
        return DockState::Hidden;
    }
    DockState::Visible(Dock {
        right_hwnd: right.hwnd,
        right: right.glass,
        others: islands
            .iter()
            .filter(|i| i.visible && i.hwnd != right.hwnd)
            .map(|i| i.glass)
            .collect(),
    })
}

impl Dock {
    /// Height of the dock's side islands, which the meter matches.
    pub fn height(&self) -> i32 {
        height(&self.right)
    }

    /// Finds room for a meter `meter_width` wide: left of the right island,
    /// or right of the left island when the apps have grown too close.
    /// Returns `None` when neither is free or an open panel covers the spot.
    pub fn slot(&self, meter_width: i32) -> Option<RECT> {
        let gap = (self.height() / 6).max(4);
        let (panels, bars): (Vec<RECT>, Vec<RECT>) = self
            .others
            .iter()
            .partition(|r| height(r) > self.height() * PANEL_HEIGHT_RATIO);
        let at = |left: i32| RECT {
            left,
            right: left + meter_width,
            ..self.right
        };
        let is_free = |slot: &RECT| {
            slot.right + gap <= self.right.left
                && bars.iter().all(|bar| {
                    bar.right + gap <= slot.left || slot.right + gap <= bar.left
                })
        };

        let beside_right = at(self.right.left - gap - meter_width);
        let beside_left = bars
            .iter()
            .min_by_key(|bar| bar.left)
            .map(|bar| at(bar.right + gap));
        let slot = Some(beside_right)
            .filter(is_free)
            .or_else(|| beside_left.filter(is_free))?;
        panels.iter().all(|p| !overlaps(p, &slot)).then_some(slot)
    }
}

unsafe extern "system" fn collect_island(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let islands = unsafe { &mut *(lparam.0 as *mut Vec<Island>) };
    if let Some(island) = read_island(hwnd) {
        islands.push(island);
    }
    true.into()
}

fn read_island(hwnd: HWND) -> Option<Island> {
    // The style check is by far the cheapest and rules out nearly everything.
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    let required = (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0;
    if ex_style & required != required || ex_style & WS_EX_TRANSPARENT.0 != 0 {
        return None;
    }
    let mut class = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    if String::from_utf16_lossy(&class[..len]) != ISLAND_CLASS {
        return None;
    }
    let glass = glass_rect(hwnd)?;
    if !is_on_primary_monitor(hwnd) || !is_dock_process(hwnd) {
        return None;
    }
    Some(Island {
        hwnd,
        glass,
        visible: unsafe { IsWindowVisible(hwnd) }.as_bool(),
    })
}

fn glass_rect(hwnd: HWND) -> Option<RECT> {
    let mut region = RECT::default();
    let kind = unsafe { GetWindowRgnBox(hwnd, &mut region) };
    if kind == RGN_ERROR || kind == NULLREGION {
        return None;
    }
    let mut window = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut window) }.ok()?;
    let glass = RECT {
        left: window.left + region.left + REGION_SLACK,
        top: window.top + region.top + REGION_SLACK,
        right: window.left + region.right - REGION_SLACK,
        bottom: window.top + region.bottom - REGION_SLACK,
    };
    (width(&glass) > 0 && height(&glass) > 0).then_some(glass)
}

fn is_on_primary_monitor(hwnd: HWND) -> bool {
    unsafe {
        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
            == MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
    }
}

fn is_dock_process(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let Ok(process) =
        (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    let read = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    read.is_ok()
        && String::from_utf16_lossy(&path[..len as usize])
            .rsplit('\\')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(DOCK_EXE))
}

fn width(r: &RECT) -> i32 {
    r.right - r.left
}

fn height(r: &RECT) -> i32 {
    r.bottom - r.top
}

fn overlaps(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    fn island(
        id: isize,
        (left, top, right, bottom): (i32, i32, i32, i32),
        visible: bool,
    ) -> Island {
        Island {
            hwnd: HWND(id as *mut _),
            glass: RECT {
                left,
                top,
                right,
                bottom,
            },
            visible,
        }
    }

    // Measured on a live 1920x1080 dock.
    fn left() -> Island {
        island(1, (11, 1033, 197, 1076), true)
    }
    fn middle() -> Island {
        island(2, (730, 1032, 1190, 1076), true)
    }
    fn right() -> Island {
        island(3, (1581, 1033, 1909, 1076), true)
    }

    fn visible(islands: &[Island]) -> Dock {
        match classify(islands) {
            DockState::Visible(dock) => dock,
            other => panic!("expected a visible dock, got {other:?}"),
        }
    }

    #[test]
    fn no_islands_means_no_dock() {
        assert_eq!(classify(&[]), DockState::Absent);
    }

    #[test]
    fn meter_sits_left_of_the_right_island_at_its_height() {
        let slot = visible(&[left(), middle(), right()]).slot(80).unwrap();
        assert_eq!((slot.left, slot.right), (1494, 1574));
        assert_eq!((slot.top, slot.bottom), (1033, 1076));
    }

    #[test]
    fn dock_hidden_by_a_full_screen_app_hides_the_meter() {
        let mut islands = [left(), middle(), right()];
        islands.iter_mut().for_each(|i| i.visible = false);
        // A notice may still be shown while the islands are away.
        let notice = island(9, (800, 1000, 1100, 1040), true);
        let all = [&islands[..], &[notice]].concat();
        assert_eq!(classify(&all), DockState::Hidden);
    }

    #[test]
    fn dock_on_a_side_edge_hides_the_meter() {
        let islands = [
            island(1, (1870, 12, 1914, 120), true),
            island(3, (1870, 700, 1914, 1068), true),
        ];
        assert_eq!(classify(&islands), DockState::Hidden);
    }

    #[test]
    fn crowded_dock_moves_the_meter_beside_the_left_island() {
        let wide = island(2, (400, 1032, 1560, 1076), true);
        let slot = visible(&[left(), wide, right()]).slot(80).unwrap();
        assert_eq!((slot.left, slot.right), (204, 284));
    }

    #[test]
    fn full_dock_has_no_room() {
        let full = island(2, (210, 1032, 1570, 1076), true);
        assert_eq!(visible(&[left(), full, right()]).slot(80), None);
    }

    #[test]
    fn open_panel_is_not_mistaken_for_the_right_island() {
        let panel = island(4, (1500, 500, 1909, 1076), true);
        let dock = visible(&[panel, left(), middle(), right()]);
        assert_eq!(dock.right_hwnd, right().hwnd);
        assert_eq!(dock.slot(80), None, "the panel covers the slot");

        let narrow = island(4, (1581, 500, 1909, 1076), true);
        let dock = visible(&[narrow, left(), middle(), right()]);
        assert!(dock.slot(80).is_some(), "a panel elsewhere is no obstacle");
    }
}
