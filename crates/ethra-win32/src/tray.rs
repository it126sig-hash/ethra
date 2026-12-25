use ethra_core::tray::TrayApp;
use std::collections::HashMap;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, GUID, Interface, PCWSTR, PWSTR, w};

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

unsafe fn open_key(parent: HKEY, name: &str) -> Option<Key> {
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut key = HKEY::default();
    RegOpenKeyExW(parent, PCWSTR(name.as_ptr()), Some(0), KEY_READ, &mut key)
        .ok()
        .ok()?;
    Some(Key(key))
}

unsafe fn value(key: HKEY, name: &str, expected: REG_VALUE_TYPE) -> Option<Vec<u8>> {
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut kind = REG_VALUE_TYPE::default();
    let mut size = 0;
    RegQueryValueExW(
        key,
        PCWSTR(name.as_ptr()),
        None,
        Some(&mut kind),
        None,
        Some(&mut size),
    )
    .ok()
    .ok()?;
    if kind != expected || size > 65_536 {
        return None;
    }
    let mut bytes = vec![0; size as usize];
    RegQueryValueExW(
        key,
        PCWSTR(name.as_ptr()),
        None,
        Some(&mut kind),
        Some(bytes.as_mut_ptr()),
        Some(&mut size),
    )
    .ok()
    .ok()?;
    if kind != expected {
        return None;
    }
    bytes.truncate(size as usize);
    Some(bytes)
}

unsafe fn string(key: HKEY, name: &str) -> Option<String> {
    let bytes = value(key, name, REG_SZ)?;
    let chars: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|byte| u16::from_le_bytes([byte[0], byte[1]]))
        .take_while(|ch| *ch != 0)
        .collect();
    String::from_utf16(&chars).ok()
}

fn parse_guid(text: &str) -> Option<GUID> {
    GUID::try_from(text.trim_start_matches('{').trim_end_matches('}')).ok()
}

unsafe fn resolve_path(path: &str) -> Option<String> {
    if !path.starts_with('{') {
        return Some(path.to_owned());
    }
    let end = path.find('}')?;
    let id = parse_guid(&path[..=end])?;
    let folder = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
    let base = folder.to_string().ok();
    CoTaskMemFree(Some(folder.0 as _));
    Some(format!("{}{}", base?, &path[end + 1..]))
}

struct IconCandidate {
    key: String,
    path: String,
    identifier: NOTIFYICONIDENTIFIER,
    promoted: bool,
}

unsafe extern "system" fn collect_window(hwnd: HWND, param: LPARAM) -> BOOL {
    let windows = &mut *(param.0 as *mut Vec<(isize, String)>);
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if let Some(path) = process_image_path(pid) {
        windows.push((hwnd.0 as isize, path));
    }
    BOOL(1)
}

unsafe fn process_windows() -> Vec<(isize, String)> {
    let mut windows = Vec::new();
    let param = LPARAM(&mut windows as *mut Vec<(isize, String)> as isize);
    let _ = EnumWindows(Some(collect_window), param);
    // Some apps own their notification icon through a message-only window.
    let mut previous = None;
    while let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), previous, PCWSTR::null(), PCWSTR::null())
    {
        let _ = collect_window(hwnd, param);
        previous = Some(hwnd);
    }
    windows
}

pub fn process_image_path(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    result.ok()?;
    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

fn live_icons(windows: &[(isize, String)], include_own: bool) -> Vec<IconCandidate> {
    unsafe {
        let Some(root) = open_key(HKEY_CURRENT_USER, "Control Panel\\NotifyIconSettings") else {
            return Vec::new();
        };
        let own_path = std::env::current_exe()
            .ok()
            .map(|path| path.to_string_lossy().to_lowercase());
        let mut result = Vec::new();
        for index in 0..4096 {
            let mut name = [0u16; 256];
            let mut length = name.len() as u32;
            if RegEnumKeyExW(
                root.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            )
            .is_err()
            {
                break;
            }
            let key_name = String::from_utf16_lossy(&name[..length as usize]);
            let Some(key) = open_key(root.0, &key_name) else {
                continue;
            };
            let Some(path) = string(key.0, "ExecutablePath").and_then(|path| resolve_path(&path))
            else {
                continue;
            };
            if !include_own && own_path.as_deref() == Some(&path.to_lowercase()) {
                continue;
            }

            let mut identifier = NOTIFYICONIDENTIFIER {
                cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
                ..Default::default()
            };
            if let Some(guid) = string(key.0, "IconGuid").and_then(|value| parse_guid(&value)) {
                identifier.guidItem = guid;
                if !windows
                    .iter()
                    .any(|(_, executable)| executable.eq_ignore_ascii_case(&path))
                    || Shell_NotifyIconGetRect(&identifier).is_err()
                {
                    continue;
                }
            } else if let Some(uid) = value(key.0, "UID", REG_DWORD)
                .and_then(|value| <[u8; 4]>::try_from(value).ok())
                .map(u32::from_le_bytes)
            {
                identifier.uID = uid;
                let owner = windows.iter().find(|(hwnd, executable)| {
                    if !executable.eq_ignore_ascii_case(&path) {
                        return false;
                    }
                    identifier.hWnd = HWND(*hwnd as _);
                    Shell_NotifyIconGetRect(&identifier).is_ok()
                });
                if owner.is_none() {
                    continue;
                }
            } else {
                continue;
            }
            result.push(IconCandidate {
                key: key_name,
                path,
                identifier,
                promoted: value(key.0, "IsPromoted", REG_DWORD)
                    .and_then(|v| <[u8; 4]>::try_from(v).ok())
                    .map(u32::from_le_bytes)
                    == Some(1),
            });
        }
        result
    }
}

fn is_explorer_hosted_icon(path: &str) -> bool {
    std::path::Path::new(path)
        .file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("explorer.exe"))
}

