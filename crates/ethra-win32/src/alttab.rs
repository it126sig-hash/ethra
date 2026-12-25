use ethra_core::alttab::{AltTabEvent, AltTabMode, AltTabOpenPayload, AltTabSource, AltTabWindowInfo};
use ethra_core::events::{EventSink, ShellEvent};
use std::collections::HashMap;
use std::fmt;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_LMENU, VK_MENU, VK_OEM_3, VK_RETURN, VK_RIGHT,
    VK_RMENU, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameA,
    GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PeekMessageW, PostMessageW,
    PostThreadMessageW, UnhookWindowsHookEx,
    SetForegroundWindow, SetWindowsHookExW, ShowWindow, TranslateMessage, BringWindowToTop,
    GA_ROOTOWNER, GWL_EXSTYLE, GW_OWNER, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
    PM_NOREMOVE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WH_KEYBOARD_LL, WM_CLOSE, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

pub(crate) mod win_tap;

const MASK_VK: u16 = 0xE8; // unassigned VK used as menu mask key

static ALT_TAB_ENABLED: AtomicBool = AtomicBool::new(true);
static ALT_TAB_CONFIRM_ON_RELEASE: AtomicBool = AtomicBool::new(true);
static ALT_TAB_ACTIVE: AtomicBool = AtomicBool::new(false);
static ALT_TAB_PINNED: AtomicBool = AtomicBool::new(false);
static ALT_KEY_DOWN: AtomicBool = AtomicBool::new(false);

static HOOK_EVENT_SINK: Mutex<Option<Arc<dyn EventSink>>> = Mutex::new(None);
static ACTIVE_HOOK_THREADS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub struct HookThreadError(String);

impl HookThreadError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for HookThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HookThreadError {}

/// Owns a Win32 hook thread and posts WM_QUIT to its message queue before joining it.
pub struct HookThreadHandle {
    thread_id: u32,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl HookThreadHandle {
    pub fn spawn(
        name: &str,
        install: impl FnOnce() -> Result<HHOOK, String> + Send + 'static,
    ) -> Result<Self, HookThreadError> {
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let thread_id = unsafe { GetCurrentThreadId() };
                let mut message = MSG::default();
                unsafe {
                    // Force creation of this thread's message queue before the caller posts quit.
                    let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                }

                let hook = match install() {
                    Ok(hook) => hook,
                    Err(error) => {
                        let _ = ready_sender.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                if ready_sender.send(Ok(thread_id)).is_err() {
                    let _ = unsafe { UnhookWindowsHookEx(hook) };
                    return Err("hook startup waiter disconnected".to_string());
                }

                let loop_result = loop {
                    let mut message = MSG::default();
                    let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
                    if result.0 == 0 {
                        break Ok(());
                    }
                    if result.0 == -1 {
                        break Err("GetMessageW failed on hook thread".to_string());
                    }
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                };
                let unhook_result = unsafe { UnhookWindowsHookEx(hook) }
                    .map_err(|error| format!("UnhookWindowsHookEx failed: {error}"));

                match (loop_result, unhook_result) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(loop_error), Ok(())) => Err(loop_error),
                    (Ok(()), Err(unhook_error)) => Err(unhook_error),
                    (Err(loop_error), Err(unhook_error)) => {
                        Err(format!("{loop_error}; {unhook_error}"))
                    }
                }
            })
            .map_err(|error| HookThreadError::new(format!("failed to spawn {name}: {error}")))?;

