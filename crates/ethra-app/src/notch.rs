use crate::event_sink::SlintEventSink;
use crate::{
    ControlBtEntry, ControlWifiEntry, EthraTheme, MediaSourceEntry, NotchWindow, NotificationEntry,
    ShelfEntry, TodoEntry,
};
use ethra_core::events::{EventSink, EventSinkError, ShellEvent, WindowsNotificationPayload};
use ethra_core::settings::{RawSettings, load_default_raw_settings, update_default_raw_settings};
use ethra_core::types::{MediaSessionItem, RgbaImageData, ScreenRect};
use ethra_core::wifi::WifiNetwork;
use ethra_win32::appbar::NotchAppBar;
use ethra_win32::audio::LoopbackAudioCapture;
use ethra_win32::bluetooth::{BluetoothService, BtDevice};
use ethra_win32::media::{MediaSessionClient, MediaSnapshot};
use ethra_win32::notifications::{
    NotificationAccessStatus, WindowsNotificationService, open_action_center,
    open_notification_settings,
};
use ethra_win32::radio::{get_radio_state_sync, set_radio_state_sync};
use ethra_win32::system_metrics::{CpuSampler, read_battery_status, read_ram_usage_percent};
use ethra_win32::wifi::{
    WifiNotificationWatcher, connected_ssid, disconnect as disconnect_wifi,
    list_networks as list_wifi_networks, scan as scan_wifi_networks,
};
use ethra_win32::window::{
    apply_overlay_styles, exclude_from_shell_switchers, get_target_monitor_rect, hwnd_from_handle,
    re_assert_topmost,
};
use serde_json::{Value, json};
use slint::winit_030::WinitWindowAccessor;
use slint::{
    ComponentHandle, Image, Model, ModelRc, PhysicalPosition, Rgba8Pixel, SharedPixelBuffer, Timer,
    TimerMode, VecModel,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::BOOL;
use windows::Devices::Radios::RadioKind;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromWindow};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, SWP_NOACTIVATE, SWP_NOZORDER,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

#[path = "notch_levels.rs"]
mod notch_levels;
#[path = "notch_preview.rs"]
mod notch_preview;
#[path = "notch_power.rs"]
mod notch_power;

#[derive(Clone, Default)]
struct NotificationUiState {
    preview: Option<notch_preview::Preview>,
    notifications: Vec<WindowsNotificationPayload>,
    unread_ids: HashSet<String>,
    seen_ids: HashSet<String>,
    initialized: bool,
    access_status: String,
}

fn parse_notification(value: &Value) -> Option<WindowsNotificationPayload> {
    Some(WindowsNotificationPayload {
        id: value.get("id")?.as_str()?.to_owned(),
        windows_id: u32::try_from(value.get("windows_id")?.as_u64()?).ok()?,
        app_id: value.get("app_id")?.as_str()?.to_owned(),
        app_name: value.get("app_name")?.as_str()?.to_owned(),
        title: value.get("title")?.as_str()?.to_owned(),
        body: value.get("body")?.as_str()?.to_owned(),
        timestamp: value.get("timestamp")?.as_i64()?,
        active: value.get("active")?.as_bool()?,
    })
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn format_relative_timestamp(timestamp_ms: i64, now_ms: i64) -> String {
    if timestamp_ms <= 0 || now_ms <= 0 {
        return String::new();
    }
    let diff_secs = now_ms.saturating_sub(timestamp_ms).max(0) / 1000;
    if diff_secs < 60 {
        "Just now".to_owned()
    } else if diff_secs < 3600 {
        format!("{}m ago", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{}h ago", diff_secs / 3600)
    } else {
        format!("{}d ago", diff_secs / 86_400)
    }
}

fn render_notifications(window: &NotchWindow, state: &NotificationUiState) {
    let now_ms = current_unix_ms();
    let single_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let entries = state
        .notifications
        .iter()
        .map(|notification| NotificationEntry {
            id: notification.id.clone().into(),
            windows_id: notification.windows_id as i32,
            app_id: notification.app_id.clone().into(),
            app_name: single_line(&notification.app_name).into(),
            title: single_line(&notification.title).into(),
            body: notification.body.clone().into(),
            timestamp: format_relative_timestamp(notification.timestamp, now_ms).into(),
        })
        .collect::<Vec<_>>();
    window.set_notification_items(ModelRc::from(Rc::new(VecModel::from(entries))));
    window.set_notification_access_status(state.access_status.clone().into());
    window.set_notification_unread_count(state.unread_ids.len() as i32);
}

fn remove_notification_from_state(state: &mut NotificationUiState, windows_id: u32) {
    let removed: Vec<String> = state
        .notifications
        .iter()
        .filter(|item| item.windows_id == windows_id)
        .map(|item| item.id.clone())
        .collect();
    state
        .notifications
        .retain(|item| item.windows_id != windows_id);
    state.reconcile_preview(Instant::now());
    for id in removed {
        state.unread_ids.remove(&id);
    }
}

fn upsert_notification(
    state: &mut NotificationUiState,
    notification: WindowsNotificationPayload,
    unread: bool,
) {
    let mut items = std::mem::take(&mut state.notifications);
    items.retain(|item| item.id != notification.id);
    items.insert(0, notification);
    state.accept_notifications(items, unread, Instant::now());
}

enum NotificationCommand {
    Refresh,
    Clear,
    Remove(u32),
    Open(String),
    Stop,
}

struct NotificationSnapshot {
    access_status: String,
    notifications: Option<Vec<WindowsNotificationPayload>>,
    error: Option<String>,
}

fn publish_notification_snapshot(
    weak_window: &slint::Weak<NotchWindow>,
    state: &Arc<Mutex<NotificationUiState>>,
    snapshot: NotificationSnapshot,
) {
    let weak_window = weak_window.clone();
    let state = Arc::clone(state);
    let _ = slint::invoke_from_event_loop(move || {
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.access_status = snapshot
            .error
            .map(|error| format!("error: {error}"))
            .unwrap_or(snapshot.access_status);
        let window_opt = weak_window.upgrade();
        let is_visible = window_opt
            .as_ref()
            .is_some_and(|window| window.get_expanded() && window.get_selected_tab() == 0);
        if let Some(notifications) = snapshot.notifications {
            state.accept_notifications(notifications, !is_visible, Instant::now());
        }
        if let Some(window) = window_opt {
            render_notifications(&window, &state);
        }
    });
}

fn spawn_notification_worker(
    commands: Receiver<NotificationCommand>,
    service: Arc<WindowsNotificationService>,
    state: Arc<Mutex<NotificationUiState>>,
    weak_window: slint::Weak<NotchWindow>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
            eprintln!("Could not initialize notification worker COM apartment: {error}");
            return;
        }

        let refresh = || {
            let access_status = service
                .access_status()
                .map(|status| status.as_str().to_owned());
            let (access_status, notifications, error) = match access_status {
                Ok(status) if status == "allowed" => match service.list_toast_notifications() {
                    Ok(notifications) => (status, Some(notifications), None),
                    Err(error) => (status, None, Some(error)),
                },
                Ok(status) => (status, Some(Vec::new()), None),
                Err(error) => ("unavailable".to_owned(), None, Some(error)),
            };
            publish_notification_snapshot(
                &weak_window,
                &state,
                NotificationSnapshot {
                    access_status,
                    notifications,
                    error,
                },
            );
        };
        refresh();

        loop {
            match commands.recv_timeout(Duration::from_secs(3)) {
                Ok(NotificationCommand::Refresh) | Err(RecvTimeoutError::Timeout) => refresh(),
                Ok(NotificationCommand::Clear) => {
                    if let Err(error) = service.clear_notifications() {
                        eprintln!("Could not clear notifications: {error}");
                    }
                }
                Ok(NotificationCommand::Remove(windows_id)) => {
                    if let Err(error) = service.remove_notification(windows_id) {
                        eprintln!("Could not remove notification: {error}");
                    }
                }
                Ok(NotificationCommand::Open(app_id)) => {
                    if let Err(error) = service.open_notification_app(&app_id) {
                        eprintln!("Could not open notification app: {error}");
                    }
                }
                Ok(NotificationCommand::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        unsafe { CoUninitialize() };
    })
}

fn temporarily_allow_activation(hwnd: HWND) -> Option<isize> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let no_activate = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & no_activate) != 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !no_activate);
        }
        let _ = SetForegroundWindow(hwnd);
        Some(ex_style)
    }
}

fn restore_window_ex_style(hwnd: HWND, ex_style: isize) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
    }
}

fn trigger_notification_access_request(
    window: &NotchWindow,
    service: &Arc<WindowsNotificationService>,
    state: &Arc<Mutex<NotificationUiState>>,
    commands: &SyncSender<NotificationCommand>,
) {
    let weak = window.as_weak();
    let hwnd_and_style = hwnd_from_handle(&window.window().window_handle())
        .and_then(|hwnd| temporarily_allow_activation(hwnd).map(|style| (hwnd, style)));
    match service.begin_access_request() {
        Ok(request) => {
            let service = Arc::clone(service);
            let state = Arc::clone(state);
            let commands = commands.clone();
            let _ = slint::spawn_local(async move {
                let status = service.complete_access_request(request).await;
                if let Some((hwnd, style)) = hwnd_and_style {
                    restore_window_ex_style(hwnd, style);
                }
                let mut current = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let should_open_settings = match &status {
                    Ok(NotificationAccessStatus::Allowed) => false,
                    Ok(NotificationAccessStatus::Denied | NotificationAccessStatus::NotRequested)
                    | Err(_) => true,
                };
                current.access_status = match status {
                    Ok(status) => status.as_str().to_owned(),
                    Err(error) => format!("error: {error}"),
                };
                let granted = current.access_status == "allowed";
                if let Some(window) = weak.upgrade() {
                    render_notifications(&window, &current);
                }
                drop(current);
                if granted {
                    let _ = commands.try_send(NotificationCommand::Refresh);
                } else if should_open_settings {
                    if let Err(error) = open_notification_settings() {
                        eprintln!("Could not open Windows notification settings: {error}");
                    }
                }
            });
        }
        Err(error) => {
            if let Some((hwnd, style)) = hwnd_and_style {
                restore_window_ex_style(hwnd, style);
            }
            let mut current = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            current.access_status = format!("error: {error}");
            if let Some(window) = weak.upgrade() {
                render_notifications(&window, &current);
            }
            drop(current);
            if let Err(open_error) = open_notification_settings() {
                eprintln!("Could not open Windows notification settings: {open_error}");
            }
        }
    }
}

const SHELF_PERSIST_KEY: &str = "bloom-shelf-persist";
const SHELF_ITEMS_JSON_KEY: &str = "bloom-notch-shelf-items";
const SHELF_MAX_ITEMS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShelfItem {
    id: String,
    kind: String,
    name: String,
    path: Option<String>,
    text: Option<String>,
    timestamp: i64,
}

#[derive(Default)]
struct ShelfUiState {
    items: Vec<ShelfItem>,
    previews: HashMap<String, ethra_win32::shelf_preview::ShelfPreviewData>,
    selected_ids: HashSet<String>,
    persist: bool,
    status: String,
    drag_hovering: bool,
}

struct AtomicBoolResetGuard(Arc<AtomicBool>);

impl Drop for AtomicBoolResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn is_shelf_drag_active(self_drag_active: &AtomicBool, state: &Mutex<ShelfUiState>) -> bool {
    self_drag_active.load(Ordering::Acquire)
        || state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drag_hovering
}

