use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AltTabWindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub app_name: String,
    pub path: String,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AltTabMode {
    All,
    SameApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AltTabSource {
    Keyboard,
    Edge,
    Search,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AltTabOpenPayload {
    pub direction: i32,
    pub mode: AltTabMode,
    pub active_hwnd: isize,
    pub pinned: bool,
    pub source: AltTabSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AltTabEvent {
    Open(AltTabOpenPayload),
    Cycle(i32),
    Confirm,
    Close,
    EdgeHover(bool),
}

#[derive(Debug, Clone)]
pub struct AltTabConfig {
    pub enabled: bool,
    pub confirm_on_release: bool,
    pub edge_trigger: bool,
    pub position: String,
    pub shadow_enabled: bool,
    pub shadow_intensity: f32,
    pub shadow_spread: i32,
}

impl Default for AltTabConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            confirm_on_release: true,
            edge_trigger: false,
            position: "right".to_string(),
            shadow_enabled: true,
            shadow_intensity: 0.5,
            shadow_spread: 0,
        }
    }
}

/// Filter windows by case-insensitive substring match against `app_name` or `title`.
pub fn filter_windows(windows: &[AltTabWindowInfo], query: &str) -> Vec<AltTabWindowInfo> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return windows.to_vec();
    }
    let q = trimmed.to_lowercase();
    windows
        .iter()
        .filter(|w| w.app_name.to_lowercase().contains(&q) || w.title.to_lowercase().contains(&q))
        .cloned()
        .collect()
}

/// Compute initial selection index when Alt+Tab opens.
/// Fast Alt+Tab starts at index 1 (previous window) if >1 windows exist; edge trigger starts at 0.
pub fn compute_initial_index(len: usize, direction: i32, zero_start: bool) -> usize {
    if len == 0 || zero_start {
        return 0;
    }
    if len > 1 {
        if direction < 0 {
            len - 1
        } else {
            1
        }
    } else {
        0
    }
}

/// Wrap index circularly by `delta` (+1 or -1).
pub fn wrap_index(current: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let cur = current as isize;
    let l = len as isize;
    (((cur + delta as isize) % l + l) % l) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_windows() -> Vec<AltTabWindowInfo> {
        vec![
            AltTabWindowInfo {
                hwnd: 1,
                title: "main.rs - Visual Studio Code".into(),
                app_name: "Code".into(),
                path: "C:\\Code.exe".into(),
                count: 1,
            },
            AltTabWindowInfo {
                hwnd: 2,
                title: "GitHub - Mozilla Firefox".into(),
                app_name: "Firefox".into(),
                path: "C:\\firefox.exe".into(),
                count: 1,
            },
            AltTabWindowInfo {
                hwnd: 3,
                title: "PowerShell".into(),
                app_name: "Windows Terminal".into(),
                path: "C:\\wt.exe".into(),
                count: 1,
            },
        ]
    }

    #[test]
    fn filter_windows_matches_app_or_title() {
        let wins = sample_windows();
        assert_eq!(filter_windows(&wins, "").len(), 3);
        let res = filter_windows(&wins, "fire");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].hwnd, 2);
        let res2 = filter_windows(&wins, "powershell");
        assert_eq!(res2.len(), 1);
        assert_eq!(res2[0].hwnd, 3);
    }

    #[test]
    fn initial_index_and_wrap_behave_correctly() {
        assert_eq!(compute_initial_index(3, 1, false), 1);
        assert_eq!(compute_initial_index(3, -1, false), 2);
        assert_eq!(compute_initial_index(3, 1, true), 0);
        assert_eq!(compute_initial_index(1, 1, false), 0);

        assert_eq!(wrap_index(0, -1, 3), 2);
        assert_eq!(wrap_index(2, 1, 3), 0);
        assert_eq!(wrap_index(0, 1, 0), 0);
    }
}
