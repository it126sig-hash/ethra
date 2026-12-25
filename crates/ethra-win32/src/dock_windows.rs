//! Native top-level window enumeration for the standalone Dock.
//! Returns one `AppInfo` per visible HWND; `ethra_core::dock::group_windows`
//! owns the later identity and multi-window aggregation.

use ethra_core::types::AppInfo;
use std::path::{Path, PathBuf};
use windows::core::{BOOL, GUID, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameA, GetWindow, GetWindowLongW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};

const APP_MODEL_GUID: GUID = GUID {
    data1: 0x9F4C2855,
    data2: 0x9F79,
    data3: 0x4B39,
    data4: [0xA8, 0xD0, 0xE1, 0xD4, 0x2D, 0xE1, 0xD5, 0xF3],
};

/// Enumerate Dock-eligible HWNDs in Windows Z-order. The caller runs this on a
/// worker thread, because process and shell property lookups can block.
pub fn get_dock_windows() -> Vec<AppInfo> {
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let mut apps = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(enum_dock_window),
            LPARAM(&mut apps as *mut Vec<AppInfo> as isize),
        );
        if initialized {
            CoUninitialize();
        }
    }
    apps
}

unsafe extern "system" fn enum_dock_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let apps = unsafe { &mut *(lparam.0 as *mut Vec<AppInfo>) };
    if let Some(app) = unsafe { dock_app_for_hwnd(hwnd) } {
        if !apps.iter().any(|existing| existing.hwnd == app.hwnd) {
            apps.push(app);
        }
    }
    true.into()
}

unsafe fn dock_app_for_hwnd(hwnd: HWND) -> Option<AppInfo> {
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return None;
    }
    let mut cloaked = 0u32;
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
    {
        return None;
    }

    let mut title_buf = [0u16; 512];
    let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    if title_len == 0 {
        return None;
    }
    let title = String::from_utf16_lossy(&title_buf[..title_len as usize]);
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0
        || ((ex_style & WS_EX_APPWINDOW.0) == 0 && unsafe { has_visible_owner(hwnd) })
        || matches!(
            title.as_str(),
            "Program Manager" | "Bloom" | "Bloom Dock" | "Ethra Dock" | "Ethra Notch"
        )
    {
        return None;
    }

    let mut process_id = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
    if process_id == 0 || process_id == std::process::id() {
        return None;
    }
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let mut path_buf = [0u16; 1024];
    let mut path_len = path_buf.len() as u32;
    let process_path = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
    }
    .ok()
    .map(|()| String::from_utf16_lossy(&path_buf[..path_len as usize]));
    let _ = unsafe { CloseHandle(process) };
    let process_path = process_path?;

    let mut class_buf = [0u8; 256];
    let class_len = unsafe { GetClassNameA(hwnd, &mut class_buf) };
    let class = std::str::from_utf8(&class_buf[..class_len as usize]).unwrap_or("");
    let path_lower = process_path.to_lowercase();
    let explorer_property_sheet = class == "#32770" && unsafe { dialog_has_tab_control(hwnd) };
    if should_skip_process(&path_lower, &title, class, explorer_property_sheet) {
        return None;
    }

    let exe_name = Path::new(&process_path)
        .file_name()
        .and_then(|value| value.to_str())
        .map(str::to_owned);
    let stem = Path::new(&process_path)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(&title);
    let browser = is_browser_process(&path_lower);
    let uwp_frame = class == "ApplicationFrameWindow";
    let packaged = path_lower.contains("\\windowsapps\\");
    let aumid = if browser || uwp_frame || packaged {
        unsafe { window_property(hwnd, 5) }
    } else {
        None
    };
    let pwa = browser && aumid.as_deref().is_some_and(is_browser_pwa_aumid);
    let profile_id = browser
        .then(|| browser_profile(hwnd, aumid.as_deref(), &path_lower))
        .flatten();
    let name = if pwa || uwp_frame || stem == "SystemSettings" {
        clean_title_name(&title)
    } else {
        display_name(stem)
    };
    let path =
        if (uwp_frame || packaged) && aumid.as_ref().is_some_and(|id| id.contains('!')) || pwa {
            aumid.unwrap_or(process_path)
        } else {
            process_path
        };
    let executable = if pwa { None } else { exe_name };
    let raw_hwnd = hwnd.0 as isize;
    Some(AppInfo {
        name,
        path,
        icon: None,
        is_running: true,
        hwnd: Some(raw_hwnd),
        executable,
        all_hwnds: Some(vec![(raw_hwnd, title)]),
        profile_icon: None,
        profile_name: None,
        profile_id,
    })
}

