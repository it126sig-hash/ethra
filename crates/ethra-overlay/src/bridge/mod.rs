pub mod alttab;
pub mod controls;

use crate::OverlayWindow;
use ethra_win32::window::{
    apply_overlay_styles, get_work_area_rect, hwnd_from_handle, position_overlay_on_monitor,
    set_click_through,
};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetForegroundWindow, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
};

/// Resize and position the Slint `OverlayWindow` to cover the target monitor's work area
/// (the region not occupied by the taskbar).
pub fn sync_overlay_window_bounds(ui: &OverlayWindow, target_display: Option<&str>) {
    let rect = get_work_area_rect(target_display);
    ui.window()
        .set_position(PhysicalPosition::new(rect.x, rect.y));
    ui.window().set_size(PhysicalSize::new(
        rect.width.max(1) as u32,
        rect.height.max(1) as u32,
    ));
    if let Some(hwnd) = hwnd_from_handle(&ui.window().window_handle()) {
        position_overlay_on_monitor(hwnd, target_display);
    }
}

/// Keep the overlay click-through whenever no interactive panel is open.
pub fn sync_overlay_click_through(ui: &OverlayWindow) {
    let click_through = !(ui.get_alttab_open() || ui.get_controls_visible());
    // winit's hit-test switch makes the whole window transparent to the mouse (it adds
    // WS_EX_LAYERED, which WS_EX_TRANSPARENT alone needs to take effect).
    ui.window().with_winit_window(|w| {
        let _ = w.set_cursor_hittest(!click_through);
    });
    if let Some(hwnd) = hwnd_from_handle(&ui.window().window_handle()) {
        // winit rewrites the extended style when its own flags change, so re-assert ours.
        apply_overlay_styles(hwnd);
        set_click_through(hwnd, click_through);
        // The Alt+Tab drawer contains text input. OSDs stay nonactivating, but
        // reapplying overlay styles must not disable drawer keyboard focus.
        if ui.get_alttab_open() {
            unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !(WS_EX_NOACTIVATE.0 as isize));
            }
        }
    }
}

/// Give a pinned drawer native keyboard focus before focusing its TextInput.
/// Transient Alt+Tab and OSD opens must not steal focus automatically.
pub fn focus_overlay_for_search(ui: &OverlayWindow) {
    sync_overlay_click_through(ui);
    if let Some(hwnd) = hwnd_from_handle(&ui.window().window_handle()) {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }
}

/// The native window only exists once the event loop runs; set everything up from there.
pub fn setup_native_window(ui: &OverlayWindow, target_display: Option<&str>) {
    ui.window().with_winit_window(|w| {
        use slint::winit_030::winit::platform::windows::WindowExtWindows;
        w.set_skip_taskbar(true);
    });
    sync_overlay_window_bounds(ui, target_display);
    sync_overlay_click_through(ui);
}