fn decode_shelf_items(raw: Option<&str>) -> Vec<ShelfItem> {
    let Some(raw) = raw else { return Vec::new() };
    let Ok(Value::Array(values)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut items = values
        .into_iter()
        .filter_map(|value| {
            let id = value.get("id")?.as_str()?.trim();
            let name = value.get("name")?.as_str()?.trim();
            let kind = value.get("type")?.as_str()?;
            if id.is_empty() || name.is_empty() || !matches!(kind, "file" | "text") {
                return None;
            }
            let path = value
                .get("path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(str::to_owned);
            let text = value.get("text").and_then(Value::as_str).map(str::to_owned);
            if (kind == "file" && path.is_none()) || (kind == "text" && text.is_none()) {
                return None;
            }
            Some(ShelfItem {
                id: id.to_owned(),
                kind: kind.to_owned(),
                name: name.to_owned(),
                path,
                text,
                timestamp: value
                    .get("timestamp")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    items.sort_by_key(|item| std::cmp::Reverse(item.timestamp));
    items.dedup_by(|left, right| left.id == right.id);
    items.truncate(SHELF_MAX_ITEMS);
    items
}

fn encode_shelf_items(items: &[ShelfItem]) -> String {
    let values = items
        .iter()
        .map(|item| {
            let mut value = serde_json::Map::from_iter([
                ("id".into(), json!(item.id)),
                ("type".into(), json!(item.kind)),
                ("name".into(), json!(item.name)),
                ("timestamp".into(), json!(item.timestamp)),
            ]);
            if let Some(path) = &item.path {
                value.insert("path".into(), json!(path));
            }
            if let Some(text) = &item.text {
                value.insert("text".into(), json!(text));
            }
            Value::Object(value)
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&values).unwrap_or_else(|_| "[]".into())
}

fn slint_image(data: Option<&RgbaImageData>) -> Image {
    data.map(|data| {
        let buffer =
            SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data.rgba, data.width, data.height);
        Image::from_rgba8(buffer)
    })
    .unwrap_or_default()
}

fn render_shelf(window: &NotchWindow, state: &ShelfUiState) {
    let entries = state
        .items
        .iter()
        .map(|item| {
            let preview = item.path.as_ref().and_then(|path| state.previews.get(path));
            ShelfEntry {
                id: item.id.clone().into(),
                kind: item.kind.clone().into(),
                name: item.name.clone().into(),
                path: item.path.clone().unwrap_or_default().into(),
                text: item.text.clone().unwrap_or_default().into(),
                timestamp: item.timestamp.to_string().into(),
                preview_text: preview
                    .and_then(|preview| preview.text.clone())
                    .unwrap_or_default()
                    .into(),
                preview_image: slint_image(preview.and_then(|preview| preview.image.as_ref())),
                has_preview_image: preview.and_then(|preview| preview.image.as_ref()).is_some(),
                folder: preview.is_some_and(|preview| preview.folder),
                selected: state.selected_ids.contains(&item.id),
            }
        })
        .collect::<Vec<_>>();
    window.set_shelf_items(ModelRc::from(Rc::new(VecModel::from(entries))));
    window.set_shelf_selected_count(state.selected_ids.len() as i32);
    window.set_shelf_persist(state.persist);
    window.set_shelf_status(state.status.clone().into());
    window.set_shelf_drag_hovering(state.drag_hovering);
}

fn insert_dropped_paths(state: &mut ShelfUiState, paths: &[String]) -> Vec<String> {
    let mut seen = state
        .items
        .iter()
        .filter_map(|item| item.path.as_ref())
        .map(|path| path.to_lowercase())
        .collect::<HashSet<_>>();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default();
    let mut added = Vec::new();
    for path in paths {
        let key = path.to_lowercase();
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        let suffix = added.len();
        let name = path
            .rsplit(['\\', '/'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(path);
        added.push(ShelfItem {
            id: format!("{timestamp}-{suffix}"),
            kind: "file".into(),
            name: name.to_owned(),
            path: Some(path.clone()),
            text: None,
            timestamp,
        });
    }
    let room = SHELF_MAX_ITEMS.saturating_sub(state.items.len());
    if added.len() > room {
        state.status = format!("Shelf limit: added {room} of {} files", added.len());
    } else if !added.is_empty() {
        state.status.clear();
    }
    let added = added.into_iter().take(room).collect::<Vec<_>>();
    let preview_paths = added.iter().filter_map(|item| item.path.clone()).collect();
    state.items.splice(0..0, added);
    preview_paths
}

fn insert_dropped_text(state: &mut ShelfUiState, text: &str) {
    if text.trim().is_empty()
        || state
            .items
            .iter()
            .any(|item| item.kind == "text" && item.text.as_deref() == Some(text))
    {
        return;
    }
    if state.items.len() >= SHELF_MAX_ITEMS {
        state.status = "Shelf limit reached; remove an item first".into();
        return;
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default();
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = name.chars().take(48).collect::<String>();
    state.items.insert(
        0,
        ShelfItem {
            id: format!("{timestamp}-text"),
            kind: "text".into(),
            name,
            path: None,
            text: Some(text.to_owned()),
            timestamp,
        },
    );
    state.status.clear();
}

fn persist_shelf_state(state: &ShelfUiState) {
    let items = encode_shelf_items(&state.items);
    if let Err(error) = update_default_raw_settings(|settings| {
        settings.insert(SHELF_PERSIST_KEY.into(), state.persist.to_string());
        if state.persist {
            settings.insert(SHELF_ITEMS_JSON_KEY.into(), items);
        } else {
            settings.remove(SHELF_ITEMS_JSON_KEY);
        }
    }) {
        eprintln!("Could not persist notch shelf: {error}");
    }
}

#[cfg(test)]
mod shelf_state_tests {
    use super::{ShelfItem, decode_shelf_items, encode_shelf_items};

    #[test]
    fn persisted_shelf_items_keep_file_and_text_shape_newest_first_and_bounded() {
        let entries = (0..12).map(|index| {
            let kind = if index % 2 == 0 { "file" } else { "text" };
            if kind == "file" {
                serde_json::json!({"id": format!("{index}"), "type": kind, "name": format!("item {index}"), "path": format!("C:\\{index}.txt"), "timestamp": index})
            } else {
                serde_json::json!({"id": format!("{index}"), "type": kind, "name": format!("item {index}"), "text": format!("text {index}"), "timestamp": index})
            }
        }).collect::<Vec<_>>();
        let encoded = serde_json::to_string(&entries).unwrap();
        let items = decode_shelf_items(Some(&encoded));
        assert_eq!(items.len(), 10);
        assert_eq!(items.first().unwrap().id, "11");
        assert_eq!(items.last().unwrap().id, "2");
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == "11")
                .unwrap()
                .text
                .as_deref(),
            Some("text 11")
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == "10")
                .unwrap()
                .path
                .as_deref(),
            Some("C:\\10.txt")
        );
    }

    #[test]
    fn shelf_json_roundtrip_and_invalid_entries_are_safe() {
        let expected = vec![
            ShelfItem {
                id: "t".into(),
                kind: "text".into(),
                name: "snippet".into(),
                path: None,
                text: Some("hello".into()),
                timestamp: 42,
            },
            ShelfItem {
                id: "f".into(),
                kind: "file".into(),
                name: "note.txt".into(),
                path: Some("C:\\note.txt".into()),
                text: None,
                timestamp: 41,
            },
        ];
        let raw = encode_shelf_items(&expected);
        assert_eq!(decode_shelf_items(Some(&raw)), expected);
        assert!(decode_shelf_items(Some(r#"[{"id":"bad","type":"file","name":"x"}]"#)).is_empty());
        assert!(decode_shelf_items(None).is_empty());
    }
}

enum ShelfCommand {
    Preview(String),
    Open(String),
    Copy(String),
    Prune {
        paths: Vec<(String, String)>,
        show_status: bool,
    },
    Stop,
}

fn spawn_shelf_worker(
    commands: Receiver<ShelfCommand>,
    state: Arc<Mutex<ShelfUiState>>,
    weak_window: slint::Weak<NotchWindow>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
            eprintln!("Could not initialize shelf worker COM apartment: {error}");
            return;
        }
        while let Ok(command) = commands.recv() {
            match command {
                ShelfCommand::Preview(path) => {
                    let preview = ethra_win32::shelf_preview::preview(&path);
                    let state = Arc::clone(&state);
                    let weak = weak_window.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let mut state = state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if state
                            .items
                            .iter()
                            .any(|item| item.path.as_deref() == Some(&path))
                        {
                            state.previews.insert(path, preview);
                        }
                        if let Some(window) = weak.upgrade() {
                            render_shelf(&window, &state);
                        }
                    });
                }
                ShelfCommand::Open(path) => {
                    if let Err(error) = ethra_win32::dock_extras::open_dock_extra("file", &path) {
                        eprintln!("Could not open shelf file {path}: {error}");
                    }
                }
                ShelfCommand::Copy(text) => {
                    let result = ethra_win32::shelf::copy_text_to_clipboard(&text);
                    let state = Arc::clone(&state);
                    let weak = weak_window.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let mut state = state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match result {
                            Ok(()) => state.status = "Copied to clipboard".into(),
                            Err(error) => {
                                eprintln!("Could not copy shelf text to clipboard: {error}");
                                state.status = format!("Could not copy: {error}");
                            }
                        }
                        if let Some(window) = weak.upgrade() {
                            render_shelf(&window, &state);
                        }
                    });
                }
                ShelfCommand::Prune { paths, show_status } => {
                    let exists = paths
                        .into_iter()
                        .map(|(id, path)| (id, std::path::Path::new(&path).exists()))
                        .collect::<HashMap<_, _>>();
                    let state = Arc::clone(&state);
                    let weak = weak_window.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let mut state = state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state
                            .items
                            .retain(|item| exists.get(&item.id).copied().unwrap_or(true));
                        let live_ids: HashSet<String> =
                            state.items.iter().map(|item| item.id.clone()).collect();
                        state.selected_ids.retain(|id| live_ids.contains(id));
                        let live_paths: HashSet<String> = state
                            .items
                            .iter()
                            .filter_map(|item| item.path.clone())
                            .collect();
                        state.previews.retain(|path, _| live_paths.contains(path));
                        if show_status {
                            state.status = "Missing files removed".into();
                        }
                        persist_shelf_state(&state);
                        if let Some(window) = weak.upgrade() {
                            render_shelf(&window, &state);
                        }
                    });
                }
                ShelfCommand::Stop => break,
            }
        }
        unsafe { CoUninitialize() };
    })
}

const MONTHS: [&str; 12] = [
    "Januari",
    "Februari",
    "Maret",
    "April",
    "Mei",
    "Juni",
    "Juli",
    "Agustus",
    "September",
    "Oktober",
    "November",
    "Desember",
];

const HOLIDAYS: &[(&str, &str)] = &[
    ("2025-01-01", "Tahun Baru 2025 Masehi"),
    ("2025-01-27", "Isra Mikraj Nabi Muhammad SAW"),
    ("2025-01-29", "Tahun Baru Imlek 2576 Kongzili"),
    ("2025-03-29", "Hari Suci Nyepi (Tahun Baru Saka 1947)"),
    ("2025-03-31", "Hari Raya Idul Fitri 1446 H"),
    ("2025-04-01", "Hari Raya Idul Fitri 1446 H"),
    ("2025-04-18", "Wafat Yesus Kristus"),
    ("2025-04-20", "Kebangkitan Yesus Kristus (Paskah)"),
    ("2025-05-01", "Hari Buruh Internasional"),
    ("2025-05-12", "Hari Raya Waisak 2569 BE"),
    ("2025-05-29", "Kenaikan Yesus Kristus"),
    ("2025-06-01", "Hari Lahir Pancasila"),
    ("2025-06-06", "Hari Raya Idul Adha 1446 H"),
    ("2025-06-27", "1 Muharam / Tahun Baru Islam 1447 H"),
    ("2025-08-17", "Proklamasi Kemerdekaan RI"),
    ("2025-09-05", "Maulid Nabi Muhammad SAW"),
    ("2025-12-25", "Hari Raya Natal"),
    ("2026-01-01", "Hari Tahun Baru Masehi"),
    ("2026-01-16", "Isra Mikraj Nabi Muhammad SAW"),
    ("2026-02-16", "Cuti Bersama Tahun Baru Imlek"),
    ("2026-02-17", "Tahun Baru Imlek 2577"),
    ("2026-03-18", "Cuti Bersama Hari Suci Nyepi"),
    ("2026-03-19", "Hari Suci Nyepi (Tahun Baru Saka)"),
    ("2026-03-20", "Cuti Bersama Idul Fitri"),
    ("2026-03-21", "Hari Raya Idul Fitri 1447 H"),
    ("2026-03-22", "Hari Raya Idul Fitri 1447 H"),
    ("2026-03-23", "Cuti Bersama Idul Fitri"),
    ("2026-03-24", "Cuti Bersama Idul Fitri"),
    ("2026-04-03", "Wafat Isa Almasih"),
    ("2026-04-05", "Hari Paskah"),
    ("2026-05-01", "Hari Buruh Internasional"),
    ("2026-05-14", "Kenaikan Isa Almasih"),
    ("2026-05-15", "Cuti Bersama Kenaikan Isa Almasih"),
    ("2026-05-27", "Hari Raya Idul Adha 1447 H"),
    ("2026-05-28", "Cuti Bersama Idul Adha"),
    ("2026-05-31", "Hari Raya Waisak 2570 BE"),
    ("2026-06-01", "Hari Lahir Pancasila"),
    ("2026-06-16", "Tahun Baru Hijriah / 1 Muharram"),
    ("2026-08-17", "Hari Kemerdekaan RI"),
    ("2026-08-25", "Maulid Nabi Muhammad SAW"),
    ("2026-12-24", "Cuti Bersama Natal"),
    ("2026-12-25", "Hari Raya Natal"),
    ("2027-01-01", "Hari Tahun Baru Masehi"),
    ("2027-01-05", "Isra Mikraj Nabi Muhammad SAW"),
    ("2027-02-05", "Cuti Bersama Tahun Baru Imlek"),
    ("2027-02-06", "Tahun Baru Imlek"),
    ("2027-03-08", "Hari Suci Nyepi"),
    ("2027-03-09", "Cuti Bersama Idul Fitri"),
    ("2027-03-10", "Hari Raya Idul Fitri"),
    ("2027-03-11", "Hari Raya Idul Fitri"),
    ("2027-03-12", "Cuti Bersama Idul Fitri"),
    ("2027-03-15", "Cuti Bersama Idul Fitri"),
    ("2027-03-26", "Wafat Isa Almasih"),
    ("2027-05-01", "Hari Buruh Internasional"),
    ("2027-05-06", "Kenaikan Isa Almasih"),
    ("2027-05-18", "Hari Raya Idul Adha"),
    ("2027-05-19", "Cuti Bersama Waisak"),
    ("2027-05-20", "Hari Raya Waisak"),
    ("2027-06-01", "Hari Lahir Pancasila"),
    ("2027-06-06", "Tahun Baru Islam / 1 Muharam"),
    ("2027-08-15", "Maulid Nabi Muhammad SAW"),
    ("2027-08-17", "Hari Kemerdekaan RI"),
    ("2027-12-24", "Cuti Bersama Natal"),
    ("2027-12-25", "Hari Raya Natal"),
];

fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn monday_first_offset(year: i32, month: u32) -> u32 {
    let mut y = year;
    let m = month as i32;
    y -= i32::from(m <= 2);
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let adjusted_month = m + if m > 2 { -3 } else { 9 };
    let day_of_year = (153 * adjusted_month + 2) / 5;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days_since_epoch = era * 146_097 + day_of_era - 719_468;
    (days_since_epoch + 3).rem_euclid(7) as u32
}

pub(crate) fn month_grid(year: i32, month: u32) -> Vec<i32> {
    let mut days = vec![0; 42];
    let offset = monday_first_offset(year, month) as usize;
    for day in 1..=days_in_month(year, month) {
        days[offset + day as usize - 1] = day as i32;
    }
    days
}

fn holiday(year: i32, month: u32, day: i32) -> &'static str {
    let date = format!("{year}-{month:02}-{day:02}");
    HOLIDAYS
        .iter()
        .find_map(|(key, name)| (*key == date).then_some(*name))
        .unwrap_or("")
}

pub(crate) fn month_label(year: i32, month: u32) -> String {
    format!("{} {year}", MONTHS[(month - 1) as usize])
}

fn set_calendar(window: &NotchWindow, year: i32, month: u32, day: i32) {
    window.set_calendar_days(ModelRc::from(Rc::new(VecModel::from(month_grid(
        year, month,
    )))));
    window.set_calendar_month_label(month_label(year, month).into());
    window.set_calendar_date_label(format!("{day} {} {year}", MONTHS[(month - 1) as usize]).into());
    window.set_calendar_selected_day(day);
    window.set_calendar_holiday_label(holiday(year, month, day).into());
}

fn set_visible_todos(window: &NotchWindow, items: &[TodoItem], date: CalendarDate) {
    window.set_calendar_todos(ModelRc::from(Rc::new(VecModel::from(visible_todos(
        items, date,
    )))));
}

fn add_todo(items: &mut Vec<TodoItem>, text: &str, date: CalendarDate) -> bool {
    let text = text.trim();
    if text.is_empty() || items.len() >= 500 {
        return false;
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let mut suffix = items.len();
    let mut id = format!("{timestamp}-{suffix}");
    while items.iter().any(|item| item.id == id) {
        suffix += 1;
        id = format!("{timestamp}-{suffix}");
    }
    items.push(TodoItem {
        id,
        text: text.to_owned(),
        done: false,
        date_key: Some(format!(
            "{:04}-{:02}-{:02}",
            date.year, date.month, date.day
        )),
    });
    true
}

fn toggle_todo(items: &mut [TodoItem], id: &str) -> bool {
    if let Some(item) = items.iter_mut().find(|item| item.id == id) {
        item.done = !item.done;
        true
    } else {
        false
    }
}

fn delete_todo(items: &mut Vec<TodoItem>, id: &str) -> bool {
    let old_len = items.len();
    items.retain(|item| item.id != id);
    items.len() != old_len
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CalendarDate {
    pub(crate) year: i32,
    pub(crate) month: u32,
    pub(crate) day: i32,
}

impl CalendarDate {
    pub(crate) fn shift_month(&mut self, delta: i32) {
        let absolute_month = self.year * 12 + self.month as i32 - 1 + delta;
        self.year = absolute_month.div_euclid(12);
        self.month = absolute_month.rem_euclid(12) as u32 + 1;
        self.day = self.day.min(days_in_month(self.year, self.month) as i32);
    }

    fn select_day(&mut self, day: i32) {
        if (1..=days_in_month(self.year, self.month) as i32).contains(&day) {
            self.day = day;
        }
    }
}

const DEFAULT_TAB_KEY: &str = "bloom-notch-default-tab";
const LAST_TAB_KEY: &str = "bloom-notch-last-tab";
const REMEMBER_TAB_KEY: &str = "bloom-notch-remember-tab";
const TIME_FORMAT_KEY: &str = "bloom-time-format-24h";
const TODOS_KEY: &str = "bloom-notch-todos";
const NOTCH_MODE_KEY: &str = "bloom-notch-mode";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotchVisibilityMode {
    Always,
    Peek,
    Smart,
}

impl NotchVisibilityMode {
    fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("always") => Self::Always,
            Some(v) if v.eq_ignore_ascii_case("peek") => Self::Peek,
            _ => Self::Smart,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TodoItem {
    id: String,
    text: String,
    done: bool,
    date_key: Option<String>,
}

fn decode_todos(raw: Option<&str>) -> Vec<TodoItem> {
    let Some(raw) = raw else { return Vec::new() };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .take(500)
        .filter_map(|item| {
            let object = item.as_object()?;
            let id = object.get("id")?.as_str()?.trim();
            let text = object.get("text")?.as_str()?.trim();
            let done = object.get("done")?.as_bool()?;
            if id.is_empty() || text.is_empty() {
                return None;
            }
            let date_key = object
                .get("dateKey")
                .and_then(Value::as_str)
                .filter(|value| valid_date_key(value))
                .map(str::to_owned);
            Some(TodoItem {
                id: id.to_owned(),
                text: text.to_owned(),
                done,
                date_key,
            })
        })
        .collect()
}

fn encode_todos(items: &[TodoItem]) -> String {
    let values: Vec<Value> = items
        .iter()
        .map(|item| {
            let mut object = serde_json::Map::from_iter([
                ("id".into(), json!(item.id)),
                ("text".into(), json!(item.text)),
                ("done".into(), json!(item.done)),
            ]);
            if let Some(date_key) = &item.date_key {
                object.insert("dateKey".into(), json!(date_key));
            }
            Value::Object(object)
        })
        .collect();
    serde_json::to_string(&values).unwrap_or_else(|_| "[]".into())
}

fn valid_date_key(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !(bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit()))
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        value[..4].parse::<i32>(),
        value[5..7].parse::<u32>(),
        value[8..10].parse::<u32>(),
    ) else {
        return false;
    };
    (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day)
}

fn visible_todos(items: &[TodoItem], date: CalendarDate) -> Vec<TodoEntry> {
    let selected_date = format!("{:04}-{:02}-{:02}", date.year, date.month, date.day);
    items
        .iter()
        .filter(|item| {
            item.date_key
                .as_deref()
                .is_none_or(|key| key == selected_date)
        })
        .map(|item| TodoEntry {
            id: item.id.clone().into(),
            text: item.text.clone().into(),
            done: item.done,
        })
        .collect()
}

fn persist_todos(items: &[TodoItem]) {
    let encoded = encode_todos(items);
    if let Err(error) = update_default_raw_settings(|settings| {
        settings.insert(TODOS_KEY.into(), encoded);
    }) {
        eprintln!("Could not save notch tasks: {error}");
    }
}

fn default_tab_from_setting(value: Option<&str>) -> i32 {
    match value.and_then(|value| value.parse::<i32>().ok()) {
        Some(0) => 0,
        Some(1) => 2,
        Some(2) => 4,
        _ => 0,
    }
}

fn initial_tab(settings: &RawSettings) -> i32 {
    let remember = settings
        .get(REMEMBER_TAB_KEY)
        .map(|value| !value.eq_ignore_ascii_case("false"))
        .unwrap_or(true);
    if remember {
        if let Some(tab) = settings
            .get(LAST_TAB_KEY)
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|tab| (0..=4).contains(tab))
        {
            return tab;
        }
    }
    default_tab_from_setting(settings.get(DEFAULT_TAB_KEY).map(String::as_str))
}

