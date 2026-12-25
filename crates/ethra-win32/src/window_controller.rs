use std::collections::HashMap;
use std::sync::RwLock;

use ethra_core::types::ScreenRect;
use ethra_core::window::{WindowControlError, WindowController, WindowId};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsWindow, SetWindowPos, ShowWindow, SW_HIDE, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOW,
};

/// Maps stable core window IDs to native HWNDs without retaining non-Send Win32 wrappers.
#[derive(Default)]
pub struct Win32WindowController {
    handles: RwLock<HashMap<WindowId, isize>>,
}

impl Win32WindowController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a live native window. Re-registering an ID is rejected to avoid stale aliases.
    pub fn register_window(
        &self,
        window: WindowId,
        hwnd: isize,
    ) -> Result<(), WindowControlError> {
        let native = hwnd_from_isize(hwnd)?;
        if !unsafe { IsWindow(Some(native)) }.as_bool() {
            return Err(WindowControlError::Failed(format!(
                "window '{}' has an invalid HWND",
                window.as_str()
            )));
        }

        let mut handles = self
            .handles
            .write()
            .map_err(|_| WindowControlError::Failed("window registry lock poisoned".into()))?;
        insert_handle(&mut handles, window, hwnd)
    }

    /// Removes a registered window when its host lifecycle ends.
    pub fn unregister_window(&self, window: &WindowId) -> Result<(), WindowControlError> {
        let mut handles = self
            .handles
            .write()
            .map_err(|_| WindowControlError::Failed("window registry lock poisoned".into()))?;
        handles
            .remove(window)
            .map(|_| ())
            .ok_or_else(|| WindowControlError::NotFound(window.clone()))
    }

    fn native_handle(&self, window: &WindowId) -> Result<HWND, WindowControlError> {
        let value = self
            .handles
            .read()
            .map_err(|_| WindowControlError::Failed("window registry lock poisoned".into()))?
            .get(window)
            .copied()
            .ok_or_else(|| WindowControlError::NotFound(window.clone()))?;
        let hwnd = hwnd_from_isize(value)?;
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err(WindowControlError::Failed(format!(
                "registered HWND for '{}' is no longer valid",
                window.as_str()
            )));
        }
        Ok(hwnd)
    }
}

impl WindowController for Win32WindowController {
    /// Returns `GetWindowRect` screen coordinates, subject to the calling thread's DPI-awareness
    /// context; Windows can virtualize these values for DPI-unaware or system-aware callers.
    fn get_rect(&self, window: &WindowId) -> Result<ScreenRect, WindowControlError> {
        let hwnd = self.native_handle(window)?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rect) }
            .map_err(|error| WindowControlError::Failed(error.to_string()))?;
        Ok(screen_rect(rect))
    }

    /// Sets the window rectangle using screen coordinates interpreted under the calling thread's
    /// DPI-awareness context, which may apply DPI virtualization.
    fn set_rect(&self, window: &WindowId, rect: ScreenRect) -> Result<(), WindowControlError> {
        if rect.width < 0 || rect.height < 0 {
            return Err(WindowControlError::Failed(
                "window width and height cannot be negative".into(),
            ));
        }
        let hwnd = self.native_handle(window)?;
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .map_err(|error| WindowControlError::Failed(error.to_string()))
    }

    fn show(&self, window: &WindowId) -> Result<(), WindowControlError> {
        let hwnd = self.native_handle(window)?;
        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
        Ok(())
    }

    fn hide(&self, window: &WindowId) -> Result<(), WindowControlError> {
        let hwnd = self.native_handle(window)?;
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        Ok(())
    }

    fn set_click_through(
        &self,
        window: &WindowId,
        enabled: bool,
    ) -> Result<(), WindowControlError> {
        let hwnd = self.native_handle(window)?;
        crate::window::try_set_click_through(hwnd, enabled)
            .map_err(WindowControlError::Failed)
    }

    fn hwnd(&self, window: &WindowId) -> Result<Option<isize>, WindowControlError> {
        let hwnd = self.native_handle(window)?;
        Ok(Some(hwnd.0 as isize))
    }

    fn monitor_scale_factor(&self, window: &WindowId) -> Result<f64, WindowControlError> {
        let hwnd = self.native_handle(window)?;
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        // This is the window-awareness DPI, not necessarily the monitor's raw DPI.
        // Normalize against Windows' 96-DPI baseline for a scale factor.
        dpi_to_scale_factor(dpi).ok_or_else(|| {
            WindowControlError::Failed(format!(
                "could not read DPI for window '{}'",
                window.as_str()
            ))
        })
    }
}

fn dpi_to_scale_factor(dpi: u32) -> Option<f64> {
    (dpi != 0).then(|| f64::from(dpi) / 96.0)
}

fn hwnd_from_isize(value: isize) -> Result<HWND, WindowControlError> {
    if value == 0 {
        return Err(WindowControlError::Failed("HWND cannot be null".into()));
    }
    Ok(HWND(value as *mut _))
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    }
}