fn group_icons(
    windows: &[(isize, String)],
    icons: Vec<IconCandidate>,
    mut name_resolver: impl FnMut(&str) -> String,
) -> Vec<TrayApp> {
    let mut apps: HashMap<String, TrayApp> = HashMap::new();
    for icon in icons
        .into_iter()
        .filter(|icon| !is_explorer_hosted_icon(&icon.path))
    {
        let key = icon.path.to_lowercase();
        let app = apps.entry(key).or_insert_with(|| TrayApp {
            name: name_resolver(&icon.path),
            window_handles: windows
                .iter()
                .filter(|(_, path)| path.eq_ignore_ascii_case(&icon.path))
                .map(|(handle, _)| *handle)
                .collect(),
            path: icon.path,
            tray_ids: Vec::new(),
        });
        app.tray_ids.push(icon.key);
    }
    let mut apps: Vec<_> = apps.into_values().collect();
    apps.sort_by(|a, b| a.path.cmp(&b.path));
    apps
}

/// Discover live notification icons and group them by executable path.
/// The host provides display-name policy so this crate remains independent of UI framework.
pub fn enumerate_with_name_resolver(name_resolver: impl FnMut(&str) -> String) -> Vec<TrayApp> {
    unsafe {
        let windows = process_windows();
        let icons = live_icons(&windows, false);
        group_icons(&windows, icons, name_resolver)
    }
}

/// Host-owned process and taskbar state needed while temporarily exposing tray UI.
pub trait TrayHost {
    fn is_shutting_down(&self) -> bool;
    fn taskbar_is_hidden(&self) -> bool;
    fn original_tray_rect(&self) -> Option<RECT>;
    fn try_begin_interaction(&self) -> bool;
    fn set_interaction_active(&self, active: bool);
    fn restore_taskbar(&self);
    fn process_image_path(&self, pid: u32) -> Option<String>;
    fn friendly_process_name(&self, path: &str) -> String;
    fn cancel_menu_wait(&self) -> bool {
        false
    }
    fn allow_shell_style_changes(&self) -> bool {
        true
    }
}

/// Keep COM initialized on this thread, including between Shell and UIA calls.
#[must_use]
pub struct ComApartment(std::marker::PhantomData<std::rc::Rc<()>>);

impl ComApartment {
    pub fn enter_mta() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|error| error.to_string())?;
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

/// Restores temporary Explorer changes even when UI Automation fails.
struct TrayExposure<'a> {
    host: &'a dyn TrayHost,
    taskbar: HWND,
    rect: RECT,
    style: i32,
    was_hidden: bool,
    overflow: Option<HWND>,
    parked_overflow: Option<RECT>,
}

fn user_opened_overflow(owned: Option<HWND>, current: HWND, visible: bool) -> bool {
    visible && owned != Some(current)
}

impl<'a> TrayExposure<'a> {
    unsafe fn new(host: &'a dyn TrayHost) -> Result<Self, String> {
        let mut guard = Self::reserve(host)?;
        guard.expose_taskbar()?;
        Ok(guard)
    }