fn format_clock(is_24_hour: bool) -> String {
    let local_time = unsafe { GetLocalTime() };
    let hour = u32::from(local_time.wHour);
    let minute = u32::from(local_time.wMinute);
    if is_24_hour {
        format!("{hour:02}:{minute:02}")
    } else {
        format!(
            "{}:{minute:02} {}",
            (hour % 12).max(1),
            if hour < 12 { "AM" } else { "PM" }
        )
    }
}

fn format_idle_date(weekday: u16, day: u16, month: u16) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
        "Dec",
    ];
    let weekday = WEEKDAYS.get(usize::from(weekday)).copied().unwrap_or("?");
    let month = MONTHS.get(usize::from(month.saturating_sub(1)))
        .copied()
        .filter(|_| (1..=12).contains(&month))
        .unwrap_or("?");
    format!("{weekday}, {day} {month}")
}

fn local_idle_date() -> String {
    let local_time = unsafe { GetLocalTime() };
    format_idle_date(local_time.wDayOfWeek, local_time.wDay, local_time.wMonth)
}

fn persist_last_tab(tab: i32) {
    if let Err(error) = update_default_raw_settings(|settings| {
        settings.insert(LAST_TAB_KEY.into(), tab.to_string());
    }) {
        eprintln!("Could not save notch tab: {error}");
    }
}

type NotchWindowSize = (u32, u32);
#[derive(Clone, Copy, Debug)]
struct NotchMorphTransition {
    start: NotchWindowSize,
    target: NotchWindowSize,
    started: Instant,
    panel_opacity_start: f32,
    panel_opacity_target: f32,
    shell_progress_start: f32,
    shell_progress_target: f32,
    visibility_progress_start: f32,
    visibility_progress_target: f32,
}
type NotchMorphTransitionState = Option<NotchMorphTransition>;

const NOTCH_MORPH_DURATION: Duration = Duration::from_millis(220);
const TAB_SWITCH_DURATION: Duration = Duration::from_millis(190);
const VISIBILITY_TRANSITION_DURATION: Duration = Duration::from_millis(200);
const TAB_SWITCH_SLIDE_PX: f32 = 28.0;
const IDLE_WINDOW_HEIGHT: u32 = 49;
const IDLE_BODY_HEIGHT: i32 = 35;

#[derive(Clone, Copy, Debug)]
struct TabSwitchTransition {
    started: Instant,
    direction: f32,
}

#[derive(Clone, Copy, Debug)]
struct VisibilityTransition {
    start: NotchWindowSize,
    target: NotchWindowSize,
    started: Instant,
    progress_start: f32,
    progress_target: f32,
}

fn smoothstep_progress(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease_out_cubic(progress: f32) -> f32 {
    let inv = 1.0 - progress.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn idle_shell_width(media_playing: bool, has_shelf: bool, has_unread: bool) -> u32 {
    176 + if media_playing { 34 } else { 0 }
        + if has_shelf { 36 } else { 0 }
        + if has_unread { 26 } else { 0 }
}

fn notch_window_size(expanded: bool, selected_tab: i32) -> NotchWindowSize {
    if !expanded {
        (176, IDLE_WINDOW_HEIGHT)
    } else if selected_tab == 0 {
        (460, 300)
    } else if selected_tab == 1 {
        (460, 270)
    } else if selected_tab == 3 {
        (460, 260)
    } else {
        (460, 220)
    }
}

fn notch_window_size_for_window(
    window: &NotchWindow,
    expanded: bool,
    selected_tab: i32,
) -> NotchWindowSize {
    if !expanded {
        if window.get_preview_active() {
            return (338, 78);
        }
        if window.get_notch_hidden() {
            return (160, 14);
        }
        let idle_width = idle_shell_width(
            window.get_media_is_playing(),
            window.get_shelf_items().row_count() > 0,
            window.get_notification_unread_count() > 0,
        );
        (idle_width, IDLE_WINDOW_HEIGHT)
    } else {
        notch_window_size(true, selected_tab)
    }
}

fn rects_overlap_with_margin(
    a: (i32, i32, i32, i32),
    b: (i32, i32, i32, i32),
    margin: i32,
) -> bool {
    let (a_left, a_top, a_right, a_bottom) = a;
    let (b_left, b_top, b_right, b_bottom) = b;
    if a_left >= a_right || a_top >= a_bottom || b_left >= b_right || b_top >= b_bottom {
        return false;
    }
    let expanded_left = a_left.saturating_sub(margin);
    let expanded_top = a_top.saturating_sub(margin);
    let expanded_right = a_right.saturating_add(margin);
    let expanded_bottom = a_bottom.saturating_add(margin);
    expanded_left < b_right
        && expanded_right > b_left
        && expanded_top < b_bottom
        && expanded_bottom > b_top
}

struct OverlapCheckContext {
    notch_hwnd: HWND,
    current_pid: u32,
    notch_monitor: HMONITOR,
    notch_rect: (i32, i32, i32, i32),
    monitor_rect: (i32, i32, i32, i32),
    overlapped: bool,
}

unsafe extern "system" fn enum_overlap_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut OverlapCheckContext);
    if hwnd == ctx.notch_hwnd {
        return BOOL(1);
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == ctx.current_pid {
        return BOOL(1);
    }

    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }

    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if (ex_style & WS_EX_TOOLWINDOW.0 as isize) != 0 {
        return BOOL(1);
    }

    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        (&raw mut cloaked).cast(),
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let mut class_buf = [0u16; 128];
    let class_len = GetClassNameW(hwnd, &mut class_buf);
    if class_len > 0 {
        let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
        if matches!(
            class_name.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
        ) {
            return BOOL(1);
        }
    }

    let mut rect = RECT::default();
    let got_rect = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        (&raw mut rect).cast(),
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok()
        || GetWindowRect(hwnd, &mut rect).is_ok();
    if !got_rect {
        return BOOL(1);
    }

    let win_rect = (rect.left, rect.top, rect.right, rect.bottom);
    if win_rect.2 <= win_rect.0 || win_rect.3 <= win_rect.1 {
        return BOOL(1);
    }

    let on_notch_monitor = if !ctx.notch_monitor.0.is_null() {
        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == ctx.notch_monitor
    } else {
        rects_overlap_with_margin(win_rect, ctx.monitor_rect, 0)
    };
    if !on_notch_monitor && !rects_overlap_with_margin(win_rect, ctx.monitor_rect, 0) {
        return BOOL(1);
    }

    if (IsZoomed(hwnd).as_bool() && on_notch_monitor)
        || rects_overlap_with_margin(ctx.notch_rect, win_rect, 0)
    {
        ctx.overlapped = true;
        return BOOL(0);
    }

    BOOL(1)
}

fn is_notch_overlapped_by_other_window(
    notch_hwnd: HWND,
    notch_rect: (i32, i32, i32, i32),
    monitor_bounds: ScreenRect,
) -> bool {
    let notch_monitor = unsafe { MonitorFromWindow(notch_hwnd, MONITOR_DEFAULTTONULL) };
    let mut ctx = OverlapCheckContext {
        notch_hwnd,
        current_pid: unsafe { GetCurrentProcessId() },
        notch_monitor,
        notch_rect,
        monitor_rect: (
            monitor_bounds.x,
            monitor_bounds.y,
            monitor_bounds.x + monitor_bounds.width,
            monitor_bounds.y + monitor_bounds.height,
        ),
        overlapped: false,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_overlap_window_proc),
            LPARAM((&raw mut ctx) as isize),
        );
    }
    ctx.overlapped
}

fn should_visualizer_be_active(expanded: bool, hovered: bool, selected_tab: i32) -> bool {
    (expanded || hovered) && selected_tab == 2
}

fn media_snapshot_interval(visualizer_active: bool, media_playing: bool) -> Duration {
    if visualizer_active && media_playing {
        Duration::from_millis(500)
    } else if visualizer_active {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(3)
    }
}

fn point_is_within_rect(x: i32, y: i32, left: i32, top: i32, right: i32, bottom: i32) -> bool {
    x >= left && x < right && y >= top && y < bottom
}

fn point_is_within_any_rect(x: i32, y: i32, rects: &[(i32, i32, i32, i32)]) -> bool {
    rects
        .iter()
        .any(|&(left, top, right, bottom)| point_is_within_rect(x, y, left, top, right, bottom))
}

fn cursor_is_within_notch(window: &NotchWindow, bounds: ScreenRect, bottom: bool) -> bool {
    let handle = window.window().window_handle();
    let Some(hwnd) = hwnd_from_handle(&handle) else {
        return false;
    };
    let mut cursor = POINT::default();
    let mut current_rect = RECT::default();
    let (target_width, target_height) =
        notch_window_size_for_window(window, true, window.get_selected_tab());
    let (target_left, target_top) = notch_window_position(
        bounds,
        target_width as i32,
        target_height as i32,
        bottom,
    );
    unsafe {
        GetCursorPos(&mut cursor).is_ok()
            && GetWindowRect(hwnd, &mut current_rect).is_ok()
            && point_is_within_any_rect(
                cursor.x,
                cursor.y,
                &[
                    (
                        current_rect.left,
                        current_rect.top,
                        current_rect.right,
                        current_rect.bottom,
                    ),
                    (
                        target_left,
                        target_top,
                        target_left + target_width as i32,
                        target_top + target_height as i32,
                    ),
                ],
            )
    }
}

fn begin_notch_morph(
    window: &NotchWindow,
    transition: &Rc<RefCell<NotchMorphTransitionState>>,
    expanded: bool,
    selected_tab: i32,
) {
    let target = notch_window_size_for_window(window, expanded, selected_tab);
    let size = window.window().size();
    let current = (size.width, size.height);
    let idle = notch_window_size_for_window(window, false, selected_tab);
    let target_is_open = target != idle;
    let visibility_target = if target_is_open || window.get_preview_active() || !window.get_notch_hidden() {
        1.0
    } else {
        0.0
    };
    if current == target {
        *transition.borrow_mut() = None;
        window.set_panel_content_visible(target_is_open);
        window.set_panel_content_opacity(if target_is_open { 1.0 } else { 0.0 });
        window.set_shell_open_progress(if target_is_open { 1.0 } else { 0.0 });
        window.set_visibility_progress(visibility_target);
        return;
    }

    let visibility_start = window.get_visibility_progress().clamp(0.0, 1.0);
    if target_is_open {
        window.set_visibility_progress(1.0);
    }
    let current_opacity = window.get_panel_content_opacity().clamp(0.0, 1.0);
    let shell_progress_start = window.get_shell_open_progress().clamp(0.0, 1.0);
    let opacity_start = if target_is_open && current_opacity >= 0.99 {
        0.0
    } else {
        current_opacity
    };
    window.set_panel_content_visible(target_is_open || (!window.get_preview_active() && current_opacity > 0.0));
    window.set_panel_content_opacity(opacity_start);
    *transition.borrow_mut() = Some(NotchMorphTransition {
        start: current,
        target,
        started: Instant::now(),
        panel_opacity_start: opacity_start,
        panel_opacity_target: if target_is_open { 1.0 } else { 0.0 },
        shell_progress_start,
        shell_progress_target: if target_is_open { 1.0 } else { 0.0 },
        visibility_progress_start: if target_is_open { 1.0 } else { visibility_start },
        visibility_progress_target: visibility_target,
    });
}

fn apply_notch_theme(window: &NotchWindow, settings: &RawSettings) {
    let palette = crate::settings::theme_palette_from_raw_settings(settings);
    let theme = window.global::<EthraTheme>();
    crate::settings::apply_palette_to_theme(&theme, palette);
    theme.set_notch_bg(slint::Color::from_rgb_u8(0, 0, 0));
}

fn should_dismiss_notch_on_outside_click(
    pinned: bool,
    drag_active: bool,
    expanded: bool,
    hover_active: bool,
    cursor_inside: bool,
) -> bool {
    !pinned && !drag_active && (expanded || hover_active) && !cursor_inside
}

fn notch_window_position(bounds: ScreenRect, width: i32, height: i32, bottom: bool) -> (i32, i32) {
    (
        bounds.x + (bounds.width - width) / 2,
        if bottom {
            bounds.y + bounds.height - height
        } else {
            bounds.y
        },
    )
}

fn set_notch_window_bounds(
    window: &NotchWindow,
    bounds: ScreenRect,
    width: u32,
    height: u32,
    bottom: bool,
) {
    let width_i32 = width.max(1) as i32;
    let height_i32 = height.max(1) as i32;
    let (x, y) = notch_window_position(bounds, width_i32, height_i32, bottom);
    if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
        exclude_from_shell_switchers(hwnd);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                width_i32,
                height_i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    } else {
        window
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        window.window().set_position(PhysicalPosition::new(x, y));
    }
}

fn position_notch_window(window: &NotchWindow, bounds: ScreenRect, bottom: bool) {
    let size = window.window().size();
    set_notch_window_bounds(window, bounds, size.width, size.height, bottom);
}

fn format_media_time(position_ms: i64) -> String {
    let total_seconds = position_ms.max(0) / 1_000;
    format!("{:02}:{:02}", total_seconds / 60, total_seconds % 60)
}

fn media_seek_fraction(position_ms: i64, duration_ms: i64) -> f32 {
    if duration_ms <= 0 {
        0.0
    } else {
        (position_ms.clamp(0, duration_ms) as f64 / duration_ms as f64) as f32
    }
}

fn media_source_entries(sources: &[MediaSessionItem]) -> Vec<MediaSourceEntry> {
    sources
        .iter()
        .map(|source| MediaSourceEntry {
            id: source.id.clone().into(),
            app_name: source.app_name.clone().into(),
            title: source.title.clone().into(),
            artist: source.artist.clone().into(),
            is_playing: source.is_playing,
            is_selected: source.is_selected,
        })
        .collect()
}

fn apply_media_snapshot(window: &NotchWindow, snapshot: MediaSnapshot) {
    window.set_media_has_track(snapshot.has_media);
    window.set_media_artwork(
        snapshot
            .artwork
            .as_ref()
            .map(crate::rgba_to_slint_image)
            .unwrap_or_default(),
    );
    window.set_media_title(snapshot.title.into());
    window.set_media_artist(snapshot.artist.into());
    window.set_media_source_name(snapshot.source_name.unwrap_or_default().into());
    window.set_media_sources(ModelRc::from(Rc::new(VecModel::from(
        media_source_entries(&snapshot.available_sources),
    ))));
    window.set_media_position_label(format_media_time(snapshot.position_ms).into());
    window.set_media_duration_label(format_media_time(snapshot.duration_ms).into());
    window.set_media_duration_ms(snapshot.duration_ms.clamp(0, i64::from(i32::MAX)) as i32);
    window.set_media_is_playing(snapshot.is_playing);
    window.set_media_seek_enabled(snapshot.seek_enabled && snapshot.duration_ms > 0);
    window.set_media_seek_fraction(media_seek_fraction(
        snapshot.position_ms,
        snapshot.duration_ms,
    ));
}

fn apply_visualizer_levels(window: &NotchWindow, levels: [f32; 8]) {
    window.set_media_visualizer_levels(ModelRc::from(Rc::new(VecModel::from(levels.to_vec()))));
}

#[derive(Debug)]
enum MediaCommand {
    PlayPause,
    Previous,
    Next,
    SeekTo(i64),
    SelectSource(String),
    SetVisualizerActive(bool),
    Stop,
}