        match ready_receiver.recv() {
            Ok(Ok(thread_id)) => {
                ACTIVE_HOOK_THREADS.fetch_add(1, Ordering::AcqRel);
                Ok(Self {
                    thread_id,
                    thread: Some(thread),
                })
            }
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(HookThreadError::new(error))
            }
            Err(error) => {
                let worker_result = thread.join();
                let detail = match worker_result {
                    Ok(Err(worker_error)) => worker_error,
                    Ok(Ok(())) => "hook thread exited before startup completed".to_string(),
                    Err(_) => "hook thread panicked during startup".to_string(),
                };
                Err(HookThreadError::new(format!("{error}: {detail}")))
            }
        }
    }

    pub fn shutdown(&mut self) -> Result<(), HookThreadError> {
        let Some(thread) = self.thread.as_ref() else {
            return Ok(());
        };

        if !thread.is_finished() {
            if let Err(error) = unsafe {
                PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0))
            } {
                if !thread.is_finished() {
                    return Err(HookThreadError::new(format!(
                        "failed to post WM_QUIT to hook thread {}: {error}",
                        self.thread_id
                    )));
                }
            }
        }

        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        let result = match thread.join() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(HookThreadError::new(error)),
            Err(_) => Err(HookThreadError::new("hook thread panicked")),
        };
        if ACTIVE_HOOK_THREADS.fetch_sub(1, Ordering::AcqRel) == 1 {
            clear_hook_event_sink();
        }
        result
    }

    pub fn is_stopped(&self) -> bool {
        self.thread.is_none()
    }
}

impl Drop for HookThreadHandle {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            log_hook_shutdown_error(&error);
        }
    }
}

pub(crate) fn set_hook_event_sink(sink: Arc<dyn EventSink>) -> Result<(), HookThreadError> {
    let mut slot = HOOK_EVENT_SINK
        .lock()
        .map_err(|_| HookThreadError::new("Alt+Tab event sink lock is poisoned"))?;
    *slot = Some(sink);
    Ok(())
}

fn clear_hook_event_sink() {
    if let Ok(mut slot) = HOOK_EVENT_SINK.lock() {
        *slot = None;
    }
}

pub(crate) fn clear_hook_event_sink_if_idle() {
    if ACTIVE_HOOK_THREADS.load(Ordering::Acquire) == 0 {
        clear_hook_event_sink();
    }
}

fn log_hook_shutdown_error(error: &HookThreadError) {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "Alt+Tab hook shutdown failed: {error}"
    );
}