fn insert_handle(
    handles: &mut HashMap<WindowId, isize>,
    window: WindowId,
    hwnd: isize,
) -> Result<(), WindowControlError> {
    if hwnd == 0 {
        return Err(WindowControlError::Failed("HWND cannot be null".into()));
    }
    if handles.contains_key(&window) {
        return Err(WindowControlError::Failed(format!(
            "window '{}' is already registered",
            window.as_str()
        )));
    }
    if handles.values().any(|registered| *registered == hwnd) {
        return Err(WindowControlError::Failed(format!(
            "HWND is already registered under another window ID ('{}')",
            window.as_str()
        )));
    }
    handles.insert(window, hwnd);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowLongPtrW, IsWindowVisible, GWL_EXSTYLE,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    };

    #[test]
    fn dpi_to_scale_factor_uses_the_96_dpi_baseline() {
        assert_eq!(dpi_to_scale_factor(0), None);
        assert_eq!(dpi_to_scale_factor(96), Some(1.0));
        assert_eq!(dpi_to_scale_factor(144), Some(1.5));
        assert_eq!(dpi_to_scale_factor(192), Some(2.0));
    }

    struct TestWindow(HWND);

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    impl TestWindow {
        fn raw_handle(&self) -> isize {
            self.0.0 as isize
        }
    }

    fn create_hidden_test_window(title: windows::core::PCWSTR) -> TestWindow {
        let instance = unsafe { GetModuleHandleW(None) }.unwrap();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                title,
                WS_POPUP,
                -32000,
                -32000,
                80,
                60,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .unwrap();
        TestWindow(hwnd)
    }

    fn has_click_through(hwnd: HWND) -> bool {
        unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 }
    }

    #[test]
    fn registry_rejects_null_and_duplicate_handles() {
        let mut handles = HashMap::new();
        let id = WindowId::from("overlay");
        assert!(insert_handle(&mut handles, id.clone(), 0).is_err());
        assert_eq!(handles.len(), 0);

        insert_handle(&mut handles, id.clone(), 42).unwrap();
        assert!(insert_handle(&mut handles, id, 43).is_err());
        assert_eq!(handles.len(), 1);
    }

    #[test]
    fn registry_rejects_aliasing_one_hwnd_under_multiple_ids() {
        let mut handles = HashMap::new();
        insert_handle(&mut handles, WindowId::from("controls"), 42).unwrap();
        assert!(insert_handle(&mut handles, WindowId::from("overlay"), 42).is_err());
        assert_eq!(handles.len(), 1);
    }

    #[test]
    fn rectangle_conversion_preserves_win32_screen_coordinates() {
        let rect = screen_rect(RECT {
            left: -100,
            top: 20,
            right: 200,
            bottom: 420,
        });
        assert_eq!(
            rect,
            ScreenRect {
                x: -100,
                y: 20,
                width: 300,
                height: 400,
            }
        );
    }

    #[test]
    fn window_operations_are_independent_for_two_hidden_native_windows() {
        let controls_hwnd = create_hidden_test_window(w!("controls test"));
        let overlay_hwnd = create_hidden_test_window(w!("overlay test"));
        let controller = Win32WindowController::new();
        let controls = WindowId::from("controls");
        let overlay = WindowId::from("overlay");

        controller
            .register_window(controls.clone(), controls_hwnd.raw_handle())
            .unwrap();
        controller
            .register_window(overlay.clone(), overlay_hwnd.raw_handle())
            .unwrap();
        assert!(controller
            .register_window(controls.clone(), controls_hwnd.raw_handle())
            .is_err());
        assert!(controller
            .register_window(WindowId::from("alias"), controls_hwnd.raw_handle())
            .is_err());
        assert!(!unsafe { IsWindowVisible(controls_hwnd.0) }.as_bool());
        assert!(!unsafe { IsWindowVisible(overlay_hwnd.0) }.as_bool());

        let controls_rect = ScreenRect {
            x: -31000,
            y: -30900,
            width: 180,
            height: 120,
        };
        let overlay_rect = ScreenRect {
            x: -30700,
            y: -30600,
            width: 240,
            height: 160,
        };
        controller.set_rect(&controls, controls_rect).unwrap();
        assert_eq!(controller.get_rect(&controls).unwrap(), controls_rect);
        assert_ne!(controller.get_rect(&overlay).unwrap(), controls_rect);
        controller.set_rect(&overlay, overlay_rect).unwrap();
        assert_eq!(controller.get_rect(&overlay).unwrap(), overlay_rect);
        assert_eq!(controller.get_rect(&controls).unwrap(), controls_rect);

        controller.show(&controls).unwrap();
        assert!(unsafe { IsWindowVisible(controls_hwnd.0) }.as_bool());
        assert!(!unsafe { IsWindowVisible(overlay_hwnd.0) }.as_bool());
        controller.show(&overlay).unwrap();
        controller.hide(&controls).unwrap();
        assert!(!unsafe { IsWindowVisible(controls_hwnd.0) }.as_bool());
        assert!(unsafe { IsWindowVisible(overlay_hwnd.0) }.as_bool());

        controller.set_click_through(&controls, true).unwrap();
        assert!(has_click_through(controls_hwnd.0));
        assert!(!has_click_through(overlay_hwnd.0));
        controller.set_click_through(&overlay, true).unwrap();
        controller.set_click_through(&controls, false).unwrap();
        assert!(!has_click_through(controls_hwnd.0));
        assert!(has_click_through(overlay_hwnd.0));

        controller.unregister_window(&controls).unwrap();
        assert!(controller.get_rect(&controls).is_err());
        assert_eq!(controller.get_rect(&overlay).unwrap(), overlay_rect);
        controller.unregister_window(&overlay).unwrap();
        assert!(controller.get_rect(&overlay).is_err());
    }
}
