use crate::window::re_assert_topmost;
use std::sync::Mutex;
use windows::core::{w, BOOL, HRESULT, PCSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

type FnDwmpActivateLivePreview = unsafe extern "system" fn(
    peek_on: BOOL,
    h_peek_window: HWND,
    h_topmost_window: HWND,
    peek_type: u32,
    extra_param: usize,
) -> HRESULT;

static PEEK_LOCK: Mutex<()> = Mutex::new(());

/// Activate Windows Aero Peek (live preview) on `target_hwnd` while keeping `top_hwnd` above it.
pub fn peek_window(target_hwnd: isize, top_hwnd: isize) {
    let Ok(_guard) = PEEK_LOCK.lock() else {
        return;
    };
    unsafe {
        let target = HWND(target_hwnd as *mut _);
        let top = HWND(top_hwnd as *mut _);
        if !IsWindow(Some(target)).as_bool() {
            return;
        }
        let Ok(hmod) = LoadLibraryW(w!("dwmapi.dll")) else {
            return;
        };
        if let Some(proc) = GetProcAddress(hmod, PCSTR(113 as *const u8)) {
            re_assert_topmost(top);
            let func: FnDwmpActivateLivePreview = std::mem::transmute(proc);
            let _ = func(BOOL::from(true), target, top, 3, 0);
            re_assert_topmost(top);
        }
    }
}

/// Deactivate Windows Aero Peek.
pub fn unpeek_window(top_hwnd: isize) {
    let Ok(_guard) = PEEK_LOCK.lock() else {
        return;
    };
    unsafe {
        let top = HWND(top_hwnd as *mut _);
        let Ok(hmod) = LoadLibraryW(w!("dwmapi.dll")) else {
            return;
        };
        if let Some(proc) = GetProcAddress(hmod, PCSTR(113 as *const u8)) {
            let func: FnDwmpActivateLivePreview = std::mem::transmute(proc);
            let _ = func(BOOL::from(false), HWND::default(), top, 3, 0);
            re_assert_topmost(top);
        }
    }
}
