use serde::Serialize;

use crate::alttab::{AltTabEvent, AltTabOpenPayload};
pub use crate::types::MediaSessionItem;

/// Typed snapshot emitted when the active media session changes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MediaUpdatePayload {
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub has_media: bool,
    pub artwork: Option<Vec<String>>,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub seek_enabled: bool,
    pub position_updated_at: u64,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub available_sources: Vec<MediaSessionItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BrightnessChangePayload {
    pub brightness: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct VolumeChangePayload {
    pub volume: f32,
    pub is_muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsChangedPayload {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsExternalChangedPayload {
    pub key: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BluetoothNearbyDevicePayload {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BluetoothPairingKind {
    Confirm,
    Display,
    Provide,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BluetoothPairingRequestPayload {
    pub id: String,
    pub kind: BluetoothPairingKind,
    pub pin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowsNotificationPayload {
    pub id: String,
    pub windows_id: u32,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub timestamp: i64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateAvailablePayload {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoUpdatePhase {
    Checking,
    Downloading,
    Installing,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutoUpdateStatusPayload {
    pub status: AutoUpdatePhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WeatherCoordinatesPayload {
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WeatherRefreshPayload {
    Coordinates(WeatherCoordinatesPayload),
    Force(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShelfPosition {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShelfDragPaths {
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShelfDragText {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ShelfDragContent {
    Paths(ShelfDragPaths),
    Text(ShelfDragText),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShelfDragEnterPayload {
    #[serde(flatten)]
    pub content: ShelfDragContent,
    pub position: ShelfPosition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShelfDragDropPayload {
    #[serde(flatten)]
    pub content: ShelfDragContent,
}

/// Core typed event surface with preserved compatibility payload names.
#[derive(Debug, Clone, PartialEq)]
pub enum ShellEvent {
    MediaUpdate(MediaUpdatePayload),
    WindowsChanged,
    BrightnessChange(BrightnessChangePayload),
    VolumeChange(VolumeChangePayload),
    DockOverlap(bool),
    NotchOverlap(bool),
    SettingsChanged(SettingsChangedPayload),
    SettingsExternalChanged(SettingsExternalChangedPayload),
    WifiChanged,
    BluetoothChanged,
    VisibilityChange(bool),
    DockMaximized(bool),
    BrightnessEdgeHover(bool),
    NotchEdgeHover(bool),
    NotchPointerLeft,
    DockEdgeHover(bool),
    DockPointerLeft,
    NotchClose,
    NotchTriggerClick,
    DockOutsideClick,
    VolumeEdgeHover(bool),
    InstalledAppsUpdated,
    SystemAccentChanged(String),
    AltTabOpen(AltTabOpenPayload),
    AltTabCycle(i32),
    AltTabConfirm,
    AltTabClose,
    AltTabEdgeHover(bool),
    ShelfDragEnter(ShelfDragEnterPayload),
    ShelfDragLeave,
    ShelfDragDrop(ShelfDragDropPayload),
    BluetoothNearby(Vec<BluetoothNearbyDevicePayload>),
    BluetoothPairingRequest(BluetoothPairingRequestPayload),
    WindowsNotificationAdded(WindowsNotificationPayload),
    WindowsNotificationRemoved(u32),
    UpdateAvailable(UpdateAvailablePayload),
    AutoUpdateStatus(AutoUpdateStatusPayload),
    SplashDone,
    DockWinNumber(u8),
    WeatherRefresh(WeatherRefreshPayload),
}

impl From<AltTabEvent> for ShellEvent {
    fn from(event: AltTabEvent) -> Self {
        match event {
            AltTabEvent::Open(payload) => Self::AltTabOpen(payload),
            AltTabEvent::Cycle(direction) => Self::AltTabCycle(direction),
            AltTabEvent::Confirm => Self::AltTabConfirm,
            AltTabEvent::Close => Self::AltTabClose,
            AltTabEvent::EdgeHover(hovered) => Self::AltTabEdgeHover(hovered),
        }
    }
}

impl TryFrom<ShellEvent> for AltTabEvent {
    type Error = &'static str;

    fn try_from(event: ShellEvent) -> Result<Self, Self::Error> {
        match event {
            ShellEvent::AltTabOpen(payload) => Ok(Self::Open(payload)),
            ShellEvent::AltTabCycle(direction) => Ok(Self::Cycle(direction)),
            ShellEvent::AltTabConfirm => Ok(Self::Confirm),
            ShellEvent::AltTabClose => Ok(Self::Close),
            ShellEvent::AltTabEdgeHover(hovered) => Ok(Self::EdgeHover(hovered)),
            _ => Err("ShellEvent is not an Alt+Tab event"),
        }
    }
}

impl ShellEvent {
    /// Stable event names retained for compatibility with existing listeners.
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::MediaUpdate(_) => "media-update",
            Self::WindowsChanged => "windows-changed",
            Self::BrightnessChange(_) => "brightness-change",
            Self::VolumeChange(_) => "volume-change",
            Self::DockOverlap(_) => "dock-overlap",
            Self::NotchOverlap(_) => "notch-overlap",
            Self::SettingsChanged(_) => "settings-changed",
            Self::SettingsExternalChanged(_) => "settings-external-changed",
            Self::WifiChanged => "wifi-changed",
            Self::BluetoothChanged => "bluetooth-changed",
            Self::VisibilityChange(_) => "visibility-change",
            Self::DockMaximized(_) => "dock-maximized",
            Self::BrightnessEdgeHover(_) => "brightness-edge-hover",
            Self::NotchEdgeHover(_) => "notch-edge-hover",
            Self::NotchPointerLeft => "notch-pointer-left",
            Self::DockEdgeHover(_) => "dock-edge-hover",
            Self::DockPointerLeft => "dock-pointer-left",
            Self::NotchClose => "notch-close",
            Self::NotchTriggerClick => "notch-trigger-click",
            Self::DockOutsideClick => "dock-outside-click",
            Self::VolumeEdgeHover(_) => "volume-edge-hover",
            Self::InstalledAppsUpdated => "installed-apps-updated",
            Self::SystemAccentChanged(_) => "system-accent-changed",
            Self::AltTabOpen(_) => "alt-tab-open",
            Self::AltTabCycle(_) => "alt-tab-cycle",
            Self::AltTabConfirm => "alt-tab-confirm",
            Self::AltTabClose => "alt-tab-close",
            Self::AltTabEdgeHover(_) => "alttab-edge-hover",
            Self::ShelfDragEnter(_) => "shelf-drag-enter",
            Self::ShelfDragLeave => "shelf-drag-leave",
            Self::ShelfDragDrop(_) => "shelf-drag-drop",
            Self::BluetoothNearby(_) => "bluetooth-nearby",
            Self::BluetoothPairingRequest(_) => "bluetooth-pairing-request",
            Self::WindowsNotificationAdded(_) => "windows-notification-added",
            Self::WindowsNotificationRemoved(_) => "windows-notification-removed",
            Self::UpdateAvailable(_) => "update-available",
            Self::AutoUpdateStatus(_) => "auto-update-status",
            Self::SplashDone => "splash-done",
            Self::DockWinNumber(_) => "dock-win-number",
            Self::WeatherRefresh(_) => "weather-refresh",
        }
    }

    /// Serializes only the event payload, without wrapping it in an enum envelope.
    pub fn payload(&self) -> serde_json::Value {
        let payload = match self {
            Self::MediaUpdate(payload) => serde_json::to_value(payload),
            Self::WindowsChanged
            | Self::WifiChanged
            | Self::BluetoothChanged
            | Self::NotchPointerLeft
            | Self::DockPointerLeft
            | Self::NotchClose
            | Self::NotchTriggerClick
            | Self::DockOutsideClick
            | Self::InstalledAppsUpdated
            | Self::AltTabConfirm
            | Self::AltTabClose
            | Self::ShelfDragLeave => Ok(serde_json::Value::Null),
            Self::BrightnessChange(payload) => serde_json::to_value(payload),
            Self::VolumeChange(payload) => serde_json::to_value(payload),
            Self::DockOverlap(payload)
            | Self::NotchOverlap(payload)
            | Self::VisibilityChange(payload)
            | Self::DockMaximized(payload)
            | Self::BrightnessEdgeHover(payload)
            | Self::NotchEdgeHover(payload)
            | Self::DockEdgeHover(payload)
            | Self::VolumeEdgeHover(payload) => serde_json::to_value(payload),
            Self::SettingsChanged(payload) => serde_json::to_value(payload),
            Self::SettingsExternalChanged(payload) => serde_json::to_value(payload),
            Self::SystemAccentChanged(payload) => serde_json::to_value(payload),
            Self::AltTabOpen(payload) => serde_json::to_value(payload),
            Self::AltTabCycle(payload) => serde_json::to_value(payload),
            Self::AltTabEdgeHover(payload) => serde_json::to_value(payload),
            Self::ShelfDragEnter(payload) => serde_json::to_value(payload),
            Self::ShelfDragDrop(payload) => serde_json::to_value(payload),
            Self::BluetoothNearby(payload) => serde_json::to_value(payload),
            Self::BluetoothPairingRequest(payload) => serde_json::to_value(payload),
            Self::WindowsNotificationAdded(payload) => serde_json::to_value(payload),
            Self::WindowsNotificationRemoved(payload) => serde_json::to_value(payload),
            Self::UpdateAvailable(payload) => serde_json::to_value(payload),
            Self::AutoUpdateStatus(payload) => serde_json::to_value(payload),
            Self::SplashDone => Ok(serde_json::Value::Null),
            Self::DockWinNumber(payload) => serde_json::to_value(payload),
            Self::WeatherRefresh(payload) => serde_json::to_value(payload),
        };

        payload.expect("ShellEvent payload types are JSON serializable")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventSinkError {
    pub message: String,
}

impl EventSinkError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Adapter boundary for publishing core events into a host UI/event loop.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: ShellEvent) -> Result<(), EventSinkError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alttab::{AltTabMode, AltTabSource};

    #[test]
    fn event_names_match_existing_shell_contract() {
        let events = [
            (ShellEvent::WindowsChanged, "windows-changed"),
            (ShellEvent::DockOverlap(false), "dock-overlap"),
            (ShellEvent::NotchOverlap(true), "notch-overlap"),
            (ShellEvent::WifiChanged, "wifi-changed"),
            (ShellEvent::BluetoothChanged, "bluetooth-changed"),
            (ShellEvent::VisibilityChange(true), "visibility-change"),
            (ShellEvent::DockMaximized(false), "dock-maximized"),
            (
                ShellEvent::BrightnessEdgeHover(true),
                "brightness-edge-hover",
            ),
            (ShellEvent::NotchEdgeHover(false), "notch-edge-hover"),
            (ShellEvent::NotchPointerLeft, "notch-pointer-left"),
            (ShellEvent::DockEdgeHover(true), "dock-edge-hover"),
            (ShellEvent::DockPointerLeft, "dock-pointer-left"),
            (ShellEvent::NotchClose, "notch-close"),
            (ShellEvent::NotchTriggerClick, "notch-trigger-click"),
            (ShellEvent::DockOutsideClick, "dock-outside-click"),
            (ShellEvent::VolumeEdgeHover(false), "volume-edge-hover"),
            (ShellEvent::InstalledAppsUpdated, "installed-apps-updated"),
            (
                ShellEvent::SystemAccentChanged("#aabbcc".into()),
                "system-accent-changed",
            ),
        ];

        for (event, expected_name) in events {
            assert_eq!(event.event_name(), expected_name);
        }
    }

    #[test]
    fn interaction_event_payloads_keep_bool_unit_and_string_shapes() {
        let cases = [
            (
                ShellEvent::VisibilityChange(true),
                "visibility-change",
                serde_json::json!(true),
            ),
            (
                ShellEvent::DockMaximized(false),
                "dock-maximized",
                serde_json::json!(false),
            ),
            (
                ShellEvent::BrightnessEdgeHover(true),
                "brightness-edge-hover",
                serde_json::json!(true),
            ),
            (
                ShellEvent::NotchEdgeHover(false),
                "notch-edge-hover",
                serde_json::json!(false),
            ),
            (
                ShellEvent::NotchPointerLeft,
                "notch-pointer-left",
                serde_json::Value::Null,
            ),
            (
                ShellEvent::DockEdgeHover(true),
                "dock-edge-hover",
                serde_json::json!(true),
            ),
            (
                ShellEvent::DockPointerLeft,
                "dock-pointer-left",
                serde_json::Value::Null,
            ),
            (
                ShellEvent::NotchClose,
                "notch-close",
                serde_json::Value::Null,
            ),
            (
                ShellEvent::NotchTriggerClick,
                "notch-trigger-click",
                serde_json::Value::Null,
            ),
            (
                ShellEvent::DockOutsideClick,
                "dock-outside-click",
                serde_json::Value::Null,
            ),
            (
                ShellEvent::VolumeEdgeHover(false),
                "volume-edge-hover",
                serde_json::json!(false),
            ),
            (
                ShellEvent::InstalledAppsUpdated,
                "installed-apps-updated",
                serde_json::Value::Null,
            ),
            (
                ShellEvent::SystemAccentChanged("#aabbcc".into()),
                "system-accent-changed",
                serde_json::json!("#aabbcc"),
            ),
        ];

        for (event, expected_name, expected_payload) in cases {
            assert_eq!(event.event_name(), expected_name);
            assert_eq!(event.payload(), expected_payload);
        }
    }

    #[test]
    fn event_payloads_serialize_as_typed_fields() {
        let event = ShellEvent::SettingsExternalChanged(SettingsExternalChangedPayload {
            key: "bloom-theme-mode".into(),
            value: None,
        });
        assert_eq!(event.event_name(), "settings-external-changed");
        assert_eq!(
            event.payload(),
            serde_json::json!({"key": "bloom-theme-mode", "value": null})
        );
    }

    #[test]
    fn core_event_payloads_match_compatibility_shapes() {
        let brightness = ShellEvent::BrightnessChange(BrightnessChangePayload { brightness: 70 });
        assert_eq!(brightness.event_name(), "brightness-change");
        assert_eq!(brightness.payload(), serde_json::json!({"brightness": 70}));

        let volume = ShellEvent::VolumeChange(VolumeChangePayload {
            volume: 0.5,
            is_muted: false,
        });
        assert_eq!(volume.event_name(), "volume-change");
        assert_eq!(
            volume.payload(),
            serde_json::json!({"volume": 0.5, "is_muted": false})
        );

        let setting = ShellEvent::SettingsChanged(SettingsChangedPayload {
            key: "bloom-theme-mode".into(),
            value: "dark".into(),
        });
        assert_eq!(setting.event_name(), "settings-changed");
        assert_eq!(
            setting.payload(),
            serde_json::json!({"key": "bloom-theme-mode", "value": "dark"})
        );

        let media = ShellEvent::MediaUpdate(MediaUpdatePayload {
            title: "Track".into(),
            artist: "Artist".into(),
            is_playing: true,
            has_media: true,
            artwork: None,
            position_ms: 10,
            duration_ms: 100,
            seek_enabled: true,
            position_updated_at: 20,
            source_id: None,
            source_name: None,
            available_sources: Vec::new(),
        });
        assert_eq!(media.event_name(), "media-update");
        assert_eq!(media.payload()["title"], "Track");
        assert_eq!(media.payload()["artist"], "Artist");
        assert_eq!(media.payload()["available_sources"], serde_json::json!([]));

        for event in [
            ShellEvent::WindowsChanged,
            ShellEvent::WifiChanged,
            ShellEvent::BluetoothChanged,
        ] {
            assert_eq!(event.payload(), serde_json::Value::Null);
        }
    }

    #[test]
    fn alt_tab_events_match_compatibility_names_and_payloads() {
        let open = ShellEvent::AltTabOpen(AltTabOpenPayload {
            direction: -1,
            mode: AltTabMode::SameApp,
            active_hwnd: 42,
            pinned: true,
            source: AltTabSource::Edge,
        });
        assert_eq!(open.event_name(), "alt-tab-open");
        assert_eq!(
            open.payload(),
            serde_json::json!({
                "direction": -1,
                "mode": "same_app",
                "active_hwnd": 42,
                "pinned": true,
                "source": "edge"
            })
        );

        let cycle = ShellEvent::AltTabCycle(-1);
        assert_eq!(cycle.event_name(), "alt-tab-cycle");
        assert_eq!(cycle.payload(), serde_json::json!(-1));

        let edge_hover = ShellEvent::AltTabEdgeHover(true);
        assert_eq!(edge_hover.event_name(), "alttab-edge-hover");
        assert_eq!(edge_hover.payload(), serde_json::json!(true));

        for (event, expected_name) in [
            (ShellEvent::AltTabConfirm, "alt-tab-confirm"),
            (ShellEvent::AltTabClose, "alt-tab-close"),
        ] {
            assert_eq!(event.event_name(), expected_name);
            assert_eq!(event.payload(), serde_json::Value::Null);
        }
    }

    #[test]
    fn alt_tab_event_conversions_preserve_all_typed_variants_and_wire_shapes() {
        let legacy_events = [
            AltTabEvent::Open(AltTabOpenPayload {
                direction: -1,
                mode: AltTabMode::SameApp,
                active_hwnd: 42,
                pinned: true,
                source: AltTabSource::Edge,
            }),
            AltTabEvent::Cycle(1),
            AltTabEvent::Confirm,
            AltTabEvent::Close,
            AltTabEvent::EdgeHover(false),
        ];
        let expected = [
            (
                "alt-tab-open",
                serde_json::json!({
                    "direction": -1,
                    "mode": "same_app",
                    "active_hwnd": 42,
                    "pinned": true,
                    "source": "edge"
                }),
            ),
            ("alt-tab-cycle", serde_json::json!(1)),
            ("alt-tab-confirm", serde_json::Value::Null),
            ("alt-tab-close", serde_json::Value::Null),
            ("alttab-edge-hover", serde_json::json!(false)),
        ];

        for (legacy, (expected_name, expected_payload)) in legacy_events.into_iter().zip(expected) {
            let canonical = ShellEvent::from(legacy.clone());
            assert_eq!(canonical.event_name(), expected_name);
            assert_eq!(canonical.payload(), expected_payload);
            assert_eq!(AltTabEvent::try_from(canonical).unwrap(), legacy);
        }

        assert!(AltTabEvent::try_from(ShellEvent::SplashDone).is_err());
    }

    #[test]
    fn shelf_events_preserve_file_and_text_payload_shapes() {
        let position = ShelfPosition { x: 12, y: 34 };
        let file_enter = ShellEvent::ShelfDragEnter(ShelfDragEnterPayload {
            content: ShelfDragContent::Paths(ShelfDragPaths {
                paths: vec!["C:\\file.txt".into()],
            }),
            position: position.clone(),
        });
        assert_eq!(file_enter.event_name(), "shelf-drag-enter");
        assert_eq!(
            file_enter.payload(),
            serde_json::json!({
                "paths": ["C:\\file.txt"],
                "position": { "x": 12, "y": 34 }
            })
        );

        let text_enter = ShellEvent::ShelfDragEnter(ShelfDragEnterPayload {
            content: ShelfDragContent::Text(ShelfDragText {
                text: "selected text".into(),
            }),
            position,
        });
        assert_eq!(text_enter.event_name(), "shelf-drag-enter");
        assert_eq!(
            text_enter.payload(),
            serde_json::json!({
                "text": "selected text",
                "position": { "x": 12, "y": 34 }
            })
        );

        let file_drop = ShellEvent::ShelfDragDrop(ShelfDragDropPayload {
            content: ShelfDragContent::Paths(ShelfDragPaths {
                paths: vec!["C:\\file.txt".into()],
            }),
        });
        assert_eq!(file_drop.event_name(), "shelf-drag-drop");
        assert_eq!(
            file_drop.payload(),
            serde_json::json!({ "paths": ["C:\\file.txt"] })
        );

        let text_drop = ShellEvent::ShelfDragDrop(ShelfDragDropPayload {
            content: ShelfDragContent::Text(ShelfDragText {
                text: "selected text".into(),
            }),
        });
        assert_eq!(text_drop.event_name(), "shelf-drag-drop");
        assert_eq!(
            text_drop.payload(),
            serde_json::json!({ "text": "selected text" })
        );

        let leave = ShellEvent::ShelfDragLeave;
        assert_eq!(leave.event_name(), "shelf-drag-leave");
        assert_eq!(leave.payload(), serde_json::Value::Null);
    }

    #[test]
    fn bluetooth_event_payloads_match_existing_shapes() {
        let nearby = ShellEvent::BluetoothNearby(vec![BluetoothNearbyDevicePayload {
            id: "device-id".into(),
            name: "Headphones".into(),
            kind: "headphones".into(),
        }]);
        assert_eq!(nearby.event_name(), "bluetooth-nearby");
        assert_eq!(
            nearby.payload(),
            serde_json::json!([{"id":"device-id","name":"Headphones","kind":"headphones"}])
        );

        let pairing = ShellEvent::BluetoothPairingRequest(BluetoothPairingRequestPayload {
            id: "pair-id".into(),
            kind: BluetoothPairingKind::Confirm,
            pin: None,
        });
        assert_eq!(pairing.event_name(), "bluetooth-pairing-request");
        assert_eq!(
            pairing.payload(),
            serde_json::json!({"id":"pair-id","kind":"confirm","pin":null})
        );
    }

    #[test]
    fn windows_notification_payloads_match_existing_shapes() {
        let added = ShellEvent::WindowsNotificationAdded(WindowsNotificationPayload {
            id: "app:7:123".into(),
            windows_id: 7,
            app_id: "sample.app".into(),
            app_name: "Sample".into(),
            title: "Title".into(),
            body: "Body".into(),
            timestamp: 123,
            active: true,
        });
        assert_eq!(added.event_name(), "windows-notification-added");
        assert_eq!(
            added.payload(),
            serde_json::json!({
                "id":"app:7:123",
                "windows_id":7,
                "app_id":"sample.app",
                "app_name":"Sample",
                "title":"Title",
                "body":"Body",
                "timestamp":123,
                "active":true
            })
        );

        let removed = ShellEvent::WindowsNotificationRemoved(7);
        assert_eq!(removed.event_name(), "windows-notification-removed");
        assert_eq!(removed.payload(), serde_json::json!(7));
    }

    #[test]
    fn update_payloads_omit_absent_optionals_and_keep_known_statuses() {
        let no_update = ShellEvent::UpdateAvailable(UpdateAvailablePayload {
            available: false,
            version: None,
            date: None,
            body: None,
        });
        assert_eq!(no_update.event_name(), "update-available");
        assert_eq!(no_update.payload(), serde_json::json!({"available":false}));

        let update = ShellEvent::UpdateAvailable(UpdateAvailablePayload {
            available: true,
            version: Some("1.2.3".into()),
            date: Some("2026-12-13T00:00:00Z".into()),
            body: Some("Release notes".into()),
        });
        assert_eq!(update.event_name(), "update-available");
        assert_eq!(
            update.payload(),
            serde_json::json!({
                "available":true,
                "version":"1.2.3",
                "date":"2026-12-13T00:00:00Z",
                "body":"Release notes"
            })
        );

        let status_cases = [
            (AutoUpdatePhase::Checking, None, "checking", None),
            (AutoUpdatePhase::Downloading, Some(0), "downloading", Some(0)),
            (AutoUpdatePhase::Downloading, Some(67), "downloading", Some(67)),
            (AutoUpdatePhase::Installing, None, "installing", None),
            (AutoUpdatePhase::Done, None, "done", None),
        ];
        for (status, progress, expected_status, expected_progress) in status_cases {
            let event = ShellEvent::AutoUpdateStatus(AutoUpdateStatusPayload { status, progress });
            assert_eq!(event.event_name(), "auto-update-status");
            let mut expected = serde_json::json!({"status": expected_status});
            if let Some(progress) = expected_progress {
                expected["progress"] = serde_json::json!(progress);
            }
            assert_eq!(event.payload(), expected);
        }
    }

    #[test]
    fn splash_and_dock_shortcut_events_preserve_raw_payloads() {
        let splash = ShellEvent::SplashDone;
        assert_eq!(splash.event_name(), "splash-done");
        assert_eq!(splash.payload(), serde_json::Value::Null);

        let dock_number = ShellEvent::DockWinNumber(7);
        assert_eq!(dock_number.event_name(), "dock-win-number");
        assert_eq!(dock_number.payload(), serde_json::json!(7));
    }

    #[test]
    fn weather_refresh_supports_coordinate_and_force_payloads() {
        let coordinates = ShellEvent::WeatherRefresh(WeatherRefreshPayload::Coordinates(
            WeatherCoordinatesPayload {
                lat: 28.6139,
                lon: 77.209,
            },
        ));
        assert_eq!(coordinates.event_name(), "weather-refresh");
        assert_eq!(
            coordinates.payload(),
            serde_json::json!({ "lat": 28.6139, "lon": 77.209 })
        );

        let force = ShellEvent::WeatherRefresh(WeatherRefreshPayload::Force(true));
        assert_eq!(force.event_name(), "weather-refresh");
        assert_eq!(force.payload(), serde_json::json!(true));
    }
}
