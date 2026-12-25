//! Pure Dock identity and matching rules shared by native hosts.
//! Preserves pinned/running matching and saved item identities.

use crate::types::AppInfo;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static PINNED_APPS_LOCK: Mutex<()> = Mutex::new(());

/// Native focus and tray ownership use window handles, never display names.
pub fn owns_window(app: &AppInfo, hwnd: isize) -> bool {
    hwnd != 0
        && app.is_running
        && (app.hwnd == Some(hwnd)
            || app
                .all_hwnds
                .iter()
                .flatten()
                .any(|(handle, _)| *handle == hwnd))
}

/// The compatibility application config directory uses its `com.sehaz.bloom`
/// identifier, while preferences live in the separate `bloom` directory.
pub fn default_pinned_apps_path() -> io::Result<PathBuf> {
    std::env::var_os("APPDATA")
        .map(|dir| {
            PathBuf::from(dir)
                .join("com.sehaz.bloom")
                .join("pinned_apps.json")
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
}

fn default_pins() -> Vec<AppInfo> {
    [
        (
            "File Explorer",
            r"C:\Windows\explorer.exe",
            Some("explorer.exe"),
        ),
        ("Microsoft Edge", "msedge", Some("msedge.exe")),
        ("Notepad", "notepad.exe", Some("notepad.exe")),
        ("Settings", "bloom-settings", None),
    ]
    .into_iter()
    .map(|(name, path, executable)| AppInfo {
        name: name.into(),
        path: path.into(),
        executable: executable.map(str::to_owned),
        ..AppInfo::default()
    })
    .collect()
}

/// Read the legacy pin array. A missing file gets the legacy defaults; malformed
/// JSON is an error so a later save cannot silently erase existing user pins.
pub fn load_pinned_apps(path: &Path) -> io::Result<Vec<AppInfo>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(default_pins()),
        Err(error) => return Err(error),
    };
    serde_json::from_str(&content)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Save a complete pin array under an in-process mutex and path-specific
/// cross-process lock. The same-directory temporary file is renamed atomically.
pub fn save_pinned_apps(path: &Path, apps: &[AppInfo]) -> io::Result<()> {
    let _guard = PINNED_APPS_LOCK
        .lock()
        .map_err(|_| io::Error::other("pinned apps lock is poisoned"))?;
    let _file_guard = crate::settings::lock_settings_file(path)?;
    // Keep invalid-file refusal semantics, including when the caller
    // loaded a valid file earlier but it changed before this write.
    let _existing = load_pinned_apps(path)?;
    let content = serde_json::to_vec(apps)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    crate::settings::atomic_write_settings_bytes(path, &content)
}

const HOST_PROCESSES: [&str; 6] = [
    "msedge.exe",
    "chrome.exe",
    "brave.exe",
    "applicationframehost.exe",
    "chrome_proxy.exe",
    "msedge_proxy.exe",
];

pub fn is_browser_host(path: &str) -> bool {
    let path = path.to_lowercase();
    HOST_PROCESSES.iter().any(|host| path.contains(host))
}

/// Chrome uses both Chrome._crx_<id> and Chrome.<id> with optional profile suffixes.
pub fn chrome_web_app_id(aumid: &str) -> Option<&str> {
    let suffix = aumid
        .strip_prefix("Chrome.")
        .or_else(|| aumid.strip_prefix("Google.Chrome."))?;
    suffix.split('.').find_map(|segment| {
        let id = segment.strip_prefix("_crx_").unwrap_or(segment);
        (id.len() == 32 && id.bytes().all(|c| (b'a'..=b'p').contains(&c))).then_some(id)
    })
}

/// A stable identity for a Dock item, including the window name and profile for
/// browser-hosted apps whose windows share one executable.
pub fn app_identity(
    path: &str,
    executable: Option<&str>,
    name: Option<&str>,
    profile_id: Option<&str>,
) -> String {
    if path.is_empty() {
        return String::new();
    }
    let normalized = path.to_lowercase().replace('\\', "/");
    if !normalized.contains('/') {
        return normalized;
    }
    if normalized.ends_with("/chrome.exe") {
        // The tab title changes frequently. Installed web apps use their own AUMID above.
        return match profile_id.filter(|profile| !profile.is_empty()) {
            Some(profile) => format!("{normalized}:{}", profile.to_lowercase()),
            None => normalized,
        };
    }
    if let Some(name) = name.filter(|value| !value.is_empty() && is_browser_host(&normalized)) {
        let identity = format!("{normalized}:{}", name.to_lowercase());
        return match profile_id {
            Some(profile) if !profile.is_empty() => {
                format!("{identity}:{}", profile.to_lowercase())
            }
            _ => identity,
        };
    }
    if let Some(executable) = executable.filter(|s| !s.is_empty()) {
        return format!("{normalized}:{}", executable.to_lowercase());
    }
    normalized
}

pub fn item_key(app: &AppInfo) -> String {
    app_identity(
        &app.path,
        app.executable.as_deref(),
        Some(&app.name),
        app.profile_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .or(app.profile_name.as_deref()),
    )
}

fn file_of(path: &str) -> String {
    let file = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    file.strip_suffix(".lnk").unwrap_or(&file).to_owned()
}

fn is_identifier(path: &str) -> bool {
    !path.contains(['/', '\\'])
}

fn normalized_executable(executable: &str) -> String {
    if executable.ends_with(".exe") {
        executable.to_owned()
    } else {
        format!("{executable}.exe")
    }
}

/// Fuzzy equality for a pinned entry and a running or installed app.
/// Browser hosts deliberately require the full identity to avoid merging PWAs.
pub fn is_same_app(a: &AppInfo, b: &AppInfo) -> bool {
    if a.path.is_empty() || b.path.is_empty() {
        return false;
    }
    if item_key(a) == item_key(b) {
        return true;
    }
    if is_browser_host(&a.path) || is_browser_host(&b.path) {
        return false;
    }

    let a_id = is_identifier(&a.path);
    let b_id = is_identifier(&b.path);
    if a_id && b_id {
        return false;
    }
    if a_id != b_id {
        let file_side = if a_id { b } else { a };
        let id_lower = if a_id { &a.path } else { &b.path }.to_lowercase();
        let a_name = a.name.to_lowercase();
        let b_name = b.name.to_lowercase();
        if a_name != b_name && !a_name.contains(&b_name) && !b_name.contains(&a_name) {
            return false;
        }
        let executable = file_side
            .executable
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(str::to_lowercase)
            .unwrap_or_else(|| file_of(&file_side.path));
        let stem = executable
            .strip_suffix(".exe")
            .or_else(|| executable.strip_suffix(".lnk"))
            .unwrap_or(&executable);
        if stem.len() >= 3 && id_lower.contains(stem) {
            return true;
        }
        if ["chrome.", "msedge.", "brave."]
            .iter()
            .any(|prefix| id_lower.starts_with(prefix))
            && HOST_PROCESSES.iter().any(|host| {
                executable.contains(host.strip_suffix(".exe").unwrap_or(host))
                    || file_side
                        .path
                        .to_lowercase()
                        .contains(host.strip_suffix(".exe").unwrap_or(host))
            })
        {
            return true;
        }
        return false;
    }

    if app_identity(&a.path, None, None, None) == app_identity(&b.path, None, None, None) {
        return true;
    }
    let a_exe = a
        .executable
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_else(|| file_of(&a.path));
    let b_exe = b
        .executable
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_else(|| file_of(&b.path));
    !a_exe.is_empty()
        && !b_exe.is_empty()
        && normalized_executable(&a_exe) == normalized_executable(&b_exe)
}

/// Group raw window entries into Dock items without changing first-seen order.
/// A browser host keeps each PWA name separate and, when requested, each
/// profile separate. Each HWND appears at most once in the returned collection.
pub fn group_windows(apps: Vec<AppInfo>, separate_profiles: bool) -> Vec<AppInfo> {
    let mut groups: Vec<AppInfo> = Vec::new();
    let mut indices: HashMap<String, usize> = HashMap::new();
    let mut seen_hwnds: HashSet<isize> = HashSet::new();

    for mut app in apps {
        let profile = if separate_profiles {
            app.profile_id
                .as_deref()
                .filter(|value| !value.is_empty())
                .or(app.profile_name.as_deref())
        } else {
            None
        };
        let key = app_identity(
            &app.path,
            app.executable.as_deref(),
            Some(&app.name),
            profile,
        );

        let mut windows = app.all_hwnds.take().unwrap_or_default();
        if let Some(hwnd) = app.hwnd.filter(|hwnd| *hwnd != 0) {
            if !windows.iter().any(|(candidate, _)| *candidate == hwnd) {
                windows.insert(0, (hwnd, app.name.clone()));
            }
        }
        windows.retain(|(hwnd, _)| *hwnd != 0 && seen_hwnds.insert(*hwnd));
        if windows.is_empty() {
            continue;
        }
        for (_, title) in &mut windows {
            if title.is_empty() {
                *title = app.name.clone();
            }
        }

        if let Some(&index) = indices.get(&key) {
            let existing = &mut groups[index];
            existing
                .all_hwnds
                .get_or_insert_with(Vec::new)
                .extend(windows);
            existing.is_running |= app.is_running;
            if existing.icon.is_none() {
                existing.icon = app.icon;
            }
            if separate_profiles {
                if existing.profile_icon.is_none() {
                    existing.profile_icon = app.profile_icon;
                }
                if existing.profile_name.is_none() {
                    existing.profile_name = app.profile_name;
                }
                if existing.profile_id.is_none() {
                    existing.profile_id = app.profile_id;
                }
            }
        } else {
            app.hwnd = Some(windows[0].0);
            app.all_hwnds = Some(windows);
            if !separate_profiles {
                app.profile_icon = None;
                app.profile_name = None;
                app.profile_id = None;
            }
            indices.insert(key, groups.len());
            groups.push(app);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    struct TempPinnedFile {
        directory: PathBuf,
        path: PathBuf,
    }

    impl TempPinnedFile {
        fn new() -> Self {
            let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let directory = std::env::temp_dir().join(format!(
                "ethra-core-dock-pins-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join("pinned_apps.json");
            Self { directory, path }
        }
    }

    impl Drop for TempPinnedFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn app(name: &str, path: &str, executable: Option<&str>) -> AppInfo {
        AppInfo {
            name: name.into(),
            path: path.into(),
            executable: executable.map(str::to_owned),
            ..AppInfo::default()
        }
    }

    #[test]
    fn chrome_groups_tabs_by_profile_and_keeps_installed_apps_independent() {
        let window = |hwnd, name, path, profile: &str| AppInfo {
            hwnd: Some(hwnd),
            profile_id: Some(profile.into()),
            ..app(name, path, None)
        };
        let chrome = r"C:\Apps\chrome.exe";
        let mail = "Chrome._crx_abcdefghijklmnopabcdefghijklmnop.UserDataProfile1";
        let chat = "Chrome.ponmlkjihgfedcbaponmlkjihgfedcba";
        assert_ne!(
            chrome_web_app_id(mail).unwrap(),
            chrome_web_app_id(chat).unwrap()
        );
        assert_eq!(chrome_web_app_id("Chrome.UserDataDefault"), None);
        let groups = group_windows(
            vec![
                window(1, "Work", chrome, "Profile 1"),
                window(2, "News", chrome, "Profile 1"),
                window(3, "Work", chrome, "Profile 2"),
                window(4, "Mail", mail, "Profile 1"),
                window(5, "Chat", chat, "Profile 1"),
            ],
            true,
        );
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].all_hwnds.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn browser_pwa_identity_keeps_title_and_profile_separate() {
        let mut a = app("Mail", r"C:\Browser\msedge.exe", Some("msedge.exe"));
        let mut b = a.clone();
        b.name = "Calendar".into();
        assert_ne!(item_key(&a), item_key(&b));
        assert!(!is_same_app(&a, &b));

        b.name = a.name.clone();
        a.profile_id = Some("Profile 1".into());
        b.profile_id = Some("Profile 2".into());
        assert_ne!(item_key(&a), item_key(&b));
        assert!(!is_same_app(&a, &b));

        a.profile_id = Some(String::new());
        a.profile_name = Some("Profile 1".into());
        assert!(item_key(&a).ends_with(":profile 1"));
    }

    #[test]
    fn aumid_and_executable_match_only_when_name_and_stem_agree() {
        let id = app("Zed", "ZedIndustries.Zed", None);
        let exe = app("Zed", r"C:\Apps\Zed.exe", Some("Zed.exe"));
        assert!(is_same_app(&id, &exe));
        assert!(!is_same_app(
            &id,
            &app("Other", r"C:\Apps\Zed.exe", Some("Zed.exe"))
        ));
        assert!(!is_same_app(&id, &app("Zed", "OtherIndustries.App", None)));
    }

    #[test]
    fn shortcut_and_exe_match_without_duplicate_pin() {
        let shortcut = app("Editor", r"C:\Start\editor.lnk", Some("editor.exe"));
        let running = app("Editor", r"C:\Apps\editor.exe", Some("editor.exe"));
        assert!(is_same_app(&shortcut, &running));
        assert!(is_same_app(&running, &shortcut));
        assert!(!is_same_app(
            &shortcut,
            &app("Other", r"C:\Apps\other.exe", None)
        ));
    }

    #[test]
    fn shell_ids_and_empty_paths_do_not_match_fuzzily() {
        assert!(!is_same_app(
            &app("One", "Vendor.One", None),
            &app("One", "Vendor.Two", None)
        ));
        assert!(!is_same_app(&app("", "", None), &app("", "", None)));
        assert_eq!(app_identity("", None, None, None), "");
    }

    #[test]
    fn missing_pin_file_returns_legacy_defaults() {
        let file = TempPinnedFile::new();
        let pins = load_pinned_apps(&file.path).unwrap();
        assert_eq!(pins.len(), 4);
        assert_eq!(pins[0].name, "File Explorer");
        assert_eq!(pins[0].path, r"C:\Windows\explorer.exe");
        assert_eq!(pins[1].path, "msedge");
        assert_eq!(pins[2].path, "notepad.exe");
        assert_eq!(pins[3].path, "bloom-settings");
        assert!(!file.path.exists());
    }

    #[test]
    fn pin_round_trip_preserves_profile_and_legacy_json_shape() {
        let file = TempPinnedFile::new();
        let mut pin = app("Mail", r"C:\Browser\msedge.exe", Some("msedge.exe"));
        pin.icon = Some("data:image/png;base64,abc".into());
        pin.is_running = true;
        pin.hwnd = Some(42);
        pin.all_hwnds = Some(vec![(42, "Inbox".into())]);
        pin.profile_icon = Some("avatar".into());
        pin.profile_name = Some("Work".into());
        pin.profile_id = Some("Profile 2".into());

        save_pinned_apps(&file.path, &[pin.clone()]).unwrap();
        let loaded = load_pinned_apps(&file.path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            serde_json::to_value(&loaded[0]).unwrap(),
            serde_json::to_value(&pin).unwrap()
        );
        let disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file.path).unwrap()).unwrap();
        assert!(disk.is_array());
        assert_eq!(disk[0]["profile_id"], "Profile 2");
    }

    #[test]
    fn malformed_existing_pin_file_is_never_overwritten() {
        let file = TempPinnedFile::new();
        let malformed = b"{not an app array}";
        fs::write(&file.path, malformed).unwrap();
        let error = save_pinned_apps(&file.path, &[app("New", "new.exe", None)]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&file.path).unwrap(), malformed);
    }

    fn window(name: &str, path: &str, hwnd: isize, title: &str) -> AppInfo {
        AppInfo {
            name: name.into(),
            path: path.into(),
            executable: path.rsplit(['/', '\\']).next().map(str::to_owned),
            is_running: true,
            hwnd: Some(hwnd),
            all_hwnds: Some(vec![(hwnd, title.into())]),
            ..AppInfo::default()
        }
    }

    #[test]
    fn focus_uses_live_handles_even_when_names_and_titles_overlap() {
        let mut app = window(
            "Visual Studio Code",
            "Code.exe",
            101,
            "bloom - Visual Studio Code",
        );
        app.all_hwnds.as_mut().unwrap().push((102, "Code".into()));
        assert!(owns_window(&app, 101));
        assert!(owns_window(&app, 102));
        assert!(!owns_window(&app, 0));
        assert!(!owns_window(&app, 103));
        app.is_running = false;
        assert!(!owns_window(&app, 101));
    }

    #[test]
    fn groups_two_windows_of_one_app_and_deduplicates_hwnds() {
        let first = window("Editor", r"C:\Apps\editor.exe", 11, "First");
        let second = window("Editor", r"C:\Apps\editor.exe", 22, "Second");
        let groups = group_windows(vec![first.clone(), second, first], true);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].all_hwnds.as_ref().unwrap(),
            &vec![(11, "First".into()), (22, "Second".into())]
        );
        assert_eq!(groups[0].hwnd, Some(11));
    }

    #[test]
    fn browser_pwas_never_share_a_group() {
        let path = r"C:\Browser\msedge.exe";
        let groups = group_windows(
            vec![
                window("Mail", path, 1, "Mail"),
                window("Calendar", path, 2, "Calendar"),
            ],
            false,
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "Mail");
        assert_eq!(groups[1].name, "Calendar");
    }

    #[test]
    fn profile_toggle_splits_or_merges_same_browser_app() {
        let path = r"C:\Browser\chrome.exe";
        let mut work = window("Chat", path, 3, "Work chat");
        work.profile_id = Some("Profile 1".into());
        work.profile_icon = Some("work avatar".into());
        let mut personal = window("Chat", path, 4, "Personal chat");
        personal.profile_id = Some("Profile 2".into());
        let split = group_windows(vec![work.clone(), personal.clone()], true);
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].profile_id.as_deref(), Some("Profile 1"));
        assert_eq!(split[1].profile_id.as_deref(), Some("Profile 2"));

        let merged = group_windows(vec![work, personal], false);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].profile_id, None);
        assert_eq!(merged[0].profile_icon, None);
        assert_eq!(merged[0].all_hwnds.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn group_order_follows_first_seen_window() {
        let groups = group_windows(
            vec![
                window("Notes", r"C:\Apps\notes.exe", 5, "Notes A"),
                window("Browser", r"C:\Apps\browser.exe", 6, "Browser"),
                window("Notes", r"C:\Apps\notes.exe", 7, "Notes B"),
            ],
            true,
        );
        assert_eq!(
            groups
                .iter()
                .map(|app| app.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Notes", "Browser"]
        );
        assert_eq!(groups[0].all_hwnds.as_ref().unwrap().len(), 2);
    }
}