fn spawn_media_worker(
    commands: Receiver<MediaCommand>,
    weak_window: slint::Weak<NotchWindow>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut client = match MediaSessionClient::new() {
            Ok(client) => client,
            Err(error) => {
                eprintln!("Could not initialize media session client: {error}");
                return;
            }
        };
        let mut visualizer_active = false;
        let mut media_playing = false;
        let mut audio_capture: Option<LoopbackAudioCapture> = None;
        let mut retry_capture_at = Instant::now();
        let mut next_snapshot_at = Instant::now();
        let mut levels_visible = false;
        loop {
            let now = Instant::now();
            if now >= next_snapshot_at {
                match client.snapshot(visualizer_active) {
                    Ok(snapshot) => {
                        media_playing = snapshot.is_playing;
                        next_snapshot_at = now + media_snapshot_interval(visualizer_active, media_playing);
                        let weak = weak_window.clone();
                        if slint::invoke_from_event_loop(move || {
                            if let Some(window) = weak.upgrade() {
                                if window.get_expanded() || window.get_hover_active() {
                                    apply_media_snapshot(&window, snapshot);
                                } else {
                                    window.set_media_is_playing(snapshot.is_playing);
                                }
                            }
                        })
                        .is_err()
                        {
                            break;
                        }
                    }
                    Err(error) => {
                        media_playing = false;
                        next_snapshot_at = now + media_snapshot_interval(visualizer_active, media_playing);
                        let weak = weak_window.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(window) = weak.upgrade() {
                                window.set_media_is_playing(false);
                            }
                        });
                        eprintln!("Could not read media session: {error}");
                    }
                }
            }

            let capture_enabled = visualizer_active && media_playing;
            if capture_enabled {
                if audio_capture.is_none() && Instant::now() >= retry_capture_at {
                    match LoopbackAudioCapture::new() {
                        Ok(capture) => audio_capture = Some(capture),
                        Err(error) => {
                            eprintln!("Could not start media visualizer capture: {error}");
                            retry_capture_at = Instant::now() + Duration::from_secs(3);
                        }
                    }
                }
                if let Some(capture) = audio_capture.as_mut() {
                    match capture.sample_bands() {
                        Ok(levels) => {
                            levels_visible = true;
                            let weak = weak_window.clone();
                            if slint::invoke_from_event_loop(move || {
                                if let Some(window) = weak.upgrade() {
                                    apply_visualizer_levels(&window, levels);
                                }
                            })
                            .is_err()
                            {
                                break;
                            }
                        }
                        Err(error) => {
                            eprintln!("Media visualizer capture stopped: {error}");
                            audio_capture = None;
                            retry_capture_at = Instant::now() + Duration::from_secs(3);
                        }
                    }
                }
            } else {
                audio_capture = None;
                if levels_visible {
                    levels_visible = false;
                    let weak = weak_window.clone();
                    if slint::invoke_from_event_loop(move || {
                        if let Some(window) = weak.upgrade() {
                            apply_visualizer_levels(&window, [0.08; 8]);
                        }
                    })
                    .is_err()
                    {
                        break;
                    }
                }
            }

            let wait = if capture_enabled {
                Duration::from_millis(33)
            } else if visualizer_active {
                next_snapshot_at
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(500))
            } else {
                Duration::from_millis(500)
            };
            match commands.recv_timeout(wait) {
                Ok(MediaCommand::SetVisualizerActive(active)) => {
                    visualizer_active = active;
                    if !active {
                        audio_capture = None;
                    }
                    next_snapshot_at = Instant::now();
                }
                Ok(MediaCommand::Stop) => break,
                Ok(command) => {
                    let result = match command {
                        MediaCommand::PlayPause => client.play_pause(),
                        MediaCommand::Previous => client.previous(),
                        MediaCommand::Next => client.next(),
                        MediaCommand::SeekTo(position_ms) => client.seek_to_ms(position_ms),
                        MediaCommand::SelectSource(source_id) => {
                            client.select_source(Some(&source_id))
                        }
                        MediaCommand::SetVisualizerActive(_) | MediaCommand::Stop => Ok(()),
                    };
                    if let Err(error) = result {
                        eprintln!("Media control failed: {error}");
                    }
                    next_snapshot_at = Instant::now();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    })
}

fn send_media_command(sender: &SyncSender<MediaCommand>, command: MediaCommand) {
    if let Err(error) = sender.try_send(command) {
        eprintln!("Could not queue media control: {error}");
    }
}

struct WeatherUiUpdate {
    temperature: Option<String>,
    condition: Option<String>,
    city: Option<String>,
    icon: Option<String>,
    status: String,
}

fn weather_icon(condition: &str, is_day: bool) -> &'static str {
    match condition {
        "Clear" => {
            if is_day {
                "sun"
            } else {
                "moon"
            }
        }
        "Mostly Clear" | "Partly Cloudy" | "Overcast" => "cloud",
        "Foggy" => "fog",
        "Drizzle" | "Freezing Drizzle" => "drizzle",
        "Rainy" | "Rain Showers" | "Freezing Rain" => "rain",
        "Snowy" | "Snow Showers" => "snow",
        "Stormy" => "storm",
        _ => "thermometer",
    }
}

fn format_weather_temperature(temperature: i32, unit: Option<&str>) -> String {
    let suffix = if unit.is_some_and(|value| value.eq_ignore_ascii_case("fahrenheit")) {
        "°F"
    } else {
        "°C"
    };
    format!("{temperature}{suffix}")
}

fn weather_enabled(settings: &RawSettings) -> bool {
    settings
        .get("bloom-weather-enabled")
        .is_none_or(|value| !value.eq_ignore_ascii_case("false"))
}

fn weather_city_label(city: &str) -> String {
    if city.trim().is_empty() {
        "Indonesia".into()
    } else {
        city.to_owned()
    }
}

fn apply_weather_update(window: &NotchWindow, update: WeatherUiUpdate) {
    if let Some(value) = update.temperature {
        window.set_weather_temperature(value.into());
    }
    if let Some(value) = update.condition {
        window.set_weather_condition(value.into());
    }
    if let Some(value) = update.city {
        window.set_weather_city(value.into());
    }
    if let Some(value) = update.icon {
        window.set_weather_icon(value.into());
    }
    window.set_weather_status(update.status.into());
    window.set_weather_loading(false);
}

fn spawn_weather_worker(refreshes: Receiver<()>, weak_window: slint::Weak<NotchWindow>) {
    thread::spawn(move || {
        loop {
            let update = match load_default_raw_settings() {
                Ok(settings) if !weather_enabled(&settings) => WeatherUiUpdate {
                    temperature: None,
                    condition: None,
                    city: None,
                    icon: None,
                    status: "Weather disabled".into(),
                },
                Ok(settings) => match crate::weather::fetch(&settings) {
                    Ok(weather) => {
                        let temperature = format_weather_temperature(
                            weather.temperature,
                            settings.get("bloom-temp-unit").map(String::as_str),
                        );
                        let condition = weather.condition.clone();
                        let city = weather_city_label(&weather.city);
                        let icon = weather_icon(&condition, weather.is_day).to_owned();
                        let save_result = update_default_raw_settings(|settings| {
                            settings.insert(
                                "bloom-weather-cached-temp".into(),
                                weather.temperature.to_string(),
                            );
                            settings
                                .insert("bloom-weather-cached-condition".into(), condition.clone());
                            settings.insert("bloom-weather-city".into(), city.clone());
                        });
                        WeatherUiUpdate {
                            temperature: Some(temperature),
                            condition: Some(condition),
                            city: Some(city),
                            icon: Some(icon),
                            status: if save_result.is_ok() {
                                "Updated".into()
                            } else {
                                "Updated; cache not saved".into()
                            },
                        }
                    }
                    Err(error) => WeatherUiUpdate {
                        temperature: None,
                        condition: None,
                        city: None,
                        icon: None,
                        status: format!("Weather unavailable: {error}"),
                    },
                },
                Err(error) => WeatherUiUpdate {
                    temperature: None,
                    condition: None,
                    city: None,
                    icon: None,
                    status: format!("Settings unavailable: {error}"),
                },
            };
            let weak = weak_window.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    apply_weather_update(&window, update);
                }
            })
            .is_err()
            {
                break;
            }
            match refreshes.recv_timeout(Duration::from_secs(30 * 60)) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

struct ControlNoopSink;

impl EventSink for ControlNoopSink {
    fn emit(&self, _event: ShellEvent) -> Result<(), EventSinkError> {
        Ok(())
    }
}

fn should_control_poll_be_active(expanded: bool, hovered: bool, selected_tab: i32) -> bool {
    (expanded || hovered) && selected_tab == 1
}

fn format_wifi_status_label(enabled: bool, ssid: Option<&str>) -> String {
    if !enabled {
        return "Off".to_owned();
    }
    match ssid.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => name.to_owned(),
        None => "Disconnected".to_owned(),
    }
}

fn format_bt_status_label(enabled: bool, devices: &[BtDevice]) -> String {
    if !enabled {
        return "Off".to_owned();
    }
    let connected: Vec<&BtDevice> = devices.iter().filter(|d| d.connected).collect();
    match connected.len() {
        0 => "On".to_owned(),
        1 => {
            let name = connected[0].name.trim();
            if name.is_empty() {
                "1 connected".to_owned()
            } else {
                name.to_owned()
            }
        }
        count => format!("{count} connected"),
    }
}

fn map_wifi_entry(net: &WifiNetwork) -> ControlWifiEntry {
    ControlWifiEntry {
        ssid: net.ssid.clone().into(),
        signal: net.signal.min(100) as i32,
        connected: net.connected,
        secured: net.security != "open" && net.security != "owe",
    }
}

fn map_bt_entry(dev: &BtDevice) -> ControlBtEntry {
    ControlBtEntry {
        name: dev.name.clone().into(),
        connected: dev.connected,
        address: dev.id.clone().into(),
    }
}

enum ControlCommand {
    SetActive(bool),
    ToggleWifi,
    ScanWifi,
    ConnectWifi(String),
    ToggleBluetooth,
    RefreshBluetooth,
    ToggleBtDevice(String),
    Stop,
}

fn send_control_command(tx: &SyncSender<ControlCommand>, command: ControlCommand) {
    let _ = tx.try_send(command);
}

#[derive(Default)]
struct ControlSnapshot {
    wifi_enabled: Option<bool>,
    wifi_status_label: Option<String>,
    wifi_networks: Option<Vec<ControlWifiEntry>>,
    bt_enabled: Option<bool>,
    bt_status_label: Option<String>,
    bt_devices: Option<Vec<ControlBtEntry>>,
    cpu_percent: Option<u8>,
    ram_percent: Option<u8>,
    battery_percent: Option<u8>,
}

fn apply_control_snapshot(window: &NotchWindow, snapshot: ControlSnapshot) {
    if let Some(enabled) = snapshot.wifi_enabled {
        window.set_wifi_enabled(enabled);
    }
    if let Some(label) = snapshot.wifi_status_label {
        window.set_wifi_status_label(label.into());
    }
    if let Some(networks) = snapshot.wifi_networks {
        window.set_wifi_networks(ModelRc::from(Rc::new(VecModel::from(networks))));
    }
    if let Some(enabled) = snapshot.bt_enabled {
        window.set_bt_enabled(enabled);
    }
    if let Some(label) = snapshot.bt_status_label {
        window.set_bt_status_label(label.into());
    }
    if let Some(devices) = snapshot.bt_devices {
        window.set_bt_devices(ModelRc::from(Rc::new(VecModel::from(devices))));
    }
    if let Some(cpu) = snapshot.cpu_percent {
        window.set_cpu_percent(i32::from(cpu.min(100)));
    }
    if let Some(ram) = snapshot.ram_percent {
        window.set_ram_percent(i32::from(ram.min(100)));
    }
    if let Some(battery) = snapshot.battery_percent {
        window.set_battery_percent(i32::from(battery.min(100)));
    }
}

fn publish_control_snapshot(
    weak_window: &slint::Weak<NotchWindow>,
    snapshot: ControlSnapshot,
) -> bool {
    let weak = weak_window.clone();
    slint::invoke_from_event_loop(move || {
        if let Some(window) = weak.upgrade() {
            apply_control_snapshot(&window, snapshot);
        }
    })
    .is_ok()
}

fn collect_wifi_status_snapshot(include_networks: bool) -> ControlSnapshot {
    let enabled = get_radio_state_sync(RadioKind::WiFi).unwrap_or(false);
    let ssid = if enabled { connected_ssid() } else { None };
    let status_label = format_wifi_status_label(enabled, ssid.as_deref());
    let networks = if include_networks {
        if enabled {
            match list_wifi_networks() {
                Ok(list) => Some(list.networks.iter().map(map_wifi_entry).collect()),
                Err(error) => {
                    eprintln!("Could not list Wi-Fi networks: {error}");
                    Some(Vec::new())
                }
            }
        } else {
            Some(Vec::new())
        }
    } else {
        None
    };
    ControlSnapshot {
        wifi_enabled: Some(enabled),
        wifi_status_label: Some(status_label),
        wifi_networks: networks,
        ..Default::default()
    }
}

fn collect_bt_snapshot(
    bt_service: &BluetoothService,
    cached_devices: &mut Vec<BtDevice>,
) -> ControlSnapshot {
    let enabled = get_radio_state_sync(RadioKind::Bluetooth).unwrap_or(false);
    let devices = if enabled {
        match bt_service.list_devices() {
            Ok(list) => {
                *cached_devices = list.clone();
                list
            }
            Err(error) => {
                eprintln!("Could not list Bluetooth devices: {error}");
                cached_devices.clone()
            }
        }
    } else {
        cached_devices.clear();
        Vec::new()
    };
    let status_label = format_bt_status_label(enabled, &devices);
    ControlSnapshot {
        bt_enabled: Some(enabled),
        bt_status_label: Some(status_label),
        bt_devices: Some(devices.iter().map(map_bt_entry).collect()),
        ..Default::default()
    }
}

fn collect_full_control_snapshot(
    cpu_sampler: &mut CpuSampler,
    bt_service: &BluetoothService,
    cached_bt_devices: &mut Vec<BtDevice>,
) -> ControlSnapshot {
    let wifi = collect_wifi_status_snapshot(false);
    let bt = collect_bt_snapshot(bt_service, cached_bt_devices);
    let battery = read_battery_status();
    let battery_percent = if battery.present {
        battery.percent.min(100)
    } else {
        100
    };
    ControlSnapshot {
        wifi_enabled: wifi.wifi_enabled,
        wifi_status_label: wifi.wifi_status_label,
        wifi_networks: None,
        bt_enabled: bt.bt_enabled,
        bt_status_label: bt.bt_status_label,
        bt_devices: bt.bt_devices,
        cpu_percent: Some(cpu_sampler.sample_percent()),
        ram_percent: Some(read_ram_usage_percent()),
        battery_percent: Some(battery_percent),
    }
}

