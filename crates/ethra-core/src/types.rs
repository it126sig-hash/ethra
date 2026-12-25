use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

/// Raw RGBA image data ready to upload to a UI texture without Base64 encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImageData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// An item available to the media session selector.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MediaSessionItem {
    pub id: String,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub is_selected: bool,
}

/// Logical/physical rectangle in screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Information about an application shown in the dock.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct AppInfo {
    pub name: String,
    pub path: String,
    pub icon: Option<String>,
    pub is_running: bool,
    pub hwnd: Option<isize>,
    pub executable: Option<String>,
    pub all_hwnds: Option<Vec<(isize, String)>>, // (hwnd, title)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

/// Information about a Windows virtual desktop.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VirtualDesktopInfo {
    pub id: usize,
    pub name: String,
    pub is_active: bool,
    pub wallpaper: Option<String>,
}

/// Host-independent display control values shared by a host's workers and commands.
///
/// A host owns this instance and shares it with `Arc`. Relaxed atomics preserve
/// the existing cache semantics: each value is independently observable, and
/// these values do not publish or synchronize any other data.
pub struct DisplayControlState {
    current_brightness: AtomicU32,
    current_volume: AtomicU32,
    last_brightness_change_ms: AtomicI64,
}

impl Default for DisplayControlState {
    fn default() -> Self {
        Self {
            current_brightness: AtomicU32::new(50),
            current_volume: AtomicU32::new(50),
            last_brightness_change_ms: AtomicI64::new(0),
        }
    }
}

impl DisplayControlState {
    pub fn current_brightness(&self) -> u32 {
        self.current_brightness.load(Ordering::Relaxed)
    }

    pub fn set_current_brightness(&self, value: u32) {
        self.current_brightness.store(value, Ordering::Relaxed);
    }

    pub fn current_volume(&self) -> u32 {
        self.current_volume.load(Ordering::Relaxed)
    }

    pub fn set_current_volume(&self, value: u32) {
        self.current_volume.store(value, Ordering::Relaxed);
    }

    pub fn last_brightness_change_ms(&self) -> i64 {
        self.last_brightness_change_ms.load(Ordering::Relaxed)
    }

    pub fn set_last_brightness_change_ms(&self, timestamp_ms: i64) {
        self.last_brightness_change_ms
            .store(timestamp_ms, Ordering::Relaxed);
    }
}

/// Current Wi-Fi connection and radio state exposed by the shell.
#[derive(Clone, Serialize)]
pub struct WifiStatus {
    pub enabled: bool,
    pub connected: bool,
    /// The connected network's name, for the controls tile.
    pub ssid: Option<String>,
    pub ip: Option<String>,
    pub vpn: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{
        AppInfo, DisplayControlState, MediaSessionItem, ScreenRect, VirtualDesktopInfo, WifiStatus,
    };
    use std::sync::Arc;

    #[test]
    fn display_control_state_starts_with_the_legacy_defaults() {
        let state = DisplayControlState::default();

        assert_eq!(state.current_brightness(), 50);
        assert_eq!(state.current_volume(), 50);
        assert_eq!(state.last_brightness_change_ms(), 0);
    }

    #[test]
    fn display_control_state_updates_are_shared_by_cloned_arcs() {
        let state = Arc::new(DisplayControlState::default());
        let worker_state = Arc::clone(&state);

        worker_state.set_current_brightness(73);
        worker_state.set_current_volume(28);
        worker_state.set_last_brightness_change_ms(123_456);

        assert_eq!(state.current_brightness(), 73);
        assert_eq!(state.current_volume(), 28);
        assert_eq!(state.last_brightness_change_ms(), 123_456);
    }

    #[test]
    fn display_control_state_timestamp_is_independently_updated() {
        let state = DisplayControlState::default();

        state.set_current_brightness(84);
        assert_eq!(state.last_brightness_change_ms(), 0);
        state.set_last_brightness_change_ms(987_654);
        assert_eq!(state.current_brightness(), 84);
        assert_eq!(state.last_brightness_change_ms(), 987_654);
    }