fn hook_event_sink() -> Option<Arc<dyn EventSink>> {
    HOOK_EVENT_SINK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn set_alttab_active(active: bool, pinned: bool) {
    ALT_TAB_ACTIVE.store(active, Ordering::SeqCst);
    ALT_TAB_PINNED.store(pinned, Ordering::SeqCst);
}

pub fn is_alttab_active() -> bool {
    ALT_TAB_ACTIVE.load(Ordering::SeqCst)
}

pub fn set_alttab_hook_config(enabled: bool, confirm_on_release: bool) {
    ALT_TAB_ENABLED.store(enabled, Ordering::Relaxed);
    ALT_TAB_CONFIRM_ON_RELEASE.store(confirm_on_release, Ordering::Relaxed);
}

struct RawAltTabWindow {
    hwnd: isize,
    title: String,
    app_name: String,
    path: String,
}

unsafe fn dialog_has_tab_control(hwnd: HWND) -> bool {
    unsafe extern "system" fn child_proc(child: HWND, lparam: LPARAM) -> BOOL {
        let found = &mut *(lparam.0 as *mut bool);
        let mut class_name = [0u8; 64];
        let len = GetClassNameA(child, &mut class_name);
        if std::str::from_utf8(&class_name[..len as usize]).unwrap_or("") == "SysTabControl32" {
            *found = true;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut found = false;
    let _ = EnumChildWindows(
        Some(hwnd),
        Some(child_proc),
        LPARAM(&mut found as *mut bool as isize),
    );
    found
}

unsafe fn has_visible_owner(hwnd: HWND) -> bool {
    GetWindow(hwnd, GW_OWNER)
        .is_ok_and(|owner| !owner.is_invalid() && IsWindowVisible(owner).as_bool())
}

unsafe extern "system" fn enum_alttab_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<RawAltTabWindow>);

    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }

    let mut cloaked = 0u32;
    let size = std::mem::size_of::<u32>() as u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut _ as *mut _,
        size,
    )
    .is_ok()
        && cloaked != 0
    {
        return true.into();
    }

    let mut text = [0u16; 512];
    let len = GetWindowTextW(hwnd, &mut text);
    if len == 0 {
        return true.into();
    }
    let title = String::from_utf16_lossy(&text[..len as usize]);

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
        return true.into();
    }

    if (ex_style & WS_EX_APPWINDOW.0) == 0 && has_visible_owner(hwnd) {
        return true.into();
    }

    if matches!(
        title.as_str(),
        "Program Manager" | "Bloom" | "Bloom Dock" | "Ethra Dock" | "Ethra Notch" | "Overlay" | "ETHRA Overlay"
    ) {
        return true.into();
    }

    let mut process_id = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut process_id));
    if process_id == std::process::id() {
        return true.into();
    }

    if let Ok(process_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) {
        let mut path_buf = [0u16; 1024];
        let mut path_len = path_buf.len() as u32;
        if QueryFullProcessImageNameW(
            process_handle,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
        .is_ok()
        {
            let path = String::from_utf16_lossy(&path_buf[..path_len as usize]);
            let lowercase_path = path.to_lowercase();

            let mut class_name = [0u8; 256];
            let class_len = GetClassNameA(hwnd, &mut class_name);
            let window_class =
                std::str::from_utf8(&class_name[..class_len as usize]).unwrap_or("");

            let is_explorer_window = window_class == "CabinetWClass"
                || window_class == "ExploreWClass"
                || (window_class == "#32770" && dialog_has_tab_control(hwnd));

            if (lowercase_path.contains("bloom.exe") && title != "Settings")
                || lowercase_path.contains("ethra-overlay.exe")
                || lowercase_path.contains("conhost.exe")
                || (lowercase_path.contains("explorer.exe") && !is_explorer_window)
                || lowercase_path.contains("shellexperiencehost.exe")
                || lowercase_path.contains("searchhost.exe")
                || lowercase_path.contains("startmenuexperiencehost.exe")
                || lowercase_path.contains("textinputhost.exe")
                || (lowercase_path.contains("applicationframehost.exe")
                    && window_class != "ApplicationFrameWindow")
            {
                let _ = CloseHandle(process_handle);
                return true.into();
            }

            let exe_stem = Path::new(&path)
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or(&title)
                .to_string();

            let is_uwp_core_window = window_class == "Windows.UI.Core.CoreWindow";
            let is_browser_host = lowercase_path.contains("msedge.exe")
                || lowercase_path.contains("chrome.exe")
                || lowercase_path.contains("brave.exe");

            let app_name = if (is_browser_host
                || exe_stem == "ApplicationFrameHost"
                || exe_stem == "SystemSettings")
                && !title.is_empty()
            {
                title
                    .split(" - ")
                    .next()
                    .map(|s| s.trim())
                    .unwrap_or(&title)
                    .to_string()
            } else if exe_stem.eq_ignore_ascii_case("explorer") && title.is_empty() {
                "File Explorer".to_string()
            } else {
                exe_stem
            };

            if !is_uwp_core_window {
                list.push(RawAltTabWindow {
                    hwnd: hwnd.0 as isize,
                    title,
                    app_name,
                    path,
                });
            }
        }
        let _ = CloseHandle(process_handle);
    }

    true.into()
}