unsafe fn has_visible_owner(hwnd: HWND) -> bool {
    unsafe { GetWindow(hwnd, GW_OWNER) }
        .is_ok_and(|owner| !owner.is_invalid() && unsafe { IsWindowVisible(owner) }.as_bool())
}

unsafe fn dialog_has_tab_control(hwnd: HWND) -> bool {
    unsafe extern "system" fn child_proc(child: HWND, lparam: LPARAM) -> BOOL {
        let found = unsafe { &mut *(lparam.0 as *mut bool) };
        let mut name = [0u8; 64];
        let length = unsafe { GetClassNameA(child, &mut name) };
        if std::str::from_utf8(&name[..length as usize]).unwrap_or("") == "SysTabControl32" {
            *found = true;
            return false.into();
        }
        true.into()
    }
    let mut found = false;
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(child_proc),
            LPARAM(&mut found as *mut bool as isize),
        );
    }
    found
}

fn should_skip_process(
    path: &str,
    title: &str,
    class: &str,
    explorer_property_sheet: bool,
) -> bool {
    let explorer_window =
        class == "CabinetWClass" || class == "ExploreWClass" || explorer_property_sheet;
    (path.contains("bloom.exe") && title != "Settings")
        || path.contains("ethra-overlay.exe")
        || path.contains("conhost.exe")
        || (path.contains("explorer.exe") && !explorer_window)
        || [
            "shellexperiencehost.exe",
            "searchhost.exe",
            "startmenuexperiencehost.exe",
            "textinputhost.exe",
        ]
        .iter()
        .any(|name| path.contains(name))
        || (path.contains("applicationframehost.exe") && class != "ApplicationFrameWindow")
        || class == "Windows.UI.Core.CoreWindow"
}

fn is_browser_process(path: &str) -> bool {
    [
        "msedge.exe",
        "chrome.exe",
        "brave.exe",
        "chrome_proxy.exe",
        "msedge_proxy.exe",
    ]
    .iter()
    .any(|name| path.contains(name))
}

fn is_browser_pwa_aumid(id: &str) -> bool {
    id.contains('!')
        || id.contains("_crx_")
        || id.split('.').any(|segment| {
            segment.len() == 32 && segment.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
        })
}

fn clean_title_name(title: &str) -> String {
    let part = title.split(" - ").next().unwrap_or(title).trim();
    if let Some(rest) = part
        .strip_prefix('(')
        .and_then(|value| value.split_once(')'))
    {
        if rest
            .0
            .chars()
            .all(|c| c.is_ascii_digit() || c == '+' || c == ' ')
        {
            return rest.1.trim().to_owned();
        }
    }
    if let Some(rest) = part
        .strip_prefix('[')
        .and_then(|value| value.split_once(']'))
    {
        if rest
            .0
            .chars()
            .all(|c| c.is_ascii_digit() || c == '+' || c == ' ')
        {
            return rest.1.trim().to_owned();
        }
    }
    part.to_owned()
}

fn display_name(stem: &str) -> String {
    match stem.to_ascii_lowercase().as_str() {
        "explorer" => "File Explorer".into(),
        "msedge" => "Microsoft Edge".into(),
        "chrome" => "Google Chrome".into(),
        "brave" => "Brave".into(),
        _ => stem.to_owned(),
    }
}

unsafe fn window_property(hwnd: HWND, pid: u32) -> Option<String> {
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd) }.ok()?;
    let key = PROPERTYKEY {
        fmtid: APP_MODEL_GUID,
        pid,
    };
    let mut prop = unsafe { store.GetValue(&key) }.ok()?;
    let result = unsafe { PropVariantToStringAlloc(&prop) }.ok().map(|wide| {
        let value = String::from_utf16_lossy(unsafe { wide.as_wide() })
            .trim()
            .to_owned();
        unsafe { CoTaskMemFree(Some(wide.0 as *const _)) };
        value
    });
    let _ = unsafe { PropVariantClear(&mut prop) };
    result.filter(|value| !value.is_empty())
}

fn browser_profile(hwnd: HWND, aumid: Option<&str>, path_lower: &str) -> Option<String> {
    unsafe { window_property(hwnd, 2) }
        .as_deref()
        .and_then(profile_from_relaunch_command)
        .or_else(|| aumid.and_then(|id| profile_from_aumid(id, path_lower)))
}

pub(crate) fn chrome_identity(hwnd: HWND, path: &str) -> (Option<String>, Option<String>) {
    let aumid = unsafe { window_property(hwnd, 5) };
    let profile = browser_profile(hwnd, aumid.as_deref(), &path.to_ascii_lowercase());
    (profile, aumid.filter(|id| is_browser_pwa_aumid(id)))
}