    #[test]
    fn screen_rect_preserves_the_legacy_int_rect_json_shape() {
        let rect = ScreenRect {
            x: -12,
            y: 34,
            width: 320,
            height: 48,
        };

        let json = serde_json::to_value(rect).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "x": -12,
                "y": 34,
                "width": 320,
                "height": 48
            })
        );
        assert_eq!(serde_json::from_value::<ScreenRect>(json).unwrap(), rect);
    }

    #[test]
    fn media_session_item_serializes_with_the_existing_field_shape() {
        let item = MediaSessionItem {
            id: "session-1".into(),
            app_id: "app.example".into(),
            app_name: "Example Player".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            is_playing: true,
            is_selected: false,
        };

        assert_eq!(
            serde_json::to_value(item).unwrap(),
            serde_json::json!({
                "id": "session-1",
                "app_id": "app.example",
                "app_name": "Example Player",
                "title": "Song",
                "artist": "Artist",
                "is_playing": true,
                "is_selected": false
            })
        );
    }

    #[test]
    fn wifi_status_keeps_nullable_fields_in_its_json_shape() {
        let status = WifiStatus {
            enabled: true,
            connected: false,
            ssid: None,
            ip: Some("192.168.1.20".into()),
            vpn: None,
        };

        assert_eq!(
            serde_json::to_value(status).unwrap(),
            serde_json::json!({
                "enabled": true,
                "connected": false,
                "ssid": null,
                "ip": "192.168.1.20",
                "vpn": null
            })
        );
    }

    #[test]
    fn app_info_preserves_populated_json_shape_and_round_trips() {
        let info = AppInfo {
            name: "Example".into(),
            path: "C:/Apps/example.exe".into(),
            icon: Some("icon-data".into()),
            is_running: true,
            hwnd: Some(42),
            executable: Some("example.exe".into()),
            all_hwnds: Some(vec![
                (42, "Example window".into()),
                (43, "Another window".into()),
            ]),
            profile_icon: Some("profile-icon".into()),
            profile_name: Some("Work".into()),
            profile_id: Some("profile-1".into()),
        };

        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "name": "Example",
                "path": "C:/Apps/example.exe",
                "icon": "icon-data",
                "is_running": true,
                "hwnd": 42,
                "executable": "example.exe",
                "all_hwnds": [[42, "Example window"], [43, "Another window"]],
                "profile_icon": "profile-icon",
                "profile_name": "Work",
                "profile_id": "profile-1"
            })
        );
        let decoded = serde_json::from_value::<AppInfo>(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), json);

        let desktop = VirtualDesktopInfo {
            id: 2,
            name: "Work".into(),
            is_active: true,
            wallpaper: Some("C:/wallpapers/work.jpg".into()),
        };
        let desktop_json = serde_json::to_value(&desktop).unwrap();
        assert_eq!(
            desktop_json,
            serde_json::json!({
                "id": 2,
                "name": "Work",
                "is_active": true,
                "wallpaper": "C:/wallpapers/work.jpg"
            })
        );
        let decoded_desktop =
            serde_json::from_value::<VirtualDesktopInfo>(desktop_json.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded_desktop).unwrap(), desktop_json);
    }

    #[test]
    fn absent_optional_fields_keep_the_existing_json_shapes() {
        let app_info = AppInfo {
            name: "Example".into(),
            path: "example.exe".into(),
            ..AppInfo::default()
        };
        let app_json = serde_json::to_value(&app_info).unwrap();
        assert_eq!(
            app_json,
            serde_json::json!({
                "name": "Example",
                "path": "example.exe",
                "icon": null,
                "is_running": false,
                "hwnd": null,
                "executable": null,
                "all_hwnds": null
            })
        );
        let decoded_app = serde_json::from_value::<AppInfo>(app_json.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded_app).unwrap(), app_json);

        let desktop = VirtualDesktopInfo {
            id: 3,
            name: "Desktop 3".into(),
            is_active: false,
            wallpaper: None,
        };
        let desktop_json = serde_json::to_value(&desktop).unwrap();
        assert_eq!(
            desktop_json,
            serde_json::json!({
                "id": 3,
                "name": "Desktop 3",
                "is_active": false,
                "wallpaper": null
            })
        );
        let decoded_desktop =
            serde_json::from_value::<VirtualDesktopInfo>(desktop_json.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded_desktop).unwrap(), desktop_json);
    }
}