/// Enumerate visible, non-cloaked top-level windows in Z-order suitable for Alt+Tab.
pub fn get_alttab_windows() -> Vec<AltTabWindowInfo> {
    let mut raw_windows: Vec<RawAltTabWindow> = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(enum_alttab_windows_proc),
            LPARAM(&mut raw_windows as *mut Vec<RawAltTabWindow> as isize),
        );
    }

    let mut app_counts: HashMap<String, usize> = HashMap::new();
    for w in &raw_windows {
        *app_counts.entry(w.app_name.clone()).or_insert(0) += 1;
    }

    raw_windows
        .into_iter()
        .map(|w| {
            let count = app_counts.get(&w.app_name).copied().unwrap_or(1);
            AltTabWindowInfo {
                hwnd: w.hwnd,
                title: w.title,
                app_name: w.app_name,
                path: w.path,
                count,
            }
        })
        .collect()
}

/// Restore and focus the target window.
pub fn switch_to_window(hwnd: isize) -> bool {
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        GetForegroundWindow() == hwnd
    }
}

/// Request graceful close (`WM_CLOSE`) on the target window.
pub fn close_window(hwnd: isize) -> bool {
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok()
    }
}

/// Launch a new instance of an executable path.
pub fn launch_new_instance(path: &str) -> bool {
    if path.is_empty() || path.contains('!') {
        return false;
    }
    let wide_path: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
    let wide_open: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR(wide_open.as_ptr()),
            PCWSTR(wide_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        (res.0 as isize) > 32
    }
}

fn send_start_menu_mask() {
    let mask = VIRTUAL_KEY(MASK_VK);
    let inputs = [
        win_tap::keyboard_input(mask, 0, Default::default()),
        win_tap::keyboard_input(mask, 0, KEYEVENTF_KEYUP),
    ];
    unsafe {
        if SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) == 1 {
            let _ = SendInput(&inputs[1..], std::mem::size_of::<INPUT>() as i32);
        }
    }
}

pub(crate) fn emit_hook_event(event: AltTabEvent) {
    if let Some(sink) = hook_event_sink() {
        if let Err(error) = sink.emit(ShellEvent::from(event)) {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Alt+Tab hook event delivery failed: {}",
                error.message
            );
        }
    }
}

unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let vk_code = VIRTUAL_KEY(kb.vkCode as u16);
        let is_down = wparam.0 == WM_KEYDOWN as usize || wparam.0 == WM_SYSKEYDOWN as usize;
        let is_up = wparam.0 == WM_KEYUP as usize || wparam.0 == WM_SYSKEYUP as usize;

        // Synthetic Win from the Dock must still open the native Start menu.
        if kb.flags.0 & LLKHF_INJECTED.0 != 0 {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        let action = win_tap::keyboard(kb, is_down);
        if action == win_tap::Action::Consume {
            return LRESULT(1);
        }
        if action == win_tap::Action::Toggle {
            // Mask any asynchronous native Start tracking before focus changes.
            // Chords never return Toggle; their first trigger is replayed separately.
            send_start_menu_mask();
            emit_hook_event(AltTabEvent::Open(AltTabOpenPayload {
                direction: 0,
                mode: AltTabMode::All,
                active_hwnd: foreground_root(),
                pinned: true,
                source: AltTabSource::Search,
            }));
            return LRESULT(1);
        }

        if ALT_TAB_ENABLED.load(Ordering::Relaxed) {
            let is_alt_key = vk_code == VK_MENU || vk_code == VK_LMENU || vk_code == VK_RMENU;
            if is_alt_key {
                if is_down {
                    ALT_KEY_DOWN.store(true, Ordering::Relaxed);
                } else if is_up {
                    ALT_KEY_DOWN.store(false, Ordering::Relaxed);
                }
            }

            let is_alt_down = (kb.flags.0 & 0x20) != 0
                || ALT_KEY_DOWN.load(Ordering::Relaxed)
                || (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(VK_LMENU.0 as i32) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(VK_RMENU.0 as i32) as u16 & 0x8000) != 0;

            let is_switch_key = vk_code == VK_TAB || vk_code == VK_OEM_3;
            // A clicked/pinned drawer owns keyboard input. Do not intercept
            // editing/navigation keys that Slint must receive in that window.
            let mut foreground_pid = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut foreground_pid));
            let drawer_has_focus = foreground_pid == std::process::id();

            if is_switch_key
                && (is_alt_down
                    || (ALT_TAB_ACTIVE.load(Ordering::Relaxed)
                        && !ALT_TAB_PINNED.load(Ordering::Relaxed)
                        && !drawer_has_focus))
            {
                if is_down {
                    let is_shift =
                        (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                    let direction: i32 = if is_shift { -1 } else { 1 };
                    let is_same_app = vk_code == VK_OEM_3;
                    let was_active = ALT_TAB_ACTIVE.swap(true, Ordering::SeqCst);
                    if !was_active {
                        send_start_menu_mask();
                        let pinned = !ALT_TAB_CONFIRM_ON_RELEASE.load(Ordering::Relaxed);
                        ALT_TAB_PINNED.store(pinned, Ordering::SeqCst);

                        emit_hook_event(AltTabEvent::Open(AltTabOpenPayload {
                            direction,
                            mode: if is_same_app {
                                AltTabMode::SameApp
                            } else {
                                AltTabMode::All
                            },
                            active_hwnd: foreground_root(),
                            pinned,
                            source: AltTabSource::Keyboard,
                        }));
                    } else {
                        emit_hook_event(AltTabEvent::Cycle(direction));
                    }
                }
                return LRESULT(1);
            }

            if ALT_TAB_ACTIVE.load(Ordering::Relaxed) {
                // Pinned drawers own native focus: Slint handles menu Escape,
                // Return and arrow navigation, while ordinary text passes through.
                if is_down && !drawer_has_focus {
                    if vk_code == VK_ESCAPE {
                        ALT_TAB_ACTIVE.store(false, Ordering::SeqCst);
                        ALT_TAB_PINNED.store(false, Ordering::SeqCst);
                        emit_hook_event(AltTabEvent::Close);
                        return LRESULT(1);
                    } else if vk_code == VK_RETURN {
                        ALT_TAB_ACTIVE.store(false, Ordering::SeqCst);
                        emit_hook_event(AltTabEvent::Confirm);
                        return LRESULT(1);
                    } else if (vk_code == VK_UP
                        || vk_code == VK_LEFT
                        || vk_code == VK_DOWN
                        || vk_code == VK_RIGHT)
                        && !ALT_TAB_PINNED.load(Ordering::Relaxed)
                    {
                        let direction: i32 =
                            if vk_code == VK_UP || vk_code == VK_LEFT { -1 } else { 1 };
                        emit_hook_event(AltTabEvent::Cycle(direction));
                        return LRESULT(1);
                    }
                } else if is_up
                    && (vk_code == VK_MENU || vk_code == VK_LMENU || vk_code == VK_RMENU)
                    && !ALT_TAB_PINNED.load(Ordering::Relaxed)
                {
                    ALT_TAB_ACTIVE.store(false, Ordering::SeqCst);
                    emit_hook_event(AltTabEvent::Confirm);
                    // Let Alt keyup reach the OS so modifier state resets cleanly.
                }
            }
        }
    }

    CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam)
}

unsafe fn foreground_root() -> isize {
    let foreground = GetForegroundWindow();
    let root = GetAncestor(foreground, GA_ROOTOWNER);
    (if root.0.is_null() { foreground } else { root }).0 as isize
}

/// Start the dedicated OS thread running `WH_KEYBOARD_LL` for Alt+Tab and search.
pub fn start_keyboard_hook(
    event_sink: Arc<dyn EventSink>,
) -> Result<HookThreadHandle, HookThreadError> {
    set_hook_event_sink(event_sink)?;
    let result = HookThreadHandle::spawn("ethra-alttab-kb-hook", || unsafe {
        win_tap::cancel();
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), None, 0)
            .map_err(|error| error.to_string())
    });
    if result.is_err() {
        clear_hook_event_sink_if_idle();
    }
    result
}
