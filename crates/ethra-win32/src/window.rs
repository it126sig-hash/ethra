use ethra_core::types::ScreenRect;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW,
    MonitorFromPoint,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HTCAPTION, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    WM_NCLBUTTONDOWN, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

/// Extract a Win32 `HWND` from any `HasWindowHandle` provider (such as `slint::Window`).
pub fn hwnd_from_handle<W: HasWindowHandle>(window: &W) -> Option<HWND> {
    let handle = window.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => {
            let ptr = win32.hwnd.get() as *mut core::ffi::c_void;
            if ptr.is_null() { None } else { Some(HWND(ptr)) }
        }
        _ => None,
    }
}

/// Start the native caption drag loop for a frameless window.
pub fn begin_window_drag(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
    }
}

/// Apply non-taskbar, non-activating, always-on-top extended styles to an overlay `HWND`.
pub fn apply_overlay_styles(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_style = (ex_style & !(WS_EX_APPWINDOW.0 as isize))
            | (WS_EX_TOOLWINDOW.0 as isize)
            | (WS_EX_NOACTIVATE.0 as isize)
            | (WS_EX_TOPMOST.0 as isize);
        if new_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Keep the window out of shell switchers without altering its activation policy.
pub fn exclude_from_shell_switchers(hwnd: HWND) {
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let desired = (current | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
        if current != desired {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
            let _ = SetWindowPos(
                hwnd, None, 0, 0, 0, 0,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// Keep persistent shell surfaces above Explorer after Show Desktop. Leave
/// intentionally hidden surfaces alone and never take foreground activation.
#[derive(Default)]
pub struct ShellVisibilityGuard {
    desktop_active: bool,
}

impl ShellVisibilityGuard {
    pub fn tick(&mut self, hwnd: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetClassNameW, GetForegroundWindow, IsIconic, IsWindowVisible,
            SW_SHOWNOACTIVATE, ShowWindow, WS_MINIMIZEBOX,
        };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                self.desktop_active = false;
                return;
            }
            exclude_from_shell_switchers(hwnd);
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            if style & WS_MINIMIZEBOX.0 as isize != 0 {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_MINIMIZEBOX.0 as isize));
            }
            let foreground = GetForegroundWindow();
            let mut class = [0u16; 32];
            let len = GetClassNameW(foreground, &mut class).max(0) as usize;
            let desktop = class[..len].iter().copied().eq("Progman".encode_utf16())
                || class[..len].iter().copied().eq("WorkerW".encode_utf16());
            let minimized = IsIconic(hwnd).as_bool();
            if minimized {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            let topmost = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as isize != 0;
            if self.needs_raise(desktop, minimized, topmost) {
                re_assert_topmost(hwnd);
            }
        }
    }

    fn needs_raise(&mut self, desktop: bool, minimized: bool, topmost: bool) -> bool {
        let entered = desktop && !self.desktop_active;
        self.desktop_active = desktop;
        entered || minimized || !topmost
    }
}

#[test]
fn shell_raises_once_per_desktop_entry_and_repairs_lost_state() {
    let mut guard = ShellVisibilityGuard::default();
    assert!(!guard.needs_raise(false, false, true));
    assert!(guard.needs_raise(true, false, true));
    assert!(!guard.needs_raise(true, false, true));
    assert!(guard.needs_raise(true, true, true));
    assert!(guard.needs_raise(false, false, false));
    assert!(guard.needs_raise(true, false, true));
}

/// Re-assert `HWND_TOPMOST` without activating or moving the window.
pub fn re_assert_topmost(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Toggle `WS_EX_TRANSPARENT` so empty overlay areas pass mouse events through to desktop/apps.
pub fn set_click_through(hwnd: HWND, click_through: bool) {
    let _ = try_set_click_through(hwnd, click_through);
}

/// Toggle click-through and verify that the extended style reflects the request.
pub fn try_set_click_through(hwnd: HWND, click_through: bool) -> Result<(), String> {
    if hwnd.0.is_null() {
        return Err("HWND cannot be null".into());
    }
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let transparent_bit = WS_EX_TRANSPARENT.0 as isize;
        let new_style = if click_through {
            ex_style | transparent_bit
        } else {
            ex_style & !transparent_bit
        };
        if new_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
        }
        let actual_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if actual_style & transparent_bit != new_style & transparent_bit {
            return Err("Windows did not apply the click-through style".into());
        }
    }
    Ok(())
}