    // UI Automation can often address hidden elements without showing Explorer.
    unsafe fn reserve(host: &'a dyn TrayHost) -> Result<Self, String> {
        if host.is_shutting_down() {
            return Err("Bloom is shutting down.".into());
        }
        if !host.try_begin_interaction() {
            return Err("Another tray menu is already opening.".into());
        }
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null())
            .map_err(|_| "Windows taskbar is unavailable.".to_string())
            .and_then(|hwnd| {
                let mut rect = RECT::default();
                GetWindowRect(hwnd, &mut rect).map_err(|error| error.to_string())?;
                Ok((hwnd, rect))
            });
        let (hwnd, rect) = match taskbar {
            Ok(taskbar) => taskbar,
            Err(error) => {
                host.set_interaction_active(false);
                return Err(error);
            }
        };
        let guard = Self {
            host,
            taskbar: hwnd,
            rect,
            style: GetWindowLongW(hwnd, GWL_EXSTYLE),
            was_hidden: false,
            overflow: None,
            parked_overflow: None,
        };
        Ok(guard)
    }

    unsafe fn expose_taskbar(&mut self) -> Result<(), String> {
        let host = self.host;
        let hwnd = self.taskbar;
        self.was_hidden = host.taskbar_is_hidden();
        if self.was_hidden {
            if host.allow_shell_style_changes() {
                SetWindowLongW(
                    hwnd,
                    GWL_EXSTYLE,
                    self.style | WS_EX_LAYERED.0 as i32 | WS_EX_TRANSPARENT.0 as i32,
                );
                SetLayeredWindowAttributes(
                    hwnd,
                    windows::Win32::Foundation::COLORREF(0),
                    1,
                    LWA_ALPHA,
                )
                .map_err(|error| error.to_string())?;
            }
            if let Some(rect) = host.original_tray_rect() {
                SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .map_err(|error| error.to_string())?;
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }

    unsafe fn expose_overflow(
        &mut self,
        automation: &IUIAutomation,
        park: bool,
    ) -> Result<(), String> {
        let find_overflow = || {
            FindWindowW(w!("TopLevelWindowForOverflowXamlIsland"), PCWSTR::null())
                .or_else(|_| FindWindowW(w!("NotifyIconOverflowWindow"), PCWSTR::null()))
        };
        let has_icons = |hwnd| -> bool {
            let bridge = FindWindowExW(
                Some(hwnd),
                None,
                w!("Windows.UI.Composition.DesktopWindowContentBridge"),
                PCWSTR::null(),
            )
            .or_else(|_| FindWindowExW(Some(hwnd), None, w!("ToolbarWindow32"), PCWSTR::null()))
            .unwrap_or(hwnd);
            let Ok(root) = automation.ElementFromHandle(bridge) else {
                return false;
            };
            let Ok(condition) = automation.CreateTrueCondition() else {
                return false;
            };
            let Ok(elements) = root.FindAll(TreeScope_Descendants, &condition) else {
                return false;
            };
            (0..elements.Length().unwrap_or(0)).any(|index| {
                elements.GetElement(index).is_ok_and(|element| {
                    element
                        .CurrentAutomationId()
                        .is_ok_and(|id| id == "NotifyItemIcon")
                })
            })
        };
        if let Ok(hwnd) = find_overflow() {
            // A failed first attempt may have shown an empty flyout. Retry
            // its UIA icon check after exposing the taskbar.
            if user_opened_overflow(self.overflow, hwnd, IsWindowVisible(hwnd).as_bool()) {
                // Do not toggle or later hide a flyout opened by the user.
                return Ok(());
            }
            self.overflow = Some(hwnd);
            // Realize the hidden UIA tree outside the visible desktop. Preserve
            // Explorer's original location even when element lookup fails.
            let mut rect = RECT::default();
            if park && GetWindowRect(hwnd, &mut rect).is_ok() {
                let x = GetSystemMetrics(SM_XVIRTUALSCREEN) - (rect.right - rect.left) - 64;
                if SetWindowPos(
                    hwnd,
                    None,
                    x,
                    rect.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .is_ok()
                {
                    self.parked_overflow = Some(rect);
                }
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            for _ in 0..6 {
                if has_icons(hwnd) {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        let bridge = FindWindowExW(
            Some(self.taskbar),
            None,
            w!("Windows.UI.Composition.DesktopWindowContentBridge"),
            PCWSTR::null(),
        )
        .unwrap_or(self.taskbar);
        let root = automation
            .ElementFromHandle(bridge)
            .map_err(|e| e.to_string())?;
        let condition = automation
            .CreateTrueCondition()
            .map_err(|e| e.to_string())?;
        let elements = root
            .FindAll(TreeScope_Descendants, &condition)
            .map_err(|e| e.to_string())?;
        for index in 0..elements.Length().unwrap_or(0) {
            let Ok(element) = elements.GetElement(index) else {
                continue;
            };
            if element
                .CurrentAutomationId()
                .is_ok_and(|id| id == "SystemTrayIcon")
                && (element.CurrentName().is_ok_and(|name| {
                    let lower = name.to_string().to_lowercase();
                    lower.starts_with("show hidden")
                        || lower.contains("hidden")
                        || lower.contains("tersembunyi")
                        || lower.contains("ausgeblendet")
                        || lower.contains("masqu")
                        || lower.contains("oculto")
                        || lower.contains("chevron")
                }) || element.CurrentControlType().ok() == Some(UIA_ButtonControlTypeId))
            {
                let pattern = element
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .map_err(|e| e.to_string())?;
                if element.CurrentName().is_ok_and(|name| {
                    let lower = name.to_string().to_lowercase();
                    lower.ends_with("hide") || lower.contains("sembunyikan")
                }) {
                    pattern.Invoke().map_err(|e| e.to_string())?;
                }
                pattern.Invoke().map_err(|e| e.to_string())?;
                for _ in 0..20 {
                    if let Ok(hwnd) = find_overflow() {
                        self.overflow = Some(hwnd);
                        if IsWindowVisible(hwnd).as_bool() && has_icons(hwnd) {
                            return Ok(());
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                break;
            }
        }
        Err(
            "Windows could not expose this app's tray icon. Open the system tray and try again."
                .into(),
        )
    }
}

impl Drop for TrayExposure<'_> {
    fn drop(&mut self) {
        unsafe {
            if let Some(hwnd) = self.overflow {
                let _ = ShowWindow(hwnd, SW_HIDE);
                if let Some(rect) = self.parked_overflow {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            if self.was_hidden && !self.host.is_shutting_down() && self.host.taskbar_is_hidden() {
                let _ = ShowWindow(self.taskbar, SW_HIDE);
                if self.host.allow_shell_style_changes() {
                    SetWindowLongW(self.taskbar, GWL_EXSTYLE, self.style);
                }
                let _ = SetWindowPos(
                    self.taskbar,
                    None,
                    self.rect.left,
                    self.rect.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            if self.was_hidden && (self.host.is_shutting_down() || !self.host.taskbar_is_hidden()) {
                self.host.restore_taskbar();
            }
            self.host.set_interaction_active(false);
        }
    }
}

unsafe fn tray_order() -> Result<HashMap<String, usize>, String> {
    let root = open_key(HKEY_CURRENT_USER, "Control Panel\\NotifyIconSettings")
        .ok_or("Windows tray settings are unavailable.")?;
    let bytes =
        value(root.0, "UIOrderList", REG_BINARY).ok_or("Windows tray order is unavailable.")?;
    let (entries, remainder) = bytes.as_chunks::<8>();
    if !remainder.is_empty() {
        return Err("Windows tray order is invalid.".into());
    }
    Ok(entries
        .iter()
        .enumerate()
        .map(|(index, bytes)| (u64::from_le_bytes(*bytes).to_string(), index))
        .collect())
}

fn normalized_label(label: &str) -> String {
    label
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn matches_icon_label(label: &str, target: &IconCandidate, host: &dyn TrayHost) -> bool {
    let name = normalized_label(label);
    let friendly = normalized_label(&host.friendly_process_name(&target.path));
    let stem = std::path::Path::new(&target.path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(normalized_label)
        .unwrap_or_default();
    (!friendly.is_empty() && name.contains(&friendly)) || (!stem.is_empty() && name.contains(&stem))
}

unsafe fn find_overflow_icon(
    automation: &IUIAutomation,
    icons: &[IconCandidate],
    target: &IconCandidate,
    host: &dyn TrayHost,
) -> Result<IUIAutomationElement3, String> {
    let hwnd = FindWindowW(w!("TopLevelWindowForOverflowXamlIsland"), PCWSTR::null())
        .or_else(|_| FindWindowW(w!("NotifyIconOverflowWindow"), PCWSTR::null()))
        .map_err(|_| "Windows tray overflow is unavailable.")?;
    let bridge = FindWindowExW(
        Some(hwnd),
        None,
        w!("Windows.UI.Composition.DesktopWindowContentBridge"),
        PCWSTR::null(),
    )
    .or_else(|_| FindWindowExW(Some(hwnd), None, w!("ToolbarWindow32"), PCWSTR::null()))
    .unwrap_or(hwnd);
    let root = automation
        .ElementFromHandle(bridge)
        .map_err(|error| error.to_string())?;
    let condition = automation
        .CreateTrueCondition()
        .map_err(|error| error.to_string())?;
    let elements = root
        .FindAll(TreeScope_Descendants, &condition)
        .map_err(|error| error.to_string())?;
    let mut buttons = Vec::new();
    for index in 0..elements.Length().unwrap_or(0) {
        let Ok(element) = elements.GetElement(index) else {
            continue;
        };
        if element
            .CurrentAutomationId()
            .is_ok_and(|id| id == "NotifyItemIcon")
            && element.CurrentControlType().ok() == Some(UIA_ButtonControlTypeId)
        {
            buttons.push(element);
        }
    }
    let labelled: Vec<_> = buttons
        .iter()
        .filter(|button| {
            let label = button.CurrentName().unwrap_or_default().to_string();
            matches_icon_label(&label, target, host)
                && !icons
                    .iter()
                    .any(|icon| icon.key != target.key && matches_icon_label(&label, icon, host))
        })
        .collect();
    if let [button] = labelled[..] {
        return button.cast().map_err(|error| error.to_string());
    }
    if let Ok(order) = tray_order() {
        let mut hidden: Vec<_> = icons.iter().filter(|icon| !icon.promoted).collect();
        hidden.sort_by_key(|icon| order.get(&icon.key).copied().unwrap_or(usize::MAX));
        if let Some(position) = hidden.iter().position(|icon| icon.key == target.key) {
            if position < buttons.len() {
                return buttons
                    .remove(position)
                    .cast()
                    .map_err(|error| error.to_string());
            }
        }
    }
    Err("Windows could not identify this app's tray icon.".into())
}

unsafe fn find_promoted_icon(
    automation: &IUIAutomation,
    target: &IconCandidate,
    host: &dyn TrayHost,
) -> Result<IUIAutomationElement3, String> {
    let icon = Shell_NotifyIconGetRect(&target.identifier)
        .map_err(|_| "This tray icon is no longer running.")?;
    let taskbar = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null())
        .map_err(|_| "Windows taskbar is unavailable.")?;
    let bridge = FindWindowExW(
        Some(taskbar),
        None,
        w!("Windows.UI.Composition.DesktopWindowContentBridge"),
        PCWSTR::null(),
    )
    .unwrap_or(taskbar);
    let root = automation
        .ElementFromHandle(bridge)
        .map_err(|error| error.to_string())?;
    let condition = automation
        .CreateTrueCondition()
        .map_err(|error| error.to_string())?;
    let elements = root
        .FindAll(TreeScope_Descendants, &condition)
        .map_err(|error| error.to_string())?;
    let dpi = GetDpiForWindow(taskbar).max(96) as f64;
    let center_x = (icon.left + icon.right) as f64 / 2.0;
    let center_y = (icon.top + icon.bottom) as f64 / 2.0;
    let mut matches = Vec::new();
    for index in 0..elements.Length().unwrap_or(0) {
        let Ok(element) = elements.GetElement(index) else {
            continue;
        };
        if !element
            .CurrentAutomationId()
            .is_ok_and(|id| id == "SystemTrayIcon")
        {
            continue;
        }
        let Ok(bounds) = element.CurrentBoundingRectangle() else {
            continue;
        };
        if bounds.right - bounds.left > 128 || bounds.bottom - bounds.top > 128 {
            continue;
        }
        let hit = |x: f64, y: f64| {
            x >= bounds.left as f64
                && x < bounds.right as f64
                && y >= bounds.top as f64
                && y < bounds.bottom as f64
        };
        if target.promoted
            && (hit(center_x, center_y) || hit(center_x * 96.0 / dpi, center_y * 96.0 / dpi))
        {
            matches.push(element);
        }
    }
    if matches.len() == 1 {
        return matches.remove(0).cast().map_err(|error| error.to_string());
    }
    let labelled: Vec<_> = (0..elements.Length().unwrap_or(0))
        .filter_map(|index| elements.GetElement(index).ok())
        .filter(|element| {
            element
                .CurrentAutomationId()
                .is_ok_and(|id| id == "SystemTrayIcon")
                && element
                    .CurrentName()
                    .is_ok_and(|name| matches_icon_label(&name.to_string(), target, host))
        })
        .collect();
    if labelled.len() == 1 {
        return labelled
            .into_iter()
            .next()
            .unwrap()
            .cast()
            .map_err(|error| error.to_string());
    }
    Err("Windows could not identify this app's tray icon.".into())
}

fn overflow_position(anchor: POINT, area: RECT, size: (i32, i32)) -> (i32, i32) {
    (
        anchor
            .x
            .clamp(area.left, (area.right - size.0).max(area.left)),
        (anchor.y - size.1 / 2).clamp(area.top, (area.bottom - size.1).max(area.top)),
    )
}

/// Keep the Explorer flyout alive on the tray worker until dismissed.
pub fn open_native_tray(anchor: POINT, host: &dyn TrayHost) -> Result<(), String> {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
    };
    unsafe {
        let _com = ComApartment::enter_mta()?;
        let mut guard = TrayExposure::reserve(host)?;
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.to_string())?;
        // Leave the leased taskbar parked unless Explorer needs its chevron.
        if guard.expose_overflow(&automation, false).is_err() {
            if host.cancel_menu_wait() {
                return Ok(());
            }
            guard.expose_taskbar()?;
            guard.expose_overflow(&automation, false)?;
        }
        let Some(hwnd) = guard.overflow else {
            return Ok(()); // Explorer already owned a visible flyout.
        };
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).map_err(|e| e.to_string())?;
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return Err("Windows tray is unavailable.".into());
        }
        guard.parked_overflow = Some(rect);
        let (x, y) = overflow_position(
            anchor,
            info.rcWork,
            (rect.right - rect.left, rect.bottom - rect.top),
        );
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .map_err(|e| e.to_string())?;
        let _ = SetForegroundWindow(hwnd);
        let pressed = || {
            [VK_LBUTTON, VK_RBUTTON]
                .iter()
                .any(|k| GetAsyncKeyState(k.0.into()) < 0)
        };
        let mut was_down = pressed();
        while !host.cancel_menu_wait() && IsWindowVisible(hwnd).as_bool() {
            let down = pressed();
            if GetAsyncKeyState(VK_ESCAPE.0.into()) < 0 {
                break;
            }
            if down && !was_down {
                let mut cursor = POINT::default();
                if GetCursorPos(&mut cursor).is_ok()
                    && GetWindowRect(hwnd, &mut rect).is_ok()
                    && (!(rect.left..rect.right).contains(&cursor.x)
                        || !(rect.top..rect.bottom).contains(&cursor.y))
                {
                    break;
                }
            }
            was_down = down;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Ok(())
    }
}

/// Activate a live notification icon through its UI Automation element.
pub fn activate_tray_icon(key: &str, host: &dyn TrayHost) -> Result<(), String> {
    unsafe {
        let _com = ComApartment::enter_mta()?;
        let windows = process_windows();
        let icons = live_icons(&windows, true);
        let icon = icons
            .iter()
            .find(|icon| icon.key == key)
            .ok_or("This tray icon is no longer running.")?;
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .map_err(|error| error.to_string())?;
        if let Ok(options) = automation.cast::<IUIAutomation2>() {
            let _ = options.SetConnectionTimeout(1000);
            let _ = options.SetTransactionTimeout(2000);
        }
        let mut exposure = TrayExposure::new(host)?;
        let element = if icon.promoted {
            find_promoted_icon(&automation, icon, host).or_else(|_| {
                exposure.expose_overflow(&automation, false)?;
                find_overflow_icon(&automation, &icons, icon, host)
            })?
        } else {
            exposure
                .expose_overflow(&automation, false)
                .and_then(|_| find_overflow_icon(&automation, &icons, icon, host))
                .or_else(|_| find_promoted_icon(&automation, icon, host))?
        };
        Shell_NotifyIconGetRect(&icon.identifier)
            .map_err(|_| "This tray icon is no longer running.")?;
        let element: IUIAutomationElement = element.cast().map_err(|error| error.to_string())?;
        let mut activated = false;
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Ok(pattern) =
            element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        {
            if pattern.Invoke().is_ok() {
                activated = true;
            }
        }
        if !activated {
            if let Ok(legacy) = element
                .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                    UIA_LegacyIAccessiblePatternId,
                )
            {
                if legacy.DoDefaultAction().is_ok() {
                    activated = true;
                }
            }
        }
        if !activated && host.allow_shell_style_changes() {
            if let Ok(rect) = element.CurrentBoundingRectangle() {
                let cx = (rect.left + rect.right) / 2;
                let cy = (rect.top + rect.bottom) / 2;
                let mut original_cursor = POINT::default();
                let _ = GetCursorPos(&mut original_cursor);
                let taskbar_style = GetWindowLongW(exposure.taskbar, GWL_EXSTYLE);
                let _ = SetWindowLongW(
                    exposure.taskbar,
                    GWL_EXSTYLE,
                    taskbar_style & !(WS_EX_TRANSPARENT.0 as i32),
                );
                if let Some(overflow) = exposure.overflow {
                    let style = GetWindowLongW(overflow, GWL_EXSTYLE);
                    let _ = SetWindowLongW(
                        overflow,
                        GWL_EXSTYLE,
                        style & !(WS_EX_TRANSPARENT.0 as i32),
                    );
                }
                let _ = SetCursorPos(cx, cy);
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, mouse_event,
                };
                mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
                std::thread::sleep(std::time::Duration::from_millis(15));
                mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                std::thread::sleep(std::time::Duration::from_millis(30));
                mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
                std::thread::sleep(std::time::Duration::from_millis(15));
                mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                let _ = SetCursorPos(original_cursor.x, original_cursor.y);
                let _ = SetWindowLongW(exposure.taskbar, GWL_EXSTYLE, taskbar_style);
                activated = true;
            }
        }
        if activated {
            Ok(())
        } else {
            Err("Windows could not activate this tray icon.".into())
        }
    }
}

unsafe fn visible_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let windows = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            windows.push(hwnd);
        }
        BOOL(1)
    }
    let mut windows = Vec::new();
    let _ = EnumWindows(Some(collect), LPARAM(&mut windows as *mut _ as isize));
    windows
}

unsafe fn move_new_menu_to(
    host: &dyn TrayHost,
    app_path: &str,
    before: &[HWND],
    anchor: POINT,
) -> Option<HWND> {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !host.cancel_menu_wait() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
        let Some(menu) = visible_windows().into_iter().find(|hwnd| {
            if before.contains(hwnd) {
                return false;
            }
            let mut class_name = [0u8; 256];
            let len = GetClassNameA(*hwnd, &mut class_name);
            let is_menu_class = &class_name[..len as usize] == b"#32768";
            let style = GetWindowLongW(*hwnd, GWL_STYLE);
            let is_popup = (style as u32 & WS_POPUP.0) != 0;
            let mut pid = 0u32;
            GetWindowThreadProcessId(*hwnd, Some(&mut pid));
            let is_app_proc = host
                .process_image_path(pid)
                .is_some_and(|path| path.eq_ignore_ascii_case(app_path));
            is_app_proc && (is_menu_class || is_popup)
        }) else {
            continue;
        };
        let mut rect = RECT::default();
        if GetWindowRect(menu, &mut rect).is_err() {
            return Some(menu);
        }
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Some(menu);
        }
        let area = info.rcMonitor;
        let x = anchor
            .x
            .clamp(area.left, (area.right - width).max(area.left));
        let y = if anchor.y - height >= area.top {
            anchor.y - height
        } else {
            (anchor.y + 12).min(area.bottom - height)
        };
        let y = y.clamp(area.top, (area.bottom - height).max(area.top));
        let _ = SetWindowPos(
            menu,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            // Activating the menu HWND instead of its owner cancels TrackPopupMenu.
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
        return Some(menu);
    }
    None
}

unsafe fn wait_for_menu_close(menu: HWND, host: &dyn TrayHost) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline
        && !host.cancel_menu_wait()
        && IsWindow(Some(menu)).as_bool()
        && IsWindowVisible(menu).as_bool()
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Open a native tray menu, move its popup beside the dock icon, and retain the
/// taskbar exposure guard until the popup closes or the focus fallback ends.
pub fn show_tray_context_menu(key: &str, host: &dyn TrayHost) -> Result<(), String> {
    unsafe {
        let _com = ComApartment::enter_mta()?;
        let windows = process_windows();
        let icons = live_icons(&windows, true);
        let icon = icons
            .iter()
            .find(|icon| icon.key == key)
            .ok_or("This tray icon is no longer running.")?;
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .map_err(|error| error.to_string())?;
        if let Ok(options) = automation.cast::<IUIAutomation2>() {
            let _ = options.SetConnectionTimeout(1000);
            let _ = options.SetTransactionTimeout(2000);
        }
        let mut exposure = TrayExposure::reserve(host)?;
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let before = visible_windows();
        let request = |element: IUIAutomationElement3| -> Result<(), String> {
            Shell_NotifyIconGetRect(&icon.identifier)
                .map_err(|_| "This tray icon is no longer running.")?;
            element
                .ShowContextMenu()
                .map_err(|_| "Windows could not open this app's native tray menu.".to_string())
        };
        let direct = if icon.promoted {
            find_promoted_icon(&automation, icon, host)
        } else {
            find_overflow_icon(&automation, &icons, icon, host)
        };
        // Only retry rejected requests. A second invocation can dismiss an
        // already open menu, especially when its application responds slowly.
        if direct.and_then(request).is_err() {
            exposure.expose_taskbar()?;
            let element = find_promoted_icon(&automation, icon, host).or_else(|_| {
                exposure.expose_overflow(&automation, true)?;
                find_overflow_icon(&automation, &icons, icon, host)
            })?;
            request(element)?;
        }
        if let Some(menu) = move_new_menu_to(host, &icon.path, &before, cursor) {
            wait_for_menu_close(menu, host);
        } else {
            let start = std::time::Instant::now();
            let mut app_gained_focus = false;
            let deadline = start + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline && !host.cancel_menu_wait() {
                let foreground = GetForegroundWindow();
                let mut pid = 0u32;
                GetWindowThreadProcessId(foreground, Some(&mut pid));
                let foreground_is_app = host
                    .process_image_path(pid)
                    .is_some_and(|path| path.eq_ignore_ascii_case(&icon.path));
                if foreground_is_app {
                    app_gained_focus = true;
                } else if app_gained_focus
                    || std::time::Instant::now() - start > std::time::Duration::from_millis(1500)
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if !app_gained_focus && !host.cancel_menu_wait() {
                return Err("Windows did not open a menu for this tray icon.".into());
            }
        }
        drop(exposure);
        Ok(())
    }
}

pub fn interact(key: &str, context_menu: bool, host: &dyn TrayHost) -> Result<(), String> {
    if context_menu {
        show_tray_context_menu(key, host)
    } else {
        activate_tray_icon(key, host)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn retry_revalidates_own_visible_overflow_but_preserves_user_flyouts() {
        let ours = HWND(1usize as _);
        let other = HWND(2usize as _);
        assert!(!user_opened_overflow(None, ours, false));
        assert!(!user_opened_overflow(Some(ours), ours, true));
        assert!(user_opened_overflow(None, other, true));
        assert!(user_opened_overflow(Some(ours), other, true));
    }

    #[test]
    fn native_tray_is_clamped_to_the_selected_work_area() {
        let area = RECT {
            left: -1200,
            right: 0,
            top: 0,
            bottom: 800,
        };
        assert_eq!(
            overflow_position(POINT { x: -90, y: 790 }, area, (220, 240)),
            (-220, 560)
        );
        assert_eq!(
            overflow_position(POINT { x: -1100, y: 10 }, area, (220, 240)),
            (-1100, 0)
        );
    }

    #[test]
    fn tray_worker_keeps_mta_between_operations_and_releases_it_on_exit() {
        std::thread::spawn(|| {
            let worker = ComApartment::enter_mta().unwrap();
            for _ in 0..2 {
                drop(ComApartment::enter_mta().unwrap());
                let mut mode = APTTYPE::default();
                let mut qualifier = APTTYPEQUALIFIER::default();
                unsafe { CoGetApartmentType(&mut mode, &mut qualifier) }.unwrap();
                assert_eq!(mode, APTTYPE_MTA);
            }
            drop(worker);
            // A leaked nested S_FALSE initialization would prevent switching to STA.
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
                CoUninitialize();
            }
        })
        .join()
        .unwrap();
    }

    use super::*;

    #[test]
    fn accepts_braced_guid_and_rejects_bad_identity() {
        assert!(parse_guid("{699E423D-73DA-42BA-B94E-881FF8672467}").is_some());
        assert!(parse_guid("not-an-icon").is_none());
    }

    #[test]
    fn grouping_is_case_insensitive_sorted_and_resolves_name_once_per_app() {
        let windows = vec![
            (20, "C:\\Apps\\z.exe".into()),
            (10, "c:\\apps\\A.exe".into()),
            (11, "C:\\Apps\\a.EXE".into()),
            (50, "C:\\Windows\\explorer.exe".into()),
        ];
        let icons = vec![
            IconCandidate {
                key: "z-id".into(),
                path: "C:\\Apps\\z.exe".into(),
                identifier: NOTIFYICONIDENTIFIER::default(),
                promoted: false,
            },
            IconCandidate {
                key: "a-id1".into(),
                path: "C:\\Apps\\A.exe".into(),
                identifier: NOTIFYICONIDENTIFIER::default(),
                promoted: false,
            },
            IconCandidate {
                key: "a-id2".into(),
                path: "c:\\apps\\a.exe".into(),
                identifier: NOTIFYICONIDENTIFIER::default(),
                promoted: false,
            },
            IconCandidate {
                key: "explorer-id".into(),
                path: "C:\\Windows\\EXPLORER.EXE".into(),
                identifier: NOTIFYICONIDENTIFIER::default(),
                promoted: false,
            },
        ];
        let mut resolved = Vec::new();
        let apps = group_icons(&windows, icons, |path| {
            resolved.push(path.to_string());
            format!("name:{path}")
        });

        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].path, "C:\\Apps\\A.exe");
        assert_eq!(apps[0].name, "name:C:\\Apps\\A.exe");
        assert_eq!(apps[0].tray_ids, ["a-id1", "a-id2"]);
        assert_eq!(apps[0].window_handles, [10, 11]);
        assert_eq!(apps[1].path, "C:\\Apps\\z.exe");
        assert_eq!(apps[1].tray_ids, ["z-id"]);
        assert_eq!(resolved, ["C:\\Apps\\z.exe", "C:\\Apps\\A.exe"]);
    }
}