fn profile_from_relaunch_command(command: &str) -> Option<String> {
    let (prefix, value) = command.split_once("--profile-directory=")?;
    let value = value.trim_start();
    let value = if prefix.ends_with('"') {
        value.split_once('"')?.0
    } else if let Some(quoted) = value.strip_prefix('"') {
        quoted.split_once('"')?.0
    } else {
        value.split_whitespace().next()?
    };
    (!value.is_empty() && !value.contains(['/', '\\', ':']) && !matches!(value, "." | ".."))
        .then(|| value.to_owned())
}

fn profile_from_aumid(aumid: &str, process_path: &str) -> Option<String> {
    let (brand, relative) = if process_path.contains("msedge.exe") {
        ("MSEdge", r"Microsoft\Edge\User Data")
    } else if process_path.contains("chrome.exe") {
        ("Chrome", r"Google\Chrome\User Data")
    } else if process_path.contains("brave.exe") {
        ("Brave", r"BraveSoftware\Brave-Browser\User Data")
    } else {
        return None;
    };
    if aumid.eq_ignore_ascii_case(brand)
        || (brand == "Chrome" && aumid.eq_ignore_ascii_case("Google.Chrome"))
    {
        return Some("Default".into());
    }
    let suffix = aumid.strip_prefix(&format!("{brand}.")).or_else(|| {
        (brand == "Chrome")
            .then(|| aumid.strip_prefix("Google.Chrome."))
            .flatten()
    })?;
    let suffix = suffix.rsplit('.').next()?;
    let data = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(relative);
    let entries = std::fs::read_dir(data).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().ok()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let sanitized: String = format!("UserData{name}")
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect();
        if sanitized.eq_ignore_ascii_case(suffix) {
            return Some(name);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_browser_pwa_ids_without_marking_browser_ids() {
        assert!(is_browser_pwa_aumid(
            "Chrome.abcdefghijklmnopabcdefghijklmnop.UserDataProfile2"
        ));
        assert!(is_browser_pwa_aumid("Chrome._crx_shortid"));
        assert!(is_browser_pwa_aumid("Package_abc!App"));
        assert!(is_browser_pwa_aumid(
            "MSEdge.abcdefghijklmnopabcdefghijklmnop"
        ));
        assert!(!is_browser_pwa_aumid("MSEdge"));
        assert!(!is_browser_pwa_aumid("Google.Chrome"));
    }

    #[test]
    fn parses_relaunch_profile_and_aumid_default() {
        assert_eq!(
            profile_from_relaunch_command(
                r#"chrome.exe "--profile-directory=Profile 12" --new-window"#
            ),
            Some("Profile 12".into())
        );
        assert_eq!(
            profile_from_relaunch_command("chrome.exe --profile-directory=.."),
            None
        );
        assert_eq!(
            profile_from_relaunch_command(r#"chrome.exe --profile-directory="Profile 2""#),
            Some("Profile 2".into())
        );
        assert_eq!(
            profile_from_relaunch_command("chrome.exe --profile-directory=Default"),
            Some("Default".into())
        );
        assert_eq!(
            profile_from_aumid("MSEdge", "c:\\edge\\msedge.exe"),
            Some("Default".into())
        );
    }

    #[test]
    fn filters_shell_hosts_and_keeps_explorer_folder_windows() {
        assert!(should_skip_process(
            r"c:\windows\explorer.exe",
            "Explorer",
            "Progman",
            false
        ));
        assert!(!should_skip_process(
            r"c:\windows\explorer.exe",
            "Downloads",
            "CabinetWClass",
            false
        ));
        assert!(should_skip_process(
            r"c:\windows\explorer.exe",
            "Properties",
            "#32770",
            false
        ));
        assert!(!should_skip_process(
            r"c:\windows\explorer.exe",
            "Properties",
            "#32770",
            true
        ));
        assert!(should_skip_process(
            r"c:\windows\applicationframehost.exe",
            "App",
            "Other",
            false
        ));
        assert!(!should_skip_process(
            r"c:\windows\applicationframehost.exe",
            "App",
            "ApplicationFrameWindow",
            false
        ));
    }

    #[test]
    fn display_names_and_badges_keep_visible_app_identity() {
        assert_eq!(clean_title_name("(99+) Mail - Microsoft Edge"), "Mail");
        assert_eq!(clean_title_name("[1] Calendar - Google Chrome"), "Calendar");
        assert_eq!(display_name("msedge"), "Microsoft Edge");
    }
}