fn spawn_control_worker(
    commands: Receiver<ControlCommand>,
    weak_window: slint::Weak<NotchWindow>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mut cpu_sampler = CpuSampler::new();
        let bt_service = BluetoothService::new(Arc::new(ControlNoopSink));
        let wifi_watcher = WifiNotificationWatcher::start(Arc::new(ControlNoopSink)).ok();
        let mut cached_bt_devices: Vec<BtDevice> = Vec::new();
        let mut active = false;

        let initial =
            collect_full_control_snapshot(&mut cpu_sampler, &bt_service, &mut cached_bt_devices);
        if publish_control_snapshot(&weak_window, initial) {
            loop {
                let command = if active {
                    match commands.recv_timeout(Duration::from_secs(2)) {
                        Ok(cmd) => cmd,
                        Err(RecvTimeoutError::Timeout) => {
                            let snapshot = collect_full_control_snapshot(
                                &mut cpu_sampler,
                                &bt_service,
                                &mut cached_bt_devices,
                            );
                            if !publish_control_snapshot(&weak_window, snapshot) {
                                break;
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match commands.recv() {
                        Ok(cmd) => cmd,
                        Err(_) => break,
                    }
                };

                match command {
                    ControlCommand::SetActive(next) => {
                        let became_active = next && !active;
                        active = next;
                        if became_active {
                            let snapshot = collect_full_control_snapshot(
                                &mut cpu_sampler,
                                &bt_service,
                                &mut cached_bt_devices,
                            );
                            if !publish_control_snapshot(&weak_window, snapshot) {
                                break;
                            }
                        }
                    }
                    ControlCommand::ToggleWifi => {
                        let current = get_radio_state_sync(RadioKind::WiFi).unwrap_or(false);
                        if let Err(error) = set_radio_state_sync(RadioKind::WiFi, !current) {
                            eprintln!("Could not toggle Wi-Fi radio: {error}");
                        }
                        let snapshot = collect_wifi_status_snapshot(true);
                        if !publish_control_snapshot(&weak_window, snapshot) {
                            break;
                        }
                    }
                    ControlCommand::ScanWifi => {
                        if let Err(error) = scan_wifi_networks() {
                            eprintln!("Could not scan Wi-Fi networks: {error}");
                        }
                        let snapshot = collect_wifi_status_snapshot(true);
                        if !publish_control_snapshot(&weak_window, snapshot) {
                            break;
                        }
                    }
                    ControlCommand::ConnectWifi(ssid) => {
                        let already_connected =
                            connected_ssid().as_deref() == Some(ssid.as_str());
                        if already_connected {
                            if let Err(error) = disconnect_wifi() {
                                eprintln!("Could not disconnect Wi-Fi '{ssid}': {error}");
                            }
                        } else if let Some(watcher) = wifi_watcher.as_ref() {
                            if let Err(error) = watcher.connect(&ssid, None) {
                                eprintln!("Could not connect Wi-Fi '{ssid}': {error}");
                            }
                        }
                        let snapshot = collect_wifi_status_snapshot(true);
                        if !publish_control_snapshot(&weak_window, snapshot) {
                            break;
                        }
                    }
                    ControlCommand::ToggleBluetooth => {
                        let current =
                            get_radio_state_sync(RadioKind::Bluetooth).unwrap_or(false);
                        if let Err(error) = set_radio_state_sync(RadioKind::Bluetooth, !current) {
                            eprintln!("Could not toggle Bluetooth radio: {error}");
                        }
                        let snapshot = collect_bt_snapshot(&bt_service, &mut cached_bt_devices);
                        if !publish_control_snapshot(&weak_window, snapshot) {
                            break;
                        }
                    }
                    ControlCommand::RefreshBluetooth => {
                        let snapshot = collect_bt_snapshot(&bt_service, &mut cached_bt_devices);
                        if !publish_control_snapshot(&weak_window, snapshot) {
                            break;
                        }
                    }
                    ControlCommand::ToggleBtDevice(address) => {
                        let currently_connected = cached_bt_devices
                            .iter()
                            .find(|d| d.id == address)
                            .is_some_and(|d| d.connected);
                        if let Err(error) = bt_service.set_connected(&address, !currently_connected)
                        {
                            eprintln!("Could not toggle Bluetooth device '{address}': {error}");
                        }
                        let snapshot = collect_bt_snapshot(&bt_service, &mut cached_bt_devices);
                        if !publish_control_snapshot(&weak_window, snapshot) {
                            break;
                        }
                    }
                    ControlCommand::Stop => break,
                }
            }
        }

        if let Some(watcher) = wifi_watcher {
            let _ = watcher.stop();
        }
        if com_ok {
            unsafe { CoUninitialize() };
        }
    })
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let window = NotchWindow::new()?;
    let notification_state = Arc::new(Mutex::new(NotificationUiState::default()));
    let notification_weak = window.as_weak();
    let event_state = Arc::clone(&notification_state);
    let notification_sink = Arc::new(SlintEventSink::new(move |event_name, payload| {
        let mut state = event_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match event_name.as_str() {
            "windows-notification-added" => {
                if let Some(notification) = parse_notification(&payload) {
                    let is_visible = notification_weak.upgrade().is_some_and(|window| {
                        window.get_expanded() && window.get_selected_tab() == 0
                    });
                    upsert_notification(&mut state, notification, !is_visible);
                }
            }
            "windows-notification-removed" => {
                if let Some(windows_id) = payload.as_u64().and_then(|id| u32::try_from(id).ok()) {
                    remove_notification_from_state(&mut state, windows_id);
                }
            }
            _ => return,
        }
        let snapshot = state.clone();
        drop(state);
        if let Some(window) = notification_weak.upgrade() {
            render_notifications(&window, &snapshot);
        }
    }));
    let notification_service = Arc::new(WindowsNotificationService::new(notification_sink));
    {
        let mut state = notification_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.access_status = "loading".into();
        render_notifications(&window, &state);
    }
    let (notification_commands_tx, notification_commands_rx) = sync_channel(8);
    let notification_worker = spawn_notification_worker(
        notification_commands_rx,
        Arc::clone(&notification_service),
        Arc::clone(&notification_state),
        window.as_weak(),
    );
    let settings = load_default_raw_settings().unwrap_or_else(|error| {
        eprintln!("Could not load notch settings: {error}");
        HashMap::new()
    });
    apply_notch_theme(&window, &settings);
    let shelf_persist = settings
        .get(SHELF_PERSIST_KEY)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let shelf_items = if shelf_persist {
        decode_shelf_items(settings.get(SHELF_ITEMS_JSON_KEY).map(String::as_str))
    } else {
        Vec::new()
    };
    let shelf_state = Arc::new(Mutex::new(ShelfUiState {
        items: shelf_items,
        previews: HashMap::new(),
        selected_ids: HashSet::new(),
        persist: shelf_persist,
        status: String::new(),
        drag_hovering: false,
    }));
    let self_drag_active = Arc::new(AtomicBool::new(false));
    {
        let state = shelf_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        render_shelf(&window, &state);
    }
    if !shelf_persist && settings.contains_key(SHELF_ITEMS_JSON_KEY) {
        if let Err(error) = update_default_raw_settings(|settings| {
            settings.remove(SHELF_ITEMS_JSON_KEY);
        }) {
            eprintln!("Could not clear disabled notch shelf persistence: {error}");
        }
    }
    let (shelf_commands_tx, shelf_commands_rx) = sync_channel(16);
    {
        let state = shelf_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let paths = state
            .items
            .iter()
            .filter_map(|item| {
                item.path
                    .as_ref()
                    .map(|path| (item.id.clone(), path.clone()))
            })
            .collect();
        let _ = shelf_commands_tx.try_send(ShelfCommand::Prune {
            paths,
            show_status: false,
        });
        for path in state.items.iter().filter_map(|item| item.path.as_ref()) {
            let _ = shelf_commands_tx.try_send(ShelfCommand::Preview(path.clone()));
        }
    }
    let drop_state = Arc::clone(&shelf_state);
    let drop_commands = shelf_commands_tx.clone();
    let drop_window = window.as_weak();
    let drop_self_drag_active = Arc::clone(&self_drag_active);
    let shelf_event_sink: Arc<dyn ethra_core::events::EventSink> =
        Arc::new(SlintEventSink::new(move |event_name, payload| {
            if drop_self_drag_active.load(Ordering::Acquire)
                && matches!(event_name.as_str(), "shelf-drag-enter" | "shelf-drag-drop")
            {
                return;
            }
            let mut state = drop_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut preview_paths = Vec::new();
            let mut changed = false;
            match event_name.as_str() {
                "shelf-drag-enter" => state.drag_hovering = true,
                "shelf-drag-leave" => state.drag_hovering = false,
                "shelf-drag-drop" => {
                    state.drag_hovering = false;
                    if let Some(paths) = payload.get("paths").and_then(Value::as_array) {
                        let paths = paths
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>();
                        preview_paths = insert_dropped_paths(&mut state, &paths);
                        changed = !preview_paths.is_empty();
                    } else if let Some(text) = payload.get("text").and_then(Value::as_str) {
                        let old_len = state.items.len();
                        insert_dropped_text(&mut state, text);
                        changed = state.items.len() != old_len;
                    }
                }
                _ => return,
            }
            if changed {
                persist_shelf_state(&state);
            }
            for path in preview_paths {
                if drop_commands.try_send(ShelfCommand::Preview(path)).is_err() {
                    state.status = "Shelf preview queue is full".into();
                }
            }
            if let Some(window) = drop_window.upgrade() {
                render_shelf(&window, &state);
                if matches!(event_name.as_str(), "shelf-drag-enter" | "shelf-drag-drop") {
                    window.set_expanded(true);
                    window.set_selected_tab(4);
                    window.invoke_select_tab(4);
                }
            }
        }));
    let time_is_24_hour = settings
        .get(TIME_FORMAT_KEY)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let cached_temperature = settings
        .get("bloom-weather-cached-temp")
        .and_then(|value| value.parse::<i32>().ok())
        .map(|temperature| {
            format_weather_temperature(
                temperature,
                settings.get("bloom-temp-unit").map(String::as_str),
            )
        });
    let cached_condition = settings
        .get("bloom-weather-cached-condition")
        .cloned()
        .unwrap_or_default();
    let cached_city = settings
        .get("bloom-weather-city")
        .cloned()
        .unwrap_or_default();
    let initial_weather_enabled = weather_enabled(&settings);
    let cached_icon = weather_icon(&cached_condition, true);
    window.set_weather_temperature(cached_temperature.unwrap_or_default().into());
    window.set_weather_condition(cached_condition.into());
    window.set_weather_city(weather_city_label(&cached_city).into());
    window.set_weather_icon(cached_icon.into());
    window.set_weather_enabled(initial_weather_enabled);
    window.set_weather_status(
        if !initial_weather_enabled {
            "Weather disabled"
        } else if settings.contains_key("bloom-weather-cached-temp") {
            "Cached"
        } else {
            "Loading"
        }
        .into(),
    );
    window.set_weather_loading(initial_weather_enabled);
    apply_visualizer_levels(&window, [0.08; 8]);
    window.set_selected_tab(initial_tab(&settings));
    let (year, month, day) = current_local_date();
    let calendar_date = Rc::new(RefCell::new(CalendarDate { year, month, day }));
    let todos = Rc::new(RefCell::new(decode_todos(
        settings.get(TODOS_KEY).map(String::as_str),
    )));
    set_calendar(&window, year, month, day);
    set_visible_todos(&window, &todos.borrow(), CalendarDate { year, month, day });
    let bounds = get_target_monitor_rect(settings.get("bloom-notch-display").map(String::as_str));
    let bottom = settings
        .get("bloom-notch-position")
        .is_some_and(|value| value.eq_ignore_ascii_case("bottom"));
    window.set_notch_bottom(bottom);

    window.window().with_winit_window(|native_window| {
        use slint::winit_030::winit::platform::windows::WindowExtWindows;
        native_window.set_skip_taskbar(true);
    });

    window.show()?;
    let shelf_worker = spawn_shelf_worker(
        shelf_commands_rx,
        Arc::clone(&shelf_state),
        window.as_weak(),
    );
    let appbar = if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
        apply_overlay_styles(hwnd);
        let monitor = windows::Win32::Foundation::RECT {
            left: bounds.x,
            top: bounds.y,
            right: bounds.x + bounds.width,
            bottom: bounds.y + bounds.height,
        };
        match NotchAppBar::register(hwnd, monitor, bottom, 0) {
            Ok(owner) => Some(owner),
            Err(error) => {
                eprintln!("Notch AppBar setup failed; keeping fallback window bounds: {error}");
                None
            }
        }
    } else {
        None
    };
    // Apply once now and again after Winit has started processing events.
    // The native position request can be ignored during initial window setup,
    // leaving the Notch centered until the next resize or user interaction.
    position_notch_window(&window, bounds, bottom);
    if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
        re_assert_topmost(hwnd);
    }
    let drop_target_owner: Rc<RefCell<Option<ethra_win32::shelf::ShelfDropTargetRegistration>>> =
        Rc::new(RefCell::new(
            hwnd_from_handle(&window.window().window_handle()).and_then(|hwnd| {
                match ethra_win32::shelf::replace_notch_drop_target(
                    hwnd,
                    Arc::clone(&shelf_event_sink),
                ) {
                    Ok(owner) => Some(owner),
                    Err(error) => {
                        eprintln!("Notch Shelf drop target setup failed: {error}");
                        None
                    }
                }
            }),
        ));
    let startup_position_timer = Timer::default();
    let startup_position_window = window.as_weak();
    let startup_drop_target_owner = Rc::clone(&drop_target_owner);
    let startup_shelf_event_sink = Arc::clone(&shelf_event_sink);
    startup_position_timer.start(TimerMode::SingleShot, Duration::from_millis(100), move || {
        if let Some(window) = startup_position_window.upgrade() {
            position_notch_window(&window, bounds, bottom);
            if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
                apply_overlay_styles(hwnd);
                if let Some(mut previous) = startup_drop_target_owner.borrow_mut().take() {
                    if let Err(error) = previous.stop() {
                        eprintln!("Could not revoke previous Notch Shelf drop target: {error}");
                    }
                }
                match ethra_win32::shelf::replace_notch_drop_target(
                    hwnd,
                    Arc::clone(&startup_shelf_event_sink),
                ) {
                    Ok(owner) => {
                        *startup_drop_target_owner.borrow_mut() = Some(owner);
                    }
                    Err(error) => {
                        eprintln!("Notch Shelf drop target setup failed: {error}");
                    }
                }
            }
        }
    });

    let (media_command_tx, media_command_rx) = sync_channel::<MediaCommand>(16);
    let media_worker = spawn_media_worker(media_command_rx, window.as_weak());
    let (control_commands_tx, control_commands_rx) = sync_channel::<ControlCommand>(32);
    let levels = notch_levels::start(&window);
    let control_worker = spawn_control_worker(control_commands_rx, window.as_weak());
    send_control_command(
        &control_commands_tx,
        ControlCommand::SetActive(should_control_poll_be_active(
            window.get_expanded(),
            window.get_hover_active(),
            window.get_selected_tab(),
        )),
    );
    let morph_transition: Rc<RefCell<NotchMorphTransitionState>> = Rc::new(RefCell::new(None));
    let tab_switch_transition: Rc<RefCell<Option<TabSwitchTransition>>> =
        Rc::new(RefCell::new(None));
    let visibility_transition: Rc<RefCell<Option<VisibilityTransition>>> =
        Rc::new(RefCell::new(None));
    let morph_timer = Timer::default();
    {
        let transition = Rc::clone(&morph_transition);
        let tab_transition = Rc::clone(&tab_switch_transition);
        let vis_transition = Rc::clone(&visibility_transition);
        let weak = window.as_weak();
        let morph_shelf_state = Arc::clone(&shelf_state);
        let morph_self_drag_active = Arc::clone(&self_drag_active);
        let previews = Arc::clone(&notification_state);
        let mut displayed_until = None;
        let mut left_button_was_down = false;
        morph_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let left_button_is_down = unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) } < 0;
            let drag_active = is_shelf_drag_active(&morph_self_drag_active, &morph_shelf_state);
            if let Some(window) = weak.upgrade() {
                if notch_preview::sync_preview(&window, &previews, &mut displayed_until, drag_active) {
                    *vis_transition.borrow_mut() = None;
                    begin_notch_morph(&window, &transition, false, window.get_selected_tab());
                }
            }
            let outside_click = left_button_is_down
                && !left_button_was_down
                && weak.upgrade().is_some_and(|window| {
                    should_dismiss_notch_on_outside_click(
                        window.get_pinned(),
                        drag_active,
                        window.get_expanded(),
                        window.get_hover_active(),
                        cursor_is_within_notch(&window, bounds, bottom),
                    )
                });
            left_button_was_down = left_button_is_down;

            let tab_anim = *tab_transition.borrow();
            if let Some(tab_anim) = tab_anim {
                if let Some(window) = weak.upgrade() {
                    let progress = (tab_anim.started.elapsed().as_secs_f32()
                        / TAB_SWITCH_DURATION.as_secs_f32())
                    .clamp(0.0, 1.0);
                    let eased = ease_out_cubic(progress);
                    window.set_tab_content_opacity(eased);
                    window.set_tab_content_offset_x(
                        tab_anim.direction * TAB_SWITCH_SLIDE_PX * (1.0 - eased),
                    );
                    if progress >= 1.0 {
                        window.set_tab_content_opacity(1.0);
                        window.set_tab_content_offset_x(0.0);
                        *tab_transition.borrow_mut() = None;
                    }
                }
            }

            let active = *transition.borrow();
            let Some(active) = active else {
                if outside_click {
                    if let Some(window) = weak.upgrade() {
                        *vis_transition.borrow_mut() = None;
                        window.set_expanded(false);
                        window.set_hover_active(false);
                        begin_notch_morph(&window, &transition, window.get_hover_active(), window.get_selected_tab());
                    }
                } else {
                    let vis_anim = *vis_transition.borrow();
                    if let Some(vis_anim) = vis_anim {
                        if let Some(window) = weak.upgrade() {
                            if window.get_expanded() || window.get_hover_active() {
                                window.set_visibility_progress(1.0);
                                *vis_transition.borrow_mut() = None;
                            } else {
                                let progress = (vis_anim.started.elapsed().as_secs_f32()
                                    / VISIBILITY_TRANSITION_DURATION.as_secs_f32())
                                .clamp(0.0, 1.0);
                                let eased = smoothstep_progress(progress);
                                let interpolate = |from: u32, to: u32| {
                                    (from as f32 + (to as f32 - from as f32) * eased).round() as u32
                                };
                                let (width, height) = (
                                    interpolate(vis_anim.start.0, vis_anim.target.0),
                                    interpolate(vis_anim.start.1, vis_anim.target.1),
                                );
                                let vis_progress = vis_anim.progress_start
                                    + (vis_anim.progress_target - vis_anim.progress_start) * eased;
                                window.set_visibility_progress(vis_progress.clamp(0.0, 1.0));
                                set_notch_window_bounds(&window, bounds, width, height, bottom);
                                if progress >= 1.0 {
                                    window.set_visibility_progress(vis_anim.progress_target);
                                    *vis_transition.borrow_mut() = None;
                                }
                            }
                        }
                    } else if let Some(window) = weak.upgrade() {
                        if !(window.get_expanded() || window.get_hover_active()) {
                            let expected = notch_window_size_for_window(
                                &window,
                                false,
                                window.get_selected_tab(),
                            );
                            let current = window.window().size();
                            if (current.width, current.height) != expected {
                                set_notch_window_bounds(
                                    &window,
                                    bounds,
                                    expected.0,
                                    expected.1,
                                    bottom,
                                );
                            }
                        }
                    }
                }
                return;
            };
            *vis_transition.borrow_mut() = None;
            let Some(window) = weak.upgrade() else {
                return;
            };
            if outside_click {
                window.set_expanded(false);
                window.set_hover_active(false);
                begin_notch_morph(&window, &transition, window.get_hover_active(), window.get_selected_tab());
                return;
            }
            let progress = (active.started.elapsed().as_secs_f32()
                / NOTCH_MORPH_DURATION.as_secs_f32())
                .clamp(0.0, 1.0);
            let eased = smoothstep_progress(progress);
            let interpolate = |from: u32, to: u32| {
                (from as f32 + (to as f32 - from as f32) * eased).round() as u32
            };
            let (width, height) = (
                interpolate(active.start.0, active.target.0),
                interpolate(active.start.1, active.target.1),
            );
            let panel_opacity = active.panel_opacity_start
                + (active.panel_opacity_target - active.panel_opacity_start) * eased;
            window.set_panel_content_opacity(panel_opacity.clamp(0.0, 1.0));
            let shell_progress = active.shell_progress_start
                + (active.shell_progress_target - active.shell_progress_start) * eased;
            window.set_shell_open_progress(shell_progress.clamp(0.0, 1.0));
            let vis_progress = active.visibility_progress_start
                + (active.visibility_progress_target - active.visibility_progress_start) * eased;
            window.set_visibility_progress(vis_progress.clamp(0.0, 1.0));
            set_notch_window_bounds(&window, bounds, width, height, bottom);
            if progress >= 1.0 {
                let is_open = active.shell_progress_target > 0.0;
                window.set_panel_content_opacity(if is_open { 1.0 } else { 0.0 });
                window.set_shell_open_progress(active.shell_progress_target);
                window.set_visibility_progress(active.visibility_progress_target);
                window.set_panel_content_visible(is_open);
                *transition.borrow_mut() = None;
            }
        });
    }
    let _morph_timer = morph_timer;
    let initial_visibility_mode =
        NotchVisibilityMode::from_setting(settings.get(NOTCH_MODE_KEY).map(String::as_str));
    let visibility_timer = Timer::default();
    {
        let weak = window.as_weak();
        let transition = Rc::clone(&morph_transition);
        let vis_transition = Rc::clone(&visibility_transition);
        let vis_shelf_state = Arc::clone(&shelf_state);
        let vis_self_drag_active = Arc::clone(&self_drag_active);
        let mut cached_mode = initial_visibility_mode;
        let power_previews = Arc::clone(&notification_state);
        let mut power = notch_power::PowerWatcher::default();
        let _ = power.poll();
        let mut settings_refresh_ticks = 0u8;
        let mut overlap_streak = 0u8;
        let mut shell_visibility = ethra_win32::window::ShellVisibilityGuard::default();
        visibility_timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
                shell_visibility.tick(hwnd);
            }
            settings_refresh_ticks = settings_refresh_ticks.wrapping_add(1);
            if settings_refresh_ticks.is_multiple_of(4) {
                if let Some(preview) = power.poll() {
                    power_previews.lock().unwrap_or_else(|err| err.into_inner()).preview = Some(preview);
                }
            }
            if settings_refresh_ticks.is_multiple_of(8) {
                if let Ok(fresh_settings) = load_default_raw_settings() {
                    cached_mode = NotchVisibilityMode::from_setting(
                        fresh_settings.get(NOTCH_MODE_KEY).map(String::as_str),
                    );
                }
            }

            let is_open = window.get_expanded()
                || window.get_preview_active()
                || window.get_hover_active()
                || window.get_pinned()
                || is_shelf_drag_active(&vis_self_drag_active, &vis_shelf_state);
            if is_open {
                overlap_streak = 0;
                return;
            }

            let should_hide = match cached_mode {
                NotchVisibilityMode::Always => {
                    overlap_streak = 0;
                    false
                }
                NotchVisibilityMode::Peek => true,
                NotchVisibilityMode::Smart => {
                    let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) else {
                        return;
                    };
                    let idle_width = idle_shell_width(
                        window.get_media_is_playing(),
                        window.get_shelf_items().row_count() > 0,
                        window.get_notification_unread_count() > 0,
                    );
                    let (left, top) = notch_window_position(
                        bounds,
                        idle_width as i32,
                        IDLE_WINDOW_HEIGHT as i32,
                        bottom,
                    );
                    let body_top = if bottom {
                        top + (IDLE_WINDOW_HEIGHT as i32 - IDLE_BODY_HEIGHT)
                    } else {
                        top
                    };
                    let notch_rect = (
                        left + 12,
                        body_top,
                        left + idle_width as i32 - 12,
                        body_top + IDLE_BODY_HEIGHT,
                    );
                    if is_notch_overlapped_by_other_window(hwnd, notch_rect, bounds) {
                        overlap_streak = overlap_streak.saturating_add(1);
                        overlap_streak >= 2
                    } else {
                        overlap_streak = 0;
                        false
                    }
                }
            };

            if should_hide != window.get_notch_hidden() {
                window.set_notch_hidden(should_hide);
                if transition.borrow().is_none() {
                    let size = window.window().size();
                    let target = if should_hide {
                        (160, 14)
                    } else {
                        (
                            idle_shell_width(
                                window.get_media_is_playing(),
                                window.get_shelf_items().row_count() > 0,
                                window.get_notification_unread_count() > 0,
                            ),
                            IDLE_WINDOW_HEIGHT,
                        )
                    };
                    *vis_transition.borrow_mut() = Some(VisibilityTransition {
                        start: (size.width, size.height),
                        target,
                        started: Instant::now(),
                        progress_start: window.get_visibility_progress().clamp(0.0, 1.0),
                        progress_target: if should_hide { 0.0 } else { 1.0 },
                    });
                }
            }
        });
    }
    let _visibility_timer = visibility_timer;
    let hover_transition = Rc::clone(&morph_transition);
    let hover_weak = window.as_weak();
    let hover_commands = media_command_tx.clone();
    let hover_control_commands = control_commands_tx.clone();
    let hover_shelf_state = Arc::clone(&shelf_state);
    let hover_self_drag_active = Arc::clone(&self_drag_active);
    let hover_leave_timer = Rc::new(Timer::default());
    let callback_leave_timer = Rc::clone(&hover_leave_timer);
    let callback_transition = Rc::clone(&morph_transition);
    let callback_commands = media_command_tx.clone();
    let callback_control_commands = control_commands_tx.clone();
    let callback_weak = window.as_weak();
    let callback_shelf_state = Arc::clone(&shelf_state);
    let callback_self_drag_active = Arc::clone(&self_drag_active);
    window.on_hover_changed(move |hovered| {
        if hovered {
            callback_leave_timer.stop();
            if let Some(window) = callback_weak.upgrade() {
                window.set_hover_active(true);
                begin_notch_morph(
                    &window,
                    &callback_transition,
                    true,
                    window.get_selected_tab(),
                );
                send_media_command(
                    &callback_commands,
                    MediaCommand::SetVisualizerActive(should_visualizer_be_active(
                        window.get_expanded(),
                        true,
                        window.get_selected_tab(),
                    )),
                );
                send_control_command(
                    &callback_control_commands,
                    ControlCommand::SetActive(should_control_poll_be_active(
                        window.get_expanded(),
                        true,
                        window.get_selected_tab(),
                    )),
                );
            }
        } else {
            if callback_weak
                .upgrade()
                .is_some_and(|window| window.get_pinned())
                || is_shelf_drag_active(&callback_self_drag_active, &callback_shelf_state)
            {
                return;
            }
            let weak = hover_weak.clone();
            let transition = Rc::clone(&hover_transition);
            let commands = hover_commands.clone();
            let control_commands = hover_control_commands.clone();
            let leave_shelf_state = Arc::clone(&hover_shelf_state);
            let leave_self_drag_active = Arc::clone(&hover_self_drag_active);
            callback_leave_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(140),
                move || {
                    if let Some(window) = weak.upgrade() {
                        if window.get_pinned()
                            || is_shelf_drag_active(&leave_self_drag_active, &leave_shelf_state)
                        {
                            return;
                        }
                        let still_inside = cursor_is_within_notch(&window, bounds, bottom);
                        window.set_hover_active(still_inside);
                        begin_notch_morph(
                            &window,
                            &transition,
                            still_inside || window.get_expanded(),
                            window.get_selected_tab(),
                        );
                        send_media_command(
                            &commands,
                            MediaCommand::SetVisualizerActive(should_visualizer_be_active(
                                window.get_expanded(),
                                still_inside,
                                window.get_selected_tab(),
                            )),
                        );
                        send_control_command(
                            &control_commands,
                            ControlCommand::SetActive(should_control_poll_be_active(
                                window.get_expanded(),
                                still_inside,
                                window.get_selected_tab(),
                            )),
                        );
                    }
                },
            );
        }
    });
    window.on_toggle_expanded({
        let commands = media_command_tx.clone();
        let control_commands = control_commands_tx.clone();
        let weak = window.as_weak();
        let notification_state = Arc::clone(&notification_state);
        let transition = Rc::clone(&morph_transition);
        let leave_timer = Rc::clone(&hover_leave_timer);
        move || {
            if let Some(window) = weak.upgrade() {
                leave_timer.stop();
                if !window.get_expanded() {
                    window.set_hover_active(false);
                    window.set_pinned(false);
                }
                begin_notch_morph(
                    &window,
                    &transition,
                    window.get_expanded() || window.get_hover_active(),
                    window.get_selected_tab(),
                );
                send_media_command(
                    &commands,
                    MediaCommand::SetVisualizerActive(
                        should_visualizer_be_active(
                            window.get_expanded(),
                            window.get_hover_active(),
                            window.get_selected_tab(),
                        ),
                    ),
                );
                send_control_command(
                    &control_commands,
                    ControlCommand::SetActive(should_control_poll_be_active(
                        window.get_expanded(),
                        window.get_hover_active(),
                        window.get_selected_tab(),
                    )),
                );
                if window.get_expanded() && window.get_selected_tab() == 0 {
                    let mut state = notification_state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.unread_ids.clear();
                    render_notifications(&window, &state);
                }
            }
        }
    });

    window.on_toggle_pin({
        let commands = media_command_tx.clone();
        let control_commands = control_commands_tx.clone();
        let weak = window.as_weak();
        let transition = Rc::clone(&morph_transition);
        let leave_timer = Rc::clone(&hover_leave_timer);
        move || {
            if let Some(window) = weak.upgrade() {
                if window.get_pinned() {
                    leave_timer.stop();
                    window.set_expanded(true);
                }
                let is_open =
                    window.get_pinned() || window.get_expanded() || window.get_hover_active();
                begin_notch_morph(&window, &transition, is_open, window.get_selected_tab());
                send_media_command(
                    &commands,
                    MediaCommand::SetVisualizerActive(should_visualizer_be_active(
                        window.get_expanded(),
                        window.get_hover_active(),
                        window.get_selected_tab(),
                    )),
                );
                send_control_command(
                    &control_commands,
                    ControlCommand::SetActive(should_control_poll_be_active(
                        window.get_expanded(),
                        window.get_hover_active(),
                        window.get_selected_tab(),
                    )),
                );
            }
        }
    });

    window.on_focus_requested({
        let commands = media_command_tx.clone();
        let control_commands = control_commands_tx.clone();
        let weak = window.as_weak();
        let transition = Rc::clone(&morph_transition);
        let leave_timer = Rc::clone(&hover_leave_timer);
        move || {
            leave_timer.stop();
            if let Some(window) = weak.upgrade() {
                window.set_expanded(true);
                begin_notch_morph(&window, &transition, true, window.get_selected_tab());
                send_media_command(
                    &commands,
                    MediaCommand::SetVisualizerActive(should_visualizer_be_active(
                        true,
                        window.get_hover_active(),
                        window.get_selected_tab(),
                    )),
                );
                send_control_command(
                    &control_commands,
                    ControlCommand::SetActive(should_control_poll_be_active(
                        true,
                        window.get_hover_active(),
                        window.get_selected_tab(),
                    )),
                );
            }
        }
    });

    window.on_select_tab({
        let commands = media_command_tx.clone();
        let control_commands = control_commands_tx.clone();
        let weak = window.as_weak();
        let notification_state = Arc::clone(&notification_state);
        let transition = Rc::clone(&morph_transition);
        let tab_transition = Rc::clone(&tab_switch_transition);
        move |tab| {
            persist_last_tab(tab);
            if let Some(window) = weak.upgrade() {
                let is_open = window.get_expanded() || window.get_hover_active();
                if is_open {
                    let direction = if window.get_tab_switch_direction() < 0 {
                        -1.0
                    } else {
                        1.0
                    };
                    window.set_tab_content_opacity(0.0);
                    window.set_tab_content_offset_x(direction * TAB_SWITCH_SLIDE_PX);
                    *tab_transition.borrow_mut() = Some(TabSwitchTransition {
                        started: Instant::now(),
                        direction,
                    });
                }
                begin_notch_morph(&window, &transition, is_open, tab);
                send_media_command(
                    &commands,
                    MediaCommand::SetVisualizerActive(should_visualizer_be_active(
                        window.get_expanded(),
                        window.get_hover_active(),
                        tab,
                    )),
                );
                send_control_command(
                    &control_commands,
                    ControlCommand::SetActive(should_control_poll_be_active(
                        window.get_expanded(),
                        window.get_hover_active(),
                        tab,
                    )),
                );
                if window.get_expanded() && tab == 0 {
                    let mut state = notification_state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.unread_ids.clear();
                    render_notifications(&window, &state);
                }
            }
        }
    });

    window.on_request_notification_access({
        let service = Arc::clone(&notification_service);
        let state = Arc::clone(&notification_state);
        let commands = notification_commands_tx.clone();
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                trigger_notification_access_request(&window, &service, &state, &commands);
            }
        }
    });
    window.on_open_quick_settings(|| {
        if let Err(error) = ethra_win32::notifications::open_quick_settings() {
            eprintln!("Could not open Windows Quick Settings: {error}");
        }
    });
    window.on_open_projection_picker(|| {
        if let Err(error) = ethra_win32::notifications::open_projection_picker() {
            eprintln!("Could not open Windows projection picker: {error}");
        }
    });
    window.on_open_action_center({
        let state = Arc::clone(&notification_state);
        let weak = window.as_weak();
        move || {
            if let Err(error) = open_action_center() {
                eprintln!("Could not open Windows Action Center: {error}");
            }
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.unread_ids.clear();
            if let Some(window) = weak.upgrade() {
                render_notifications(&window, &state);
            }
        }
    });
    window.on_clear_notifications({
        let commands = notification_commands_tx.clone();
        let state = Arc::clone(&notification_state);
        let weak = window.as_weak();
        move || {
            let _ = commands.try_send(NotificationCommand::Clear);
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.notifications.clear();
            state.reconcile_preview(Instant::now());
            state.unread_ids.clear();
            if let Some(window) = weak.upgrade() {
                render_notifications(&window, &state);
            }
        }
    });
    window.on_remove_notification({
        let commands = notification_commands_tx.clone();
        let state = Arc::clone(&notification_state);
        let weak = window.as_weak();
        move |windows_id| {
            if windows_id < 0 {
                return;
            }
            let windows_id = windows_id as u32;
            let _ = commands.try_send(NotificationCommand::Remove(windows_id));
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remove_notification_from_state(&mut state, windows_id);
            if let Some(window) = weak.upgrade() {
                render_notifications(&window, &state);
            }
        }
    });
    window.on_open_notification_app({
        let commands = notification_commands_tx.clone();
        let state = Arc::clone(&notification_state);
        let weak = window.as_weak();
        move |app_id| {
            let _ = commands.try_send(NotificationCommand::Open(app_id.to_string()));
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let read_ids: Vec<String> = state
                .notifications
                .iter()
                .filter(|item| item.app_id == app_id.as_str())
                .map(|item| item.id.clone())
                .collect();
            for id in read_ids {
                state.unread_ids.remove(&id);
            }
            if let Some(window) = weak.upgrade() {
                render_notifications(&window, &state);
            }
        }
    });
    window.on_mark_notifications_read({
        let state = Arc::clone(&notification_state);
        let weak = window.as_weak();
        move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.unread_ids.clear();
            if let Some(window) = weak.upgrade() {
                render_notifications(&window, &state);
            }
        }
    });

    window.on_toggle_shelf_persist({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.persist = !state.persist;
            persist_shelf_state(&state);
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_open_shelf_item({
        let commands = shelf_commands_tx.clone();
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move |id| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(item) = state.items.iter().find(|item| item.id == id.as_str()) {
                let command = if item.kind == "text" {
                    item.text.clone().map(ShelfCommand::Copy)
                } else {
                    item.path.clone().map(ShelfCommand::Open)
                };
                if let Some(command) = command {
                    if commands.try_send(command).is_err() {
                        state.status = "Shelf is busy; try again".into();
                    }
                }
            }
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_remove_shelf_item({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move |id| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.items.retain(|item| item.id != id.as_str());
            state.selected_ids.remove(id.as_str());
            let live_paths: HashSet<String> = state
                .items
                .iter()
                .filter_map(|item| item.path.clone())
                .collect();
            state.previews.retain(|path, _| live_paths.contains(path));
            persist_shelf_state(&state);
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_clear_shelf({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.items.clear();
            state.previews.clear();
            state.selected_ids.clear();
            persist_shelf_state(&state);
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_select_shelf_item({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move |id| {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !state.selected_ids.remove(id.as_str())
                && state.items.iter().any(|item| item.id == id.as_str())
            {
                state.selected_ids.insert(id.to_string());
            }
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_select_all_shelf({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let all_ids = state
                .items
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>();
            state.selected_ids.extend(all_ids);
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_clear_shelf_selection({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.selected_ids.clear();
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_remove_selected_shelf({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move || {
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let selected = state.selected_ids.clone();
            state.items.retain(|item| !selected.contains(&item.id));
            state.selected_ids.clear();
            let live_paths: HashSet<String> = state
                .items
                .iter()
                .filter_map(|item| item.path.clone())
                .collect();
            state.previews.retain(|path, _| live_paths.contains(path));
            persist_shelf_state(&state);
            if let Some(window) = weak.upgrade() {
                render_shelf(&window, &state);
            }
        }
    });
    window.on_prune_shelf({
        let commands = shelf_commands_tx.clone();
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        move || {
            let paths = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .items
                .iter()
                .filter_map(|item| {
                    item.path
                        .as_ref()
                        .map(|path| (item.id.clone(), path.clone()))
                })
                .collect();
            if commands
                .try_send(ShelfCommand::Prune {
                    paths,
                    show_status: true,
                })
                .is_err()
            {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.status = "Shelf is busy; try again".into();
                if let Some(window) = weak.upgrade() {
                    render_shelf(&window, &state);
                }
            }
        }
    });
    window.on_begin_shelf_drag({
        let state = Arc::clone(&shelf_state);
        let weak = window.as_weak();
        let self_drag_active = Arc::clone(&self_drag_active);
        move |id| {
            let paths = {
                let state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.selected_ids.contains(id.as_str()) {
                    let selected_paths = state
                        .items
                        .iter()
                        .filter(|item| {
                            item.kind == "file" && state.selected_ids.contains(&item.id)
                        })
                        .filter_map(|item| item.path.clone())
                        .collect::<Vec<_>>();
                    if !selected_paths.is_empty() {
                        selected_paths
                    } else {
                        state
                            .items
                            .iter()
                            .find(|item| item.id == id.as_str() && item.kind == "file")
                            .and_then(|item| item.path.clone())
                            .into_iter()
                            .collect()
                    }
                } else {
                    state
                        .items
                        .iter()
                        .find(|item| item.id == id.as_str() && item.kind == "file")
                        .and_then(|item| item.path.clone())
                        .into_iter()
                        .collect()
                }
            };
            if paths.is_empty() {
                return;
            }
            let Some(window) = weak.upgrade() else { return };
            self_drag_active.store(true, Ordering::Release);
            let _drag_guard = AtomicBoolResetGuard(Arc::clone(&self_drag_active));
            let result = hwnd_from_handle(&window.window().window_handle())
                .ok_or_else(|| "Notch window handle is unavailable".to_owned())
                .and_then(|hwnd| ethra_win32::shelf::start_file_drag(hwnd, &paths));
            let mut state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match result {
                Ok(_) => state.status.clear(),
                Err(error) => state.status = format!("Could not start file drag: {error}"),
            }
            render_shelf(&window, &state);
        }
    });

    let (weather_refresh_tx, weather_refresh_rx) = sync_channel::<()>(1);
    spawn_weather_worker(weather_refresh_rx, window.as_weak());
    window.on_media_play_pause({
        let commands = media_command_tx.clone();
        move || send_media_command(&commands, MediaCommand::PlayPause)
    });
    window.on_media_previous({
        let commands = media_command_tx.clone();
        move || send_media_command(&commands, MediaCommand::Previous)
    });
    window.on_media_next({
        let commands = media_command_tx.clone();
        move || send_media_command(&commands, MediaCommand::Next)
    });
    window.on_media_seek({
        let commands = media_command_tx.clone();
        let weak = window.as_weak();
        move |fraction| {
            if let Some(window) = weak.upgrade() {
                let duration = i64::from(window.get_media_duration_ms().max(0));
                let position_ms =
                    (f64::from(fraction.clamp(0.0, 1.0)) * duration as f64).round() as i64;
                send_media_command(&commands, MediaCommand::SeekTo(position_ms));
            }
        }
    });
    window.on_media_select_source({
        let commands = media_command_tx.clone();
        move |source_id| {
            send_media_command(&commands, MediaCommand::SelectSource(source_id.to_string()))
        }
    });
    window.on_toggle_wifi({
        let commands = control_commands_tx.clone();
        move || send_control_command(&commands, ControlCommand::ToggleWifi)
    });
    window.on_scan_wifi({
        let commands = control_commands_tx.clone();
        move || send_control_command(&commands, ControlCommand::ScanWifi)
    });
    window.on_connect_wifi({
        let commands = control_commands_tx.clone();
        move |ssid| send_control_command(&commands, ControlCommand::ConnectWifi(ssid.to_string()))
    });
    window.on_toggle_bluetooth({
        let commands = control_commands_tx.clone();
        move || send_control_command(&commands, ControlCommand::ToggleBluetooth)
    });
    window.on_refresh_bluetooth({
        let commands = control_commands_tx.clone();
        move || send_control_command(&commands, ControlCommand::RefreshBluetooth)
    });
    window.on_toggle_bt_device({
        let commands = control_commands_tx.clone();
        move |address| {
            send_control_command(&commands, ControlCommand::ToggleBtDevice(address.to_string()))
        }
    });
    window.on_refresh_weather({
        let refresh = weather_refresh_tx.clone();
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                if !window.get_weather_enabled() {
                    return;
                }
                window.set_weather_loading(true);
                window.set_weather_status("Refreshing".into());
                let _ = refresh.try_send(());
            }
        }
    });

    window.on_previous_month({
        let weak = window.as_weak();
        let calendar_date = Rc::clone(&calendar_date);
        let todos = Rc::clone(&todos);
        move || {
            if let Some(window) = weak.upgrade() {
                let date = {
                    let mut date = calendar_date.borrow_mut();
                    date.shift_month(-1);
                    *date
                };
                set_calendar(&window, date.year, date.month, date.day);
                set_visible_todos(&window, &todos.borrow(), date);
            }
        }
    });

    window.on_next_month({
        let weak = window.as_weak();
        let calendar_date = Rc::clone(&calendar_date);
        let todos = Rc::clone(&todos);
        move || {
            if let Some(window) = weak.upgrade() {
                let date = {
                    let mut date = calendar_date.borrow_mut();
                    date.shift_month(1);
                    *date
                };
                set_calendar(&window, date.year, date.month, date.day);
                set_visible_todos(&window, &todos.borrow(), date);
            }
        }
    });

    window.on_select_calendar_day({
        let weak = window.as_weak();
        let calendar_date = Rc::clone(&calendar_date);
        let todos = Rc::clone(&todos);
        move |selected_day| {
            if let Some(window) = weak.upgrade() {
                let date = {
                    let mut date = calendar_date.borrow_mut();
                    date.select_day(selected_day);
                    *date
                };
                set_calendar(&window, date.year, date.month, date.day);
                set_visible_todos(&window, &todos.borrow(), date);
            }
        }
    });

    window.on_add_calendar_todo({
        let weak = window.as_weak();
        let calendar_date = Rc::clone(&calendar_date);
        let todos = Rc::clone(&todos);
        move |text| {
            if let Some(window) = weak.upgrade() {
                let date = *calendar_date.borrow();
                let mut items = todos.borrow_mut();
                if add_todo(&mut items, text.as_str(), date) {
                    persist_todos(&items);
                    set_visible_todos(&window, &items, date);
                }
            }
        }
    });

    window.on_toggle_calendar_todo({
        let weak = window.as_weak();
        let calendar_date = Rc::clone(&calendar_date);
        let todos = Rc::clone(&todos);
        move |id| {
            if let Some(window) = weak.upgrade() {
                let date = *calendar_date.borrow();
                let mut items = todos.borrow_mut();
                if toggle_todo(&mut items, id.as_str()) {
                    persist_todos(&items);
                    set_visible_todos(&window, &items, date);
                }
            }
        }
    });

    window.on_delete_calendar_todo({
        let weak = window.as_weak();
        let calendar_date = Rc::clone(&calendar_date);
        let todos = Rc::clone(&todos);
        move |id| {
            if let Some(window) = weak.upgrade() {
                let date = *calendar_date.borrow();
                let mut items = todos.borrow_mut();
                if delete_todo(&mut items, id.as_str()) {
                    persist_todos(&items);
                    set_visible_todos(&window, &items, date);
                }
            }
        }
    });

    window.set_calendar_clock_label(format_clock(time_is_24_hour).into());
    window.set_idle_date_label(local_idle_date().into());
    let clock = Timer::default();
    let weak = window.as_weak();
    clock.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(window) = weak.upgrade() {
            window.set_calendar_clock_label(format_clock(time_is_24_hour).into());
            window.set_idle_date_label(local_idle_date().into());
        }
    });

    let device_previews = Arc::clone(&notification_state);
    let devices = ethra_win32::notch_devices::DeviceMonitors::start(move |source, name, connected| {
        let title = if connected { "Device connected" } else { "Device disconnected" };
        let preview = notch_preview::Preview::new(None, source, title, name, Instant::now());
        device_previews.lock().unwrap_or_else(|err| err.into_inner()).preview = Some(preview);
    });
    let result = slint::run_event_loop();
    drop(devices);
    levels.stop();
    if let Some(mut owner) = drop_target_owner.borrow_mut().take() {
        if let Err(error) = owner.stop() {
            eprintln!("Could not revoke Notch Shelf drop target: {error}");
        }
    }
    let _ = shelf_commands_tx.send(ShelfCommand::Stop);
    if shelf_worker.join().is_err() {
        eprintln!("Shelf worker panicked");
    }
    let _ = notification_commands_tx.send(NotificationCommand::Stop);
    if notification_worker.join().is_err() {
        eprintln!("Windows notification worker panicked");
    }
    if let Err(error) = notification_service.stop_listener() {
        eprintln!("Could not stop Windows notification listener: {error}");
    }
    let _ = control_commands_tx.send(ControlCommand::Stop);
    if control_worker.join().is_err() {
        eprintln!("Control worker panicked");
    }
    let _ = media_command_tx.try_send(MediaCommand::Stop);
    let _ = media_worker.join();
    drop(appbar);
    result?;
    Ok(())
}

pub(crate) fn current_local_date() -> (i32, u32, i32) {
    let local_time = unsafe { GetLocalTime() };
    (
        i32::from(local_time.wYear),
        u32::from(local_time.wMonth),
        i32::from(local_time.wDay),
    )
}

#[cfg(test)]
mod calendar_tests {
    use super::*;

    #[test]
    fn idle_date_uses_compact_english_weekday_and_month_names() {
        assert_eq!(format_idle_date(4, 17, 12), "Thu, 17 Dec");
        assert_eq!(format_idle_date(0, 1, 1), "Sun, 1 Jan");
        assert_eq!(format_idle_date(7, 1, 13), "?, 1 ?");
    }

    #[test]
    fn visualizer_follows_media_tab_visibility() {
        assert!(!should_visualizer_be_active(false, false, 2));
        assert!(should_visualizer_be_active(false, true, 2));
        assert!(should_visualizer_be_active(true, false, 2));
        assert!(!should_visualizer_be_active(false, true, 1));
    }

    #[test]
    fn cursor_containment_uses_half_open_window_bounds() {
        assert!(point_is_within_rect(10, 20, 10, 20, 30, 40));
        assert!(point_is_within_rect(29, 39, 10, 20, 30, 40));
        assert!(!point_is_within_rect(30, 30, 10, 20, 30, 40));
        assert!(!point_is_within_rect(9, 30, 10, 20, 30, 40));
    }

    #[test]
    fn cursor_in_expanding_panel_target_remains_inside_during_morph() {
        let idle = (400, 0, 600, 40);
        let open = (270, 0, 730, 220);
        assert!(point_is_within_any_rect(300, 120, &[idle, open]));
        assert!(point_is_within_any_rect(500, 20, &[idle, open]));
        assert!(!point_is_within_any_rect(250, 120, &[idle, open]));
    }

    #[test]
    fn february_obeys_gregorian_leap_year_rules() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
    }

    #[test]
    fn month_grid_starts_on_monday_and_has_six_rows() {
        let days = month_grid(2026, 12);
        assert_eq!(days.len(), 42);
        assert_eq!(days[0], 0);
        assert_eq!(days[1], 1);
        assert_eq!(days[31], 31);
    }

    #[test]
    fn month_navigation_and_selection_share_calendar_state() {
        let mut date = CalendarDate {
            year: 2026,
            month: 12,
            day: 12,
        };

        date.select_day(25);
        date.shift_month(-1);
        assert_eq!(
            date,
            CalendarDate {
                year: 2026,
                month: 11,
                day: 25
            }
        );
        date.shift_month(1);
        assert_eq!(
            date,
            CalendarDate {
                year: 2026,
                month: 12,
                day: 25
            }
        );
    }

    #[test]
    fn month_navigation_clamps_day_and_crosses_year_boundaries() {
        let mut date = CalendarDate {
            year: 2026,
            month: 1,
            day: 31,
        };

        date.shift_month(-1);
        assert_eq!(
            date,
            CalendarDate {
                year: 2025,
                month: 12,
                day: 31
            }
        );
        date.shift_month(1);
        assert_eq!(
            date,
            CalendarDate {
                year: 2026,
                month: 1,
                day: 31
            }
        );
    }

    #[test]
    fn baseline_holidays_are_available_for_indonesian_calendar() {
        assert_eq!(holiday(2026, 12, 25), "Hari Raya Natal");
        assert_eq!(holiday(2026, 12, 1), "");
    }

    #[test]
    fn default_tabs_map_dashboard_media_and_shelf_to_legacy_indices() {
        assert_eq!(default_tab_from_setting(Some("0")), 0);
        assert_eq!(default_tab_from_setting(Some("1")), 2);
        assert_eq!(default_tab_from_setting(Some("2")), 4);
        assert_eq!(default_tab_from_setting(Some("invalid")), 0);
    }

    #[test]
    fn remembered_tab_takes_precedence_and_can_be_disabled() {
        let settings = RawSettings::from([
            (REMEMBER_TAB_KEY.into(), "true".into()),
            (DEFAULT_TAB_KEY.into(), "1".into()),
            (LAST_TAB_KEY.into(), "3".into()),
        ]);
        assert_eq!(initial_tab(&settings), 3);

        let settings = RawSettings::from([
            (REMEMBER_TAB_KEY.into(), "false".into()),
            (DEFAULT_TAB_KEY.into(), "1".into()),
            (LAST_TAB_KEY.into(), "3".into()),
        ]);
        assert_eq!(initial_tab(&settings), 2);
    }

    #[test]
    fn notch_window_size_matches_idle_and_expanded_tabs() {
        assert_eq!(notch_window_size(false, 0), (176, 49));
        assert_eq!(notch_window_size(false, 3), (176, 49));
        assert_eq!(idle_shell_width(false, false, false), 176);
        assert_eq!(idle_shell_width(true, true, true), 272);
        assert_eq!(notch_window_size(true, 0), (460, 300));
        assert_eq!(notch_window_size(true, 1), (460, 270));
        assert_eq!(notch_window_size(true, 2), (460, 220));
        assert_eq!(notch_window_size(true, 3), (460, 260));
        assert_eq!(notch_window_size(true, 4), (460, 220));
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
    }

    #[test]
    fn notch_morph_easing_is_smooth_and_bounded() {
        assert_eq!(smoothstep_progress(-1.0), 0.0);
        assert_eq!(smoothstep_progress(0.0), 0.0);
        assert_eq!(smoothstep_progress(0.5), 0.5);
        assert_eq!(smoothstep_progress(1.0), 1.0);
        assert_eq!(smoothstep_progress(2.0), 1.0);
        assert!(smoothstep_progress(0.25) < smoothstep_progress(0.75));
    }

    #[test]
    fn media_snapshots_are_bounded_while_idle_and_faster_for_active_playback() {
        assert_eq!(media_snapshot_interval(false, true), Duration::from_secs(3));
        assert_eq!(media_snapshot_interval(true, false), Duration::from_secs(2));
        assert_eq!(media_snapshot_interval(true, true), Duration::from_millis(500));
    }

    #[test]
    fn notch_window_position_anchors_to_selected_monitor_edge() {
        let bounds = ScreenRect {
            x: -1920,
            y: 100,
            width: 1920,
            height: 1080,
        };
        assert_eq!(notch_window_position(bounds, 720, 76, false), (-1320, 100));
        assert_eq!(notch_window_position(bounds, 720, 560, true), (-1320, 620));
    }

    #[test]
    fn notch_visibility_mode_parses_known_values_and_defaults_to_smart() {
        assert_eq!(
            NotchVisibilityMode::from_setting(Some("always")),
            NotchVisibilityMode::Always
        );
        assert_eq!(
            NotchVisibilityMode::from_setting(Some(" Always ")),
            NotchVisibilityMode::Always
        );
        assert_eq!(
            NotchVisibilityMode::from_setting(Some("peek")),
            NotchVisibilityMode::Peek
        );
        assert_eq!(
            NotchVisibilityMode::from_setting(Some("PEEK")),
            NotchVisibilityMode::Peek
        );
        assert_eq!(
            NotchVisibilityMode::from_setting(Some("smart")),
            NotchVisibilityMode::Smart
        );
        assert_eq!(
            NotchVisibilityMode::from_setting(Some("unexpected")),
            NotchVisibilityMode::Smart
        );
        assert_eq!(
            NotchVisibilityMode::from_setting(None),
            NotchVisibilityMode::Smart
        );
    }

    #[test]
    fn rects_overlap_with_margin_handles_intersection_margin_and_empty_rects() {
        let notch = (860, 0, 1060, 44);
        assert!(rects_overlap_with_margin(notch, (900, 10, 1200, 400), 4));
        assert!(rects_overlap_with_margin(notch, (1063, 0, 1400, 200), 4));
        assert!(!rects_overlap_with_margin(notch, (1064, 0, 1400, 200), 4));
        assert!(!rects_overlap_with_margin(notch, (0, 50, 1920, 1080), 4));
        assert!(rects_overlap_with_margin(notch, (0, 47, 1920, 1080), 4));
        assert!(!rects_overlap_with_margin((10, 10, 10, 20), notch, 4));
        assert!(!rects_overlap_with_margin(notch, (20, 20, 10, 30), 4));
    }

    #[test]
    fn todo_json_roundtrips_with_optional_legacy_date_key() {
        let items = vec![
            TodoItem {
                id: "one".into(),
                text: "Buy tea".into(),
                done: false,
                date_key: Some("2026-12-17".into()),
            },
            TodoItem {
                id: "two".into(),
                text: "Unscheduled".into(),
                done: true,
                date_key: None,
            },
        ];

        let encoded = encode_todos(&items);
        assert!(serde_json::from_str::<Value>(&encoded).unwrap().is_array());
        assert_eq!(decode_todos(Some(&encoded)), items);
    }

    #[test]
    fn todo_decoder_drops_invalid_entries_and_limits_bad_dates() {
        let decoded = decode_todos(Some(
            r#"[
                {"id":"ok","text":"Task","done":false,"dateKey":"2024-02-29"},
                {"id":"bad-date","text":"Task","done":false,"dateKey":"2025-02-29"},
                {"id":"empty","text":"  ","done":false},
                {"id":"missing-done","text":"Task"}
            ]"#,
        ));
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].date_key.as_deref(), Some("2024-02-29"));
        assert_eq!(decoded[1].date_key, None);
        assert_eq!(decode_todos(Some("not json")), Vec::new());
    }

    #[test]
    fn todo_actions_trim_add_toggle_and_delete() {
        let date = CalendarDate {
            year: 2026,
            month: 12,
            day: 17,
        };
        let mut items = Vec::new();
        assert!(!add_todo(&mut items, "  ", date));
        assert!(add_todo(&mut items, "  Write tests  ", date));
        assert_eq!(items[0].text, "Write tests");
        assert_eq!(items[0].date_key.as_deref(), Some("2026-12-17"));
        let id = items[0].id.clone();
        assert!(toggle_todo(&mut items, &id));
        assert!(items[0].done);
        assert!(delete_todo(&mut items, &id));
        assert!(items.is_empty());
    }

    #[test]
    fn notch_pin_blocks_outside_click_dismissal() {
        assert!(!should_dismiss_notch_on_outside_click(true, false, true, false, false));
        assert!(!should_dismiss_notch_on_outside_click(true, false, false, true, false));
        assert!(!should_dismiss_notch_on_outside_click(false, true, true, false, false));
        assert!(should_dismiss_notch_on_outside_click(false, false, true, false, false));
        assert!(should_dismiss_notch_on_outside_click(false, false, false, true, false));
        assert!(!should_dismiss_notch_on_outside_click(false, false, true, false, true));
    }

    #[test]
    fn notch_theme_palette_syncs_accent_and_soft_alpha() {
        let settings = RawSettings::from([
            ("bloom-accent-color".into(), "#336699".into()),
            ("bloom-theme-mode".into(), "dark".into()),
        ]);
        let palette = crate::settings::theme_palette_from_raw_settings(&settings);
        assert_eq!(palette.accent, slint::Color::from_rgb_u8(0x33, 0x66, 0x99));
        let accent_soft = crate::settings::color_with_alpha(palette.accent, 0.22);
        assert_eq!(accent_soft.alpha(), 56);
        assert_eq!(palette.item_selected_bg.red(), 0x33);
        assert_eq!(palette.item_selected_border.red(), 0x33);
    }

    #[test]
    fn weather_display_keeps_units_enabled_default_and_location_label() {
        assert_eq!(format_weather_temperature(21, Some("celsius")), "21°C");
        assert_eq!(format_weather_temperature(72, Some("fahrenheit")), "72°F");
        assert!(weather_enabled(&RawSettings::new()));
        assert!(!weather_enabled(&RawSettings::from([(
            "bloom-weather-enabled".into(),
            "false".into()
        )])));
        assert_eq!(weather_city_label(""), "Indonesia");
        assert_eq!(weather_city_label("Jakarta"), "Jakarta");
    }

    // These are production NotchWindow pointer events on the software
    // testing backend. The callbacks only record values, never touch hardware.
    #[test]
    fn notch_control_levels_receive_click_drag_wheel_and_shortcuts() {
        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        use slint::platform::{PointerEventButton, WindowEvent};
        slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
            renderer_name: Some("software".into()), mock_time: true, ..Default::default()
        }))).unwrap();
        let window = NotchWindow::new().unwrap();
        window.set_expanded(true);
        window.set_selected_tab(1);
        window.set_panel_content_visible(true);
        window.set_panel_content_opacity(1.0);
        window.set_shell_open_progress(1.0);
        window.set_volume_available(true);
        window.set_brightness_available(true);
        window.set_volume_fraction(0.5);
        window.set_brightness_percent(50);
        window.show().unwrap();
        window.window().set_size(slint::PhysicalSize::new(460, 270));
        let volume = Rc::new(RefCell::new(Vec::new()));
        let brightness = Rc::new(RefCell::new(Vec::new()));
        let shortcuts = Rc::new(RefCell::new(Vec::new()));
        let seen = volume.clone();
        window.on_set_volume(move |value| seen.borrow_mut().push(value));
        let seen = brightness.clone();
        window.on_set_brightness(move |value| seen.borrow_mut().push(value));
        let seen = shortcuts.clone();
        window.on_open_quick_settings(move || seen.borrow_mut().push("quick"));
        let seen = shortcuts.clone();
        window.on_open_projection_picker(move || seen.borrow_mut().push("project"));
        let pointer = |x, y| slint::LogicalPosition::new(x, y);
        let wheel = |x, y, delta_y| window.window().dispatch_event(WindowEvent::PointerScrolled {
            position: pointer(x, y), delta_x: 0.0, delta_y,
        });
        let click = |x, y| {
            let position = pointer(x,y);
            window.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
            window.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        };
        // Flush layout and capture the actual control panel for visual QA.
        let snapshot = window.window().take_snapshot().unwrap();
        if let Some(dir) = std::env::var_os("ETHRA_LAYOUT_QA_OUTPUT") {
            use std::io::Write;
            let path = std::path::PathBuf::from(dir).join("notch-control-shortcuts.ppm");
            let mut file = std::fs::File::create(path).unwrap();
            write!(file, "P6\n{} {}\n255\n", snapshot.width(), snapshot.height()).unwrap();
            let rgb: Vec<u8> = snapshot.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            file.write_all(&rgb).unwrap();
        }
        // A wheel action on the card must not switch tabs.
        wheel(120.0, 130.0, 120.0);
        wheel(330.0, 130.0, -120.0);
        assert_eq!(window.get_selected_tab(), 1);
        assert_eq!(volume.borrow().last().copied(), Some(0.54));
        assert_eq!(brightness.borrow().last().copied(), Some(46));
        click(170.0, 147.0);
        assert!(volume.borrow().last().copied().unwrap() > 0.54);
        let count = volume.borrow().len();
        window.window().dispatch_event(WindowEvent::PointerPressed { position: pointer(170.0, 147.0), button: PointerEventButton::Left });
        window.window().dispatch_event(WindowEvent::PointerMoved { position: pointer(100.0, 147.0) });
        window.window().dispatch_event(WindowEvent::PointerReleased { position: pointer(100.0, 147.0), button: PointerEventButton::Left });
        assert!(volume.borrow().len() > count);
        assert!(volume.borrow().last().copied().unwrap() < 0.54);
        click(120.0, 181.0);
        click(330.0, 181.0);
        assert_eq!(&*shortcuts.borrow(), &["quick", "project"]);
        window.hide().unwrap();
    }

    #[test]
    fn notification_panel_renders_access_empty_and_inbox_states() {
        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
            renderer_name: Some("software".into()), mock_time: true, ..Default::default()
        }))).unwrap();
        let window = NotchWindow::new().unwrap();
        window.set_expanded(true);
        window.set_selected_tab(0);
        window.set_panel_content_visible(true);
        window.set_panel_content_opacity(1.0);
        window.set_shell_open_progress(1.0);
        window.show().unwrap();
        window.window().set_size(slint::PhysicalSize::new(460, 300));
        let rows = Rc::new(VecModel::<NotificationEntry>::default());
        window.set_notification_items(rows.clone().into());
        for (name, status) in [("access", "denied"), ("empty", "allowed"), ("inbox", "allowed")] {
            window.set_notification_access_status(status.into());
            if name == "inbox" {
                for index in 0..6 {
                    rows.push(NotificationEntry {
                        id: index.to_string().into(), windows_id: index, app_id: "fixture".into(),
                        app_name: "Calendar".into(), title: "Design review".into(),
                        body: "Review the new Dock and Notch layout.".into(), timestamp: "Just now".into(),
                    });
                }
                window.set_notification_unread_count(6);
            }
            let snapshot = window.window().take_snapshot().unwrap();
            assert_eq!(snapshot.width(), 460);
            assert_eq!(snapshot.height(), 300);
            assert!(snapshot.as_slice().iter().any(|pixel| pixel.r > 100 && pixel.g > 60 && pixel.b > 70));
            if let Some(dir) = std::env::var_os("ETHRA_LAYOUT_QA_OUTPUT") {
                use std::io::Write;
                let path = std::path::PathBuf::from(dir).join(format!("notch-notification-{name}.ppm"));
                let mut file = std::fs::File::create(path).unwrap();
                write!(file, "P6\n{} {}\n255\n", snapshot.width(), snapshot.height()).unwrap();
                let rgb: Vec<u8> = snapshot.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                file.write_all(&rgb).unwrap();
            }
        }
        window.hide().unwrap();
    }

    #[test]
    fn control_poll_follows_control_tab_visibility() {
        assert!(!should_control_poll_be_active(false, false, 1));
        assert!(should_control_poll_be_active(false, true, 1));
        assert!(should_control_poll_be_active(true, false, 1));
        assert!(!should_control_poll_be_active(true, true, 2));
    }

    #[test]
    fn wifi_and_bt_status_labels_format_states() {
        assert_eq!(format_wifi_status_label(false, Some("Home")), "Off");
        assert_eq!(format_wifi_status_label(true, None), "Disconnected");
        assert_eq!(format_wifi_status_label(true, Some("  ")), "Disconnected");
        assert_eq!(format_wifi_status_label(true, Some("BloomNet")), "BloomNet");

        let dev1 = BtDevice {
            id: "bt-1".into(),
            name: "AirPods".into(),
            kind: "audio",
            connected: true,
            battery: None,
            can_connect: true,
        };
        let dev2 = BtDevice {
            id: "bt-2".into(),
            name: "Mouse".into(),
            kind: "mouse",
            connected: false,
            battery: None,
            can_connect: false,
        };
        assert_eq!(format_bt_status_label(false, std::slice::from_ref(&dev1)), "Off");
        assert_eq!(format_bt_status_label(true, std::slice::from_ref(&dev2)), "On");
        assert_eq!(
            format_bt_status_label(true, &[dev1.clone(), dev2]),
            "AirPods"
        );
        let mut dev3 = dev1.clone();
        dev3.id = "bt-3".into();
        assert_eq!(format_bt_status_label(true, &[dev1, dev3]), "2 connected");
    }

    #[test]
    fn control_entries_map_wifi_and_bt_fields() {
        let wifi = map_wifi_entry(&WifiNetwork {
            ssid: "Studio".into(),
            signal: 120,
            security: "wpa2",
            connected: true,
            saved: true,
        });
        assert_eq!(wifi.ssid.as_str(), "Studio");
        assert_eq!(wifi.signal, 100);
        assert!(wifi.connected);
        assert!(wifi.secured);

        let open_wifi = map_wifi_entry(&WifiNetwork {
            ssid: "Guest".into(),
            signal: 45,
            security: "open",
            connected: false,
            saved: false,
        });
        assert!(!open_wifi.secured);

        let bt = map_bt_entry(&BtDevice {
            id: "dev-addr-1".into(),
            name: "Headphones".into(),
            kind: "audio",
            connected: true,
            battery: Some(80),
            can_connect: true,
        });
        assert_eq!(bt.name.as_str(), "Headphones");
        assert_eq!(bt.address.as_str(), "dev-addr-1");
        assert!(bt.connected);
    }

    #[test]
    fn relative_timestamp_formats_seconds_minutes_hours_and_days() {
        let now = 1_700_000_000_000;
        assert_eq!(format_relative_timestamp(0, now), "");
        assert_eq!(format_relative_timestamp(now, now), "Just now");
        assert_eq!(format_relative_timestamp(now - 59_000, now), "Just now");
        assert_eq!(format_relative_timestamp(now + 5_000, now), "Just now");
        assert_eq!(format_relative_timestamp(now - 60_000, now), "1m ago");
        assert_eq!(format_relative_timestamp(now - 3_599_000, now), "59m ago");
        assert_eq!(format_relative_timestamp(now - 3_600_000, now), "1h ago");
        assert_eq!(format_relative_timestamp(now - 82_800_000, now), "23h ago");
        assert_eq!(format_relative_timestamp(now - 86_400_000, now), "1d ago");
        assert_eq!(format_relative_timestamp(now - 604_800_000, now), "7d ago");
    }
}
