use crate::{dock::owns_window, types::AppInfo};
use serde::Serialize;
use std::collections::HashSet;

#[derive(Clone, Serialize)]
pub struct TrayApp {
    pub name: String,
    pub path: String,
    pub tray_ids: Vec<String>,
    pub window_handles: Vec<isize>,
}

/// Keep observation state per dock session, independent of saved pin metadata.
#[derive(Default)]
pub struct TraySession {
    observed: HashSet<String>,
}

pub struct TrayItem {
    pub app: AppInfo,
    pub tray_ids: Vec<String>,
    pub background: bool,
}

impl TraySession {
    pub fn reconcile(
        &mut self,
        windows: &[AppInfo],
        tray: &[TrayApp],
        pinned: impl Fn(&TrayApp) -> bool,
    ) -> Vec<TrayItem> {
        let mut next = HashSet::new();
        let mut items: Vec<_> = windows
            .iter()
            .cloned()
            .map(|app| TrayItem {
                app,
                tray_ids: Vec::new(),
                background: false,
            })
            .collect();
        for icon in tray {
            let key = icon.path.replace('\\', "/").to_lowercase();
            if key.is_empty() {
                continue;
            }
            let mut owners = windows.iter().enumerate().filter(|(_, app)| {
                icon.window_handles
                    .iter()
                    .any(|&hwnd| owns_window(app, hwnd))
            });
            let owner = owners.next();
            if owner.is_some() || self.observed.contains(&key) {
                next.insert(key);
            } else if !pinned(icon) {
                continue;
            }
            if let Some((index, _)) = owner {
                // A browser tray shared by multiple PWAs cannot identify any one of them.
                if owners.next().is_none() {
                    items[index].tray_ids.clone_from(&icon.tray_ids);
                }
            } else {
                items.push(TrayItem {
                    app: AppInfo {
                        name: icon.name.clone(),
                        path: icon.path.clone(),
                        is_running: true,
                        all_hwnds: Some(Vec::new()),
                        executable: icon.path.rsplit(['/', '\\']).next().map(str::to_owned),
                        ..Default::default()
                    },
                    tray_ids: icon.tray_ids.clone(),
                    background: true,
                });
            }
        }
        self.observed = next;
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tray_visibility_tracks_windows_until_real_exit() {
        let tray = [TrayApp {
            name: "Discord".into(),
            path: r"C:\Apps\Discord.exe".into(),
            tray_ids: vec!["42".into()],
            window_handles: vec![11, 12],
        }];
        let mut state = TraySession::default();
        assert!(state.reconcile(&[], &tray, |_| false).is_empty());
        let pins = state.reconcile(&[], &tray, |_| true);
        assert!(pins[0].background);
        assert!(state.observed.is_empty());
        let mut windows = [AppInfo {
            name: "Discord".into(),
            path: "com.squirrel.Discord.Discord".into(),
            hwnd: Some(99),
            is_running: true,
            ..Default::default()
        }];
        let other = state.reconcile(&windows, &tray, |_| false);
        assert_eq!(other.len(), 1);
        assert!(other[0].tray_ids.is_empty());
        assert_eq!(state.reconcile(&windows, &tray, |_| true).len(), 2);
        windows[0].hwnd = Some(11);
        let visible = state.reconcile(&windows, &tray, |_| false);
        assert_eq!(visible.len(), 1);
        assert!(!visible[0].background);
        assert_eq!(visible[0].app.path, windows[0].path);
        assert_eq!(visible[0].tray_ids, ["42"]);
        let background = state.reconcile(&[], &tray, |_| false);
        assert_eq!(background.len(), 1);
        let item = &background[0];
        assert!(item.background && item.app.is_running && item.app.hwnd.is_none());
        assert_eq!(item.app.all_hwnds, Some(Vec::new()));
        assert_eq!(item.tray_ids, ["42"]);
        assert!(state.reconcile(&[], &[], |_| false).is_empty());
        assert!(state.reconcile(&[], &tray, |_| false).is_empty());
    }

    #[test]
    fn shared_browser_tray_does_not_merge_distinct_web_apps() {
        let tray = [TrayApp {
            name: "Chrome".into(),
            path: r"C:\Apps\chrome.exe".into(),
            tray_ids: vec!["42".into()],
            window_handles: vec![11, 12],
        }];
        let windows = [11, 12].map(|id| AppInfo {
            path: format!("app-{id}"),
            all_hwnds: Some(vec![(id, "PWA".into())]),
            is_running: true,
            ..Default::default()
        });
        let items = TraySession::default().reconcile(&windows, &tray, |_| false);
        assert_eq!(items.len(), 2);
        assert!(items
            .iter()
            .all(|item| !item.background && item.tray_ids.is_empty()));
    }

    #[test]
    fn empty_tray_app_preserves_all_fields_and_array_shapes() {
        let app = TrayApp {
            name: String::new(),
            path: String::new(),
            tray_ids: Vec::new(),
            window_handles: Vec::new(),
        };

        assert_eq!(
            serde_json::to_value(app).unwrap(),
            json!({
                "name": "",
                "path": "",
                "tray_ids": [],
                "window_handles": []
            })
        );
    }

    #[test]
    fn populated_tray_app_preserves_all_fields_and_handle_numbers() {
        let app = TrayApp {
            name: "Example".into(),
            path: "C:\\Example\\example.exe".into(),
            tray_ids: vec!["icon-a".into(), "icon-b".into()],
            window_handles: vec![12, 345],
        };

        assert_eq!(
            serde_json::to_value(app).unwrap(),
            json!({
                "name": "Example",
                "path": "C:\\Example\\example.exe",
                "tray_ids": ["icon-a", "icon-b"],
                "window_handles": [12, 345]
            })
        );
    }
}
