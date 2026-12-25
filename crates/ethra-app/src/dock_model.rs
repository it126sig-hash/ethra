use ethra_core::dock::{is_same_app, item_key, owns_window};
use ethra_core::types::AppInfo;

#[derive(Clone)]
pub struct DockItem {
    pub app: AppInfo,
    pub pinned: bool,
    pub focused: bool,
}

fn matches_pin(pin: &AppInfo, running: &AppInfo) -> bool {
    if is_same_app(pin, running) {
        return true;
    }
    // The legacy Edge default pin is an executable identifier while enumerated
    // browser windows have full paths. Only match a plain browser host, never a PWA.
    pin.path.eq_ignore_ascii_case("msedge")
        && pin.profile_id.is_none()
        && running
            .executable
            .as_deref()
            .is_some_and(|exe| exe.eq_ignore_ascii_case("msedge.exe"))
        && running.name.eq_ignore_ascii_case("Microsoft Edge")
}

pub fn combine_apps(pins: &[AppInfo], running: &[AppInfo], foreground: isize) -> Vec<DockItem> {
    let mut used = vec![false; running.len()];
    let mut items = Vec::with_capacity(pins.len() + running.len());
    for pin in pins {
        let mut app = pin.clone();
        let mut focused = false;
        if let Some((index, active)) = running
            .iter()
            .enumerate()
            .find(|(index, active)| !used[*index] && matches_pin(pin, active))
        {
            used[index] = true;
            app.is_running = true;
            app.hwnd = active.hwnd;
            app.all_hwnds = active.all_hwnds.clone();
            focused = owns_window(active, foreground);
        } else {
            app.is_running = false;
            app.hwnd = None;
            app.all_hwnds = None;
        }
        items.push(DockItem {
            app,
            pinned: true,
            focused,
        });
    }
    for (index, app) in running.iter().enumerate() {
        if !used[index] {
            items.push(DockItem {
                app: app.clone(),
                pinned: false,
                focused: owns_window(app, foreground),
            });
        }
    }
    items
}

pub fn item_signature(items: &[DockItem]) -> Vec<(String, String, bool, bool)> {
    items
        .iter()
        .map(|item| {
            (
                item_key(&item.app),
                serde_json::to_string(&item.app).unwrap_or_default(),
                item.pinned,
                item.focused,
            )
        })
        .collect()
}

/// Move within a group only. Dragging across the divider never changes pin state.
pub fn move_item<T>(
    items: &mut Vec<T>,
    source: &str,
    target: &str,
    key: impl Fn(&T) -> String,
) -> bool {
    let Some(from) = items.iter().position(|item| key(item) == source) else {
        return false;
    };
    let Some(to) = items.iter().position(|item| key(item) == target) else {
        return false;
    };
    if from == to {
        return false;
    }
    let item = items.remove(from);
    items.insert(to, item);
    true
}

/// Windows enumeration follows Z-order. Keep the session order when focus changes.
pub fn retain_order<T>(items: &mut [T], order: &[String], key: impl Fn(&T) -> &str) {
    items.sort_by_key(|item| {
        order
            .iter()
            .position(|id| id == key(item))
            .unwrap_or(usize::MAX)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, path: &str, hwnd: Option<isize>) -> AppInfo {
        AppInfo {
            name: name.into(),
            path: path.into(),
            hwnd,
            is_running: hwnd.is_some(),
            ..Default::default()
        }
    }

    #[test]
    fn moving_keeps_order_after_refresh_and_ignores_missing_targets() {
        let mut order = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        assert!(move_item(&mut order, "a", "c", String::clone));
        assert_eq!(order, ["b", "c", "a"]);
        assert!(!move_item(&mut order, "a", "closed", String::clone));
        let mut refreshed = ["a", "new", "c", "b"];
        retain_order(&mut refreshed, &order, |s| *s);
        assert_eq!(refreshed, ["b", "c", "a", "new"]);
        assert!(move_item(&mut order, "a", "b", String::clone));
        assert_eq!(order, ["a", "b", "c"]);
    }

    #[test]
    fn pins_keep_order_and_attach_windows() {
        let pins = [
            app("Notepad", "notepad.exe", None),
            app("Calculator", "calc.exe", None),
        ];
        let running = [
            app("Calculator", "C:\\Windows\\calc.exe", Some(12)),
            app("Other", "other.exe", Some(13)),
        ];
        let items = combine_apps(&pins, &running, 12);
        assert_eq!(
            items
                .iter()
                .map(|item| item.app.name.as_str())
                .collect::<Vec<_>>(),
            ["Notepad", "Calculator", "Other"]
        );
        assert!(!items[0].app.is_running);
        assert!(items[1].app.is_running && items[1].focused);
        assert!(!items[2].pinned);
    }

    #[test]
    fn browser_host_pin_does_not_swallow_pwa() {
        let mut edge = app(
            "Microsoft Edge",
            r"C:\\Program Files\\Edge\\msedge.exe",
            Some(10),
        );
        edge.executable = Some("msedge.exe".into());
        let pwa = app("Chat", "MSEdge.app.chat", Some(11));
        let mut pin = app("Microsoft Edge", "msedge", None);
        pin.executable = Some("msedge.exe".into());
        let items = combine_apps(&[pin], &[pwa, edge], 10);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].app.hwnd, Some(10));
        assert_eq!(items[1].app.hwnd, Some(11));
    }
}
