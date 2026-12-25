use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS,
    APPBARDATA,
};

/// Owns the left-edge AppBar registration used by the standalone Dock.
pub struct DockAppBar {
    hwnd: HWND,
    registered: bool,
}

impl DockAppBar {
    /// Reserves only the part of the Dock outside the existing shell inset.
    pub fn register_left(hwnd: HWND, monitor: RECT, width: i32) -> Result<Self, String> {
        if hwnd.0.is_null() {
            return Err("Dock AppBar HWND cannot be null".into());
        }
        if width <= 0 || monitor.right <= monitor.left || monitor.bottom <= monitor.top {
            return Err("Dock AppBar bounds must have positive dimensions".into());
        }

        let mut owner = Self {
            hwnd,
            registered: false,
        };
        let mut data = appbar_data(hwnd);
        if unsafe { SHAppBarMessage(ABM_NEW, &mut data) } == 0 {
            return Err("Windows rejected Dock AppBar registration".into());
        }
        owner.registered = true;

        owner.set_left_width(monitor, width)?;
        Ok(owner)
    }

    pub fn set_left_width(&mut self, monitor: RECT, width: i32) -> Result<(), String> {
        if width <= 0 || width >= monitor.right.saturating_sub(monitor.left) {
            return Err("Dock width must fit the monitor".into());
        }
        let mut data = appbar_data(self.hwnd);
        data.uEdge = ABE_LEFT;
        data.rc = left_edge_rect(monitor, width);
        if unsafe { SHAppBarMessage(ABM_QUERYPOS, &mut data) } == 0 {
            return Err("Windows could not calculate Dock AppBar bounds".into());
        }
        // Explorer may still reserve a hidden left taskbar. Request only the
        // remaining strip, including a zero-width strip when shrinking.
        let right = (monitor.left + width).max(data.rc.left);
        data.rc.right = right;
        data.rc.top = monitor.top;
        data.rc.bottom = monitor.bottom;
        if unsafe { SHAppBarMessage(ABM_SETPOS, &mut data) } == 0 {
            return Err("Windows could not reserve Dock AppBar bounds".into());
        }
        Ok(())
    }
}

impl Drop for DockAppBar {
    fn drop(&mut self) {
        if self.registered {
            let mut data = appbar_data(self.hwnd);
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut data) };
            self.registered = false;
        }
    }
}

/// Owns a single Notch AppBar registration and removes it when the host exits.
pub struct NotchAppBar {
    hwnd: HWND,
    registered: bool,
}

impl NotchAppBar {
    /// Registers and positions the Notch at the requested monitor edge.
    /// `reserve_height` is zero for Bloom's current legacy behavior, which does
    /// not reserve desktop work area in any notch mode.
    pub fn register(
        hwnd: HWND,
        monitor: RECT,
        bottom: bool,
        reserve_height: i32,
    ) -> Result<Self, String> {
        if hwnd.0.is_null() {
            return Err("Notch AppBar HWND cannot be null".into());
        }

        let mut owner = Self {
            hwnd,
            registered: false,
        };
        let mut data = appbar_data(hwnd);
        let registered = unsafe { SHAppBarMessage(ABM_NEW, &mut data) };
        if registered == 0 {
            return Err("Windows rejected Notch AppBar registration".into());
        }
        owner.registered = true;

        let edge = if bottom { ABE_BOTTOM } else { ABE_TOP };
        let requested = edge_rect(monitor, edge, reserve_height.max(0));
        data.uEdge = edge;
        data.rc = requested;
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut data);
            data.rc = edge_rect(data.rc, edge, reserve_height.max(0));
            SHAppBarMessage(ABM_SETPOS, &mut data);
        }

        Ok(owner)
    }
}

impl Drop for NotchAppBar {
    fn drop(&mut self) {
        if self.registered {
            let mut data = appbar_data(self.hwnd);
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut data) };
            self.registered = false;
        }
    }
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: 0x8041,
        ..Default::default()
    }
}

fn edge_rect(monitor: RECT, edge: u32, reserve: i32) -> RECT {
    if edge == ABE_BOTTOM {
        RECT {
            left: monitor.left,
            top: monitor.bottom - reserve,
            right: monitor.right,
            bottom: monitor.bottom,
        }
    } else {
        RECT {
            left: monitor.left,
            top: monitor.top,
            right: monitor.right,
            bottom: monitor.top + reserve,
        }
    }
}

fn left_edge_rect(monitor: RECT, width: i32) -> RECT {
    RECT {
        left: monitor.left,
        top: monitor.top,
        right: monitor.left + width,
        bottom: monitor.bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_reservation_keeps_legacy_top_edge_flush() {
        let monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(edge_rect(monitor, ABE_TOP, 0).bottom, 0);
        assert_eq!(edge_rect(monitor, ABE_BOTTOM, 0).top, 1080);
    }

    #[test]
    fn dock_reserves_the_requested_width_at_the_left_monitor_edge() {
        let monitor = RECT {
            left: -1920,
            top: -120,
            right: 0,
            bottom: 960,
        };
        let reserved = left_edge_rect(monitor, 64);
        assert_eq!(reserved.left, -1920);
        assert_eq!(reserved.top, -120);
        assert_eq!(reserved.right, -1856);
        assert_eq!(reserved.bottom, 960);
    }
}