/// Returns the physical pixel bounds of the target monitor (or primary monitor if `None` / not found).
pub fn get_monitor_rect(target_name: Option<&str>) -> ScreenRect {
    struct SearchCtx<'a> {
        target: Option<&'a str>,
        found: Option<ScreenRect>,
    }

    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx<'_>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info as *mut _ as *mut _).as_bool() {
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..name_len]);
            let rc = info.monitorInfo.rcMonitor;
            let rect = ScreenRect {
                x: rc.left,
                y: rc.top,
                width: rc.right - rc.left,
                height: rc.bottom - rc.top,
            };
            if let Some(target) = ctx.target {
                if name.eq_ignore_ascii_case(target) {
                    ctx.found = Some(rect);
                    return BOOL(0);
                }
            } else if (info.monitorInfo.dwFlags & 1) != 0 {
                // MONITORINFOF_PRIMARY == 1
                ctx.found = Some(rect);
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let wanted = target_name.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("primary"));
    let mut ctx = SearchCtx {
        target: wanted,
        found: None,
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut ctx as *mut _ as isize),
        );
        if let Some(rect) = ctx.found {
            return rect;
        }
        // Fallback: primary monitor via MonitorFromPoint(0, 0)
        let hmon = MonitorFromPoint(
            windows::Win32::Foundation::POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        );
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut _).as_bool() {
            let rc = info.monitorInfo.rcMonitor;
            return ScreenRect {
                x: rc.left,
                y: rc.top,
                width: rc.right - rc.left,
                height: rc.bottom - rc.top,
            };
        }
    }
    ScreenRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }
}

/// Returns the number of connected desktop monitors visible to Win32.
pub fn get_monitor_count() -> usize {
    unsafe extern "system" fn count_monitor(
        _monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        count: LPARAM,
    ) -> BOOL {
        let count = &mut *(count.0 as *mut usize);
        *count += 1;
        BOOL(1)
    }

    let mut count = 0;
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(count_monitor),
            LPARAM(&mut count as *mut usize as isize),
        );
    }
    count
}

/// Select a monitor using the legacy Bloom notch display-setting semantics.
/// Device names and zero-based indices are supported; unrecognized values fall
/// back to the primary monitor.
pub fn get_target_monitor_rect(target: Option<&str>) -> ScreenRect {
    struct MonitorEntry {
        name: String,
        rect: ScreenRect,
        primary: bool,
    }

    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let monitors = &mut *(lparam.0 as *mut Vec<MonitorEntry>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info as *mut _ as *mut _).as_bool() {
            let name_len = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let rc = info.monitorInfo.rcMonitor;
            monitors.push(MonitorEntry {
                name: String::from_utf16_lossy(&info.szDevice[..name_len]),
                rect: ScreenRect {
                    x: rc.left,
                    y: rc.top,
                    width: rc.right - rc.left,
                    height: rc.bottom - rc.top,
                },
                primary: info.monitorInfo.dwFlags & 1 != 0,
            });
        }
        BOOL(1)
    }

    let mut monitors: Vec<MonitorEntry> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut monitors as *mut _ as isize),
        );
    }
    let primary = monitors.iter().find(|monitor| monitor.primary);
    let selected = match target.map(str::trim) {
        None | Some("") => primary,
        Some(value)
            if value.eq_ignore_ascii_case("primary") || value.eq_ignore_ascii_case("default") =>
        {
            primary
        }
        Some(value)
            if value.eq_ignore_ascii_case("other") || value.eq_ignore_ascii_case("secondary") =>
        {
            monitors.iter().find(|monitor| !monitor.primary)
        }
        Some(value) => monitors
            .iter()
            .find(|monitor| monitor.name.eq_ignore_ascii_case(value))
            .or_else(|| {
                value.parse::<usize>().ok().and_then(|index| {
                    monitors
                        .get(index)
                        .or_else(|| index.checked_sub(1).and_then(|index| monitors.get(index)))
                })
            }),
    };
    selected
        .map(|monitor| monitor.rect)
        .unwrap_or_else(|| get_monitor_rect(None))
}

/// Work area (monitor bounds minus the taskbar / AppBars) of the target monitor.
pub fn get_work_area_rect(target_name: Option<&str>) -> ScreenRect {
    let full = get_monitor_rect(target_name);
    unsafe {
        let hmon = MonitorFromPoint(
            windows::Win32::Foundation::POINT {
                x: full.x + full.width / 2,
                y: full.y + full.height / 2,
            },
            MONITOR_DEFAULTTOPRIMARY,
        );
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut _).as_bool() {
            let rc = info.monitorInfo.rcWork;
            return ScreenRect {
                x: rc.left,
                y: rc.top,
                width: rc.right - rc.left,
                height: rc.bottom - rc.top,
            };
        }
    }
    full
}

/// Position and resize the overlay `HWND` to cover the target monitor's work area.
pub fn position_overlay_on_monitor(hwnd: HWND, target_name: Option<&str>) -> ScreenRect {
    let rect = get_work_area_rect(target_name);
    if !hwnd.0.is_null() {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }
    rect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_monitor_has_positive_dimensions() {
        let rect = get_monitor_rect(Some("primary"));
        assert!(rect.width > 0);
        assert!(rect.height > 0);
    }
}
