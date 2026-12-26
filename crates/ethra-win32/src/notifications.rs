use ethra_core::events::{EventSink, ShellEvent, WindowsNotificationPayload};
use std::future::Future;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use windows::Foundation::TypedEventHandler;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LWIN,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{
    KnownNotificationBindings, NotificationKinds, UserNotification,
    UserNotificationChangedEventArgs, UserNotificationChangedKind,
};

const WINDOWS_EPOCH_OFFSET_MS: i64 = 11_644_473_600_000;
const LISTENER_STOPPED_ERROR: &str = "Windows notifications listener is stopping";

type ListenerRegistration = (UserNotificationListener, i64);

/// Permission state for access to the current user's Windows notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationAccessStatus {
    Allowed,
    Denied,
    NotRequested,
}

impl NotificationAccessStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::NotRequested => "not_requested",
        }
    }
}

#[derive(Default)]
struct ListenerLifecycle {
    registration: Option<ListenerRegistration>,
    stopping: bool,
    stop_complete: bool,
}

enum StopAction<T> {
    Wait,
    Remove(Option<T>),
}

impl ListenerLifecycle {
    fn start_status(&self) -> Result<bool, &'static str> {
        if self.stopping {
            Err(LISTENER_STOPPED_ERROR)
        } else {
            Ok(self.registration.is_none())
        }
    }

    fn begin_stop(&mut self) -> StopAction<ListenerRegistration> {
        if self.stopping {
            return StopAction::Wait;
        }
        self.stopping = true;
        StopAction::Remove(self.registration.take())
    }
}

/// Windows toast notification access and event service.
///
/// Call [`begin_access_request`](Self::begin_access_request) on the UI thread:
/// Windows requires the permission prompt to be initiated from that thread.
/// Then pass its returned future to [`complete_access_request`](Self::complete_access_request)
/// from the host's async runtime.
pub struct WindowsNotificationService {
    sink: Arc<dyn EventSink>,
    lifecycle: Mutex<ListenerLifecycle>,
    stop_complete: Condvar,
}

impl WindowsNotificationService {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            sink,
            lifecycle: Mutex::new(ListenerLifecycle::default()),
            stop_complete: Condvar::new(),
        }
    }

    pub fn access_status(&self) -> Result<NotificationAccessStatus, String> {
        let listener = current_listener()?;
        listener
            .GetAccessStatus()
            .map(map_access_status)
            .map_err(|error| error.message().to_string())
    }

    /// Starts the Windows permission request immediately and returns a future
    /// that completes it. Invoke this method on the UI thread.
    pub fn begin_access_request(
        &self,
    ) -> Result<
        impl Future<Output = Result<(UserNotificationListener, NotificationAccessStatus), String>>
            + 'static,
        String,
    > {
        let listener = current_listener()?;
        let operation = listener
            .RequestAccessAsync()
            .map_err(|error| error.message().to_string())?;
        Ok(async move {
            let status = operation
                .await
                .map(map_access_status)
                .map_err(|error| error.message().to_string())?;
            Ok((listener, status))
        })
    }

    /// Completes a request created on the UI thread and starts the listener
    /// only when Windows granted access.
    pub async fn complete_access_request<F>(
        &self,
        request: F,
    ) -> Result<NotificationAccessStatus, String>
    where
        F: Future<Output = Result<(UserNotificationListener, NotificationAccessStatus), String>>,
    {
        let (listener, status) = request.await?;
        if status == NotificationAccessStatus::Allowed {
            // A permission grant and event subscription are independent. Hosts
            // can read snapshots even when Windows rejects the subscription.
            let _ = self.start_listener(listener);
        }
        Ok(status)
    }

    /// Returns active toast notifications, newest first. Invalid individual
    /// notification records are skipped, preserving invalid-record handling.
    pub fn list_toast_notifications(&self) -> Result<Vec<WindowsNotificationPayload>, String> {
        let listener = current_listener()?;
        let access_status = listener
            .GetAccessStatus()
            .map_err(|error| error.message().to_string())?;
        if access_status != UserNotificationListenerAccessStatus::Allowed {
            return Ok(Vec::new());
        }
        let _ = self.start_listener(listener.clone());
        get_notifications(&listener)
    }

    pub fn clear_notifications(&self) -> Result<(), String> {
        current_listener()?
            .ClearNotifications()
            .map_err(|error| error.message().to_string())
    }

    pub fn remove_notification(&self, windows_id: u32) -> Result<(), String> {
        current_listener()?
            .RemoveNotification(windows_id)
            .map_err(|error| error.message().to_string())
    }

    pub fn open_notification_app(&self, app_id: &str) -> Result<(), String> {
        let app_id = validate_app_id(app_id)?;
        let target = format!("shell:AppsFolder\\{app_id}");
        shell_execute_open(&target, "the notification app")
    }

    /// Stops the listener and unregisters its WinRT callback. Concurrent calls
    /// wait for the first unregistration to finish; future starts are rejected.
    pub fn stop_listener(&self) -> Result<(), String> {
        let registration = {
            let mut lifecycle = lock_lifecycle(&self.lifecycle);
            match lifecycle.begin_stop() {
                StopAction::Remove(registration) => registration,
                StopAction::Wait => {
                    while !lifecycle.stop_complete {
                        lifecycle = self
                            .stop_complete
                            .wait(lifecycle)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    return Ok(());
                }
            }
        };

        let result = remove_listener_registration(registration, |(listener, token)| {
            listener
                .RemoveNotificationChanged(token)
                .map_err(|error| error.message().to_string())
        });

        let mut lifecycle = lock_lifecycle(&self.lifecycle);
        lifecycle.stop_complete = true;
        self.stop_complete.notify_all();
        result
    }

    fn start_listener(&self, listener: UserNotificationListener) -> Result<(), String> {
        let mut lifecycle = lock_lifecycle(&self.lifecycle);
        match lifecycle.start_status() {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(error) => return Err(error.to_string()),
        }

        let event_listener = listener.clone();
        let sink = Arc::clone(&self.sink);
        let token = listener
            .NotificationChanged(&TypedEventHandler::new(
                move |_: windows::core::Ref<'_, UserNotificationListener>,
                      args: windows::core::Ref<'_, UserNotificationChangedEventArgs>| {
                    let Some(args) = args.as_ref() else {
                        return Ok(());
                    };
                    let Ok(notification_id) = args.UserNotificationId() else {
                        return Ok(());
                    };

                    match args.ChangeKind() {
                        Ok(UserNotificationChangedKind::Added) => {
                            if let Ok(notification) = event_listener.GetNotification(notification_id) {
                                if let Ok(notification) = parse_notification(&notification) {
                                    emit_best_effort(
                                        sink.as_ref(),
                                        ShellEvent::WindowsNotificationAdded(notification),
                                    );
                                }
                            }
                        }
                        Ok(UserNotificationChangedKind::Removed) => emit_best_effort(
                            sink.as_ref(),
                            ShellEvent::WindowsNotificationRemoved(notification_id),
                        ),
                        _ => {}
                    }
                    Ok(())
                },
            ))
            .map_err(|error| error.message().to_string())?;
        lifecycle.registration = Some((listener, token));
        Ok(())
    }
}

/// Opens the Windows Notifications & Actions settings page (`ms-settings:notifications`).
pub fn open_notification_settings() -> Result<(), String> {
    shell_execute_open("ms-settings:notifications", "Windows notification settings")
}

/// Opens the Windows Notification / Action Center via `Win+N`.
pub fn open_action_center() -> Result<(), String> {
    send_windows_shortcut(0x4E, "Win+N")
}

/// Opens the native Windows 11 Quick Settings flyout.
pub fn open_quick_settings() -> Result<(), String> {
    send_windows_shortcut(0x41, "Win+A")
}

/// Opens the display projection picker without selecting a projection mode.
pub fn open_projection_picker() -> Result<(), String> {
    send_windows_shortcut(0x50, "Win+P")
}

fn send_windows_shortcut(key: u16, label: &str) -> Result<(), String> {
    let press = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let key = VIRTUAL_KEY(key);
    let inputs = [
        press(VK_LWIN, false),
        press(key, false),
        press(key, true),
        press(VK_LWIN, true),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        return Err(format!("Windows did not accept the {label} shortcut"));
    }
    Ok(())
}

/// Opens the Windows Start menu by sending a Windows-key press and release.
pub fn open_start_menu() -> Result<(), String> {
    let key = |up| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_LWIN,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [key(false), key(true)];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent == inputs.len() as u32 {
        Ok(())
    } else {
        Err("Windows did not accept the Start menu shortcut.".into())
    }
}

fn shell_execute_open(target: &str, error_context: &str) -> Result<(), String> {
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let target: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            windows::core::PCWSTR(verb.as_ptr()),
            windows::core::PCWSTR(target.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as usize <= 32 {
        return Err(format!(
            "Windows could not open {error_context} ({})",
            result.0 as usize
        ));
    }
    Ok(())
}

fn current_listener() -> Result<UserNotificationListener, String> {
    UserNotificationListener::Current().map_err(|error| error.message().to_string())
}

fn map_access_status(status: UserNotificationListenerAccessStatus) -> NotificationAccessStatus {
    if status == UserNotificationListenerAccessStatus::Allowed {
        NotificationAccessStatus::Allowed
    } else if status == UserNotificationListenerAccessStatus::Denied {
        NotificationAccessStatus::Denied
    } else {
        NotificationAccessStatus::NotRequested
    }
}

fn parse_notification(
    notification: &UserNotification,
) -> Result<WindowsNotificationPayload, String> {
    let notification_id = notification
        .Id()
        .map_err(|error| error.message().to_string())?;
    let creation_time = notification
        .CreationTime()
        .map_err(|error| error.message().to_string())?;
    let timestamp = timestamp_from_filetime(creation_time.UniversalTime);

    let app_info = notification
        .AppInfo()
        .map_err(|error| error.message().to_string())?;
    let app_id = preferred_app_id(
        app_info
            .AppUserModelId()
            .ok()
            .map(|value| value.to_string()),
        app_info.Id().ok().map(|value| value.to_string()),
    );
    let app_name = app_info
        .DisplayInfo()
        .and_then(|info| info.DisplayName())
        .map(|value| value.to_string())
        .unwrap_or_else(|_| "Windows app".to_string());

    let mut text = Vec::new();
    if let Ok(toast) = notification
        .Notification()
        .and_then(|value| value.Visual())
        .and_then(|visual| {
            KnownNotificationBindings::ToastGeneric()
                .and_then(|binding| visual.GetBinding(&binding))
        })
        .and_then(|binding| binding.GetTextElements())
    {
        for index in 0..toast.Size().unwrap_or(0) {
            if let Ok(element) = toast.GetAt(index) {
                if let Ok(value) = element.Text() {
                    let value = value.to_string();
                    if !value.trim().is_empty() {
                        text.push(value);
                    }
                }
            }
        }
    }

    Ok(build_notification_payload(
        notification_id,
        timestamp,
        app_id,
        app_name,
        text,
    ))
}

fn timestamp_from_filetime(universal_time: i64) -> i64 {
    universal_time / 10_000 - WINDOWS_EPOCH_OFFSET_MS
}

fn preferred_app_id(app_user_model_id: Option<String>, app_id: Option<String>) -> String {
    app_user_model_id
        .filter(|value| !value.is_empty())
        .or(app_id)
        .unwrap_or_default()
}

fn build_notification_payload(
    notification_id: u32,
    timestamp: i64,
    app_id: String,
    app_name: String,
    text: Vec<String>,
) -> WindowsNotificationPayload {
    let title = text.first().cloned().unwrap_or_default();
    let body = text.iter().skip(1).cloned().collect::<Vec<_>>().join("\n");
    WindowsNotificationPayload {
        id: format!("{app_id}:{notification_id}:{timestamp}"),
        windows_id: notification_id,
        app_id,
        app_name,
        title,
        body,
        timestamp,
        active: true,
    }
}

fn get_notifications(
    listener: &UserNotificationListener,
) -> Result<Vec<WindowsNotificationPayload>, String> {
    let notifications = listener
        .GetNotificationsAsync(NotificationKinds::Toast)
        .and_then(|operation| operation.join())
        .map_err(|error| error.message().to_string())?;
    let records = (0..notifications.Size().unwrap_or(0)).map(|index| notifications.GetAt(index));
    Ok(parse_and_sort_notifications(records, |record| {
        parse_notification(&record)
    }))
}

fn parse_and_sort_notifications<Record, ReadError, ParseError>(
    records: impl IntoIterator<Item = Result<Record, ReadError>>,
    mut parse: impl FnMut(Record) -> Result<WindowsNotificationPayload, ParseError>,
) -> Vec<WindowsNotificationPayload> {
    let mut result = records
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|record| parse(record).ok())
        .collect::<Vec<_>>();
    sort_notifications(&mut result);
    result
}

fn sort_notifications(notifications: &mut [WindowsNotificationPayload]) {
    notifications.sort_by_key(|notification| std::cmp::Reverse(notification.timestamp));
}

fn validate_app_id(app_id: &str) -> Result<&str, String> {
    let app_id = app_id.trim();
    if app_id.is_empty()
        || app_id.len() > 512
        || app_id
            .chars()
            .any(|character| matches!(character, '/' | ':'))
        || app_id.contains("..")
    {
        return Err("invalid Windows app id".to_string());
    }
    Ok(app_id)
}

fn emit_best_effort(sink: &dyn EventSink, event: ShellEvent) {
    let _ = sink.emit(event);
}

fn lock_lifecycle(lifecycle: &Mutex<ListenerLifecycle>) -> MutexGuard<'_, ListenerLifecycle> {
    lifecycle
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn remove_listener_registration(
    registration: Option<ListenerRegistration>,
    remove: impl FnOnce(ListenerRegistration) -> Result<(), String>,
) -> Result<(), String> {
    registration.map(remove).unwrap_or(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::{
        build_notification_payload, emit_best_effort, map_access_status,
        parse_and_sort_notifications, preferred_app_id, sort_notifications,
        timestamp_from_filetime, validate_app_id, NotificationAccessStatus,
        WINDOWS_EPOCH_OFFSET_MS,
    };
    use ethra_core::events::{EventSink, EventSinkError, ShellEvent};
    use std::sync::Mutex;
    use windows::UI::Notifications::Management::UserNotificationListenerAccessStatus;

    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<ShellEvent>>,
        fail: bool,
    }

    impl EventSink for RecordingSink {
        fn emit(&self, event: ShellEvent) -> Result<(), EventSinkError> {
            self.events.lock().unwrap().push(event);
            if self.fail {
                Err(EventSinkError::new("sink unavailable"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn access_status_maps_allowed_denied_and_not_requested() {
        assert_eq!(
            map_access_status(UserNotificationListenerAccessStatus::Allowed),
            NotificationAccessStatus::Allowed
        );
        assert_eq!(
            map_access_status(UserNotificationListenerAccessStatus::Denied),
            NotificationAccessStatus::Denied
        );
        assert_eq!(
            map_access_status(UserNotificationListenerAccessStatus::Unspecified),
            NotificationAccessStatus::NotRequested
        );
        assert_eq!(
            NotificationAccessStatus::NotRequested.as_str(),
            "not_requested"
        );
    }

    #[test]
    fn payload_preserves_ids_text_fallbacks_and_filetime_conversion() {
        let timestamp = timestamp_from_filetime(WINDOWS_EPOCH_OFFSET_MS * 10_000 + 12_345_678);
        assert_eq!(timestamp, 1_234);
        assert_eq!(
            preferred_app_id(Some(String::new()), Some("fallback".into())),
            "fallback"
        );
        assert_eq!(preferred_app_id(None, None), "");

        let payload = build_notification_payload(
            42,
            timestamp,
            "package!app".into(),
            "Windows app".into(),
            vec!["Title".into(), "First body".into(), "Second body".into()],
        );
        assert_eq!(payload.id, "package!app:42:1234");
        assert_eq!(payload.windows_id, 42);
        assert_eq!(payload.app_name, "Windows app");
        assert_eq!(payload.title, "Title");
        assert_eq!(payload.body, "First body\nSecond body");
        assert!(payload.active);
    }

    #[test]
    fn notifications_are_sorted_newest_first() {
        let mut notifications = vec![
            build_notification_payload(1, 10, "app".into(), "App".into(), vec![]),
            build_notification_payload(2, 30, "app".into(), "App".into(), vec![]),
            build_notification_payload(3, 20, "app".into(), "App".into(), vec![]),
        ];
        sort_notifications(&mut notifications);
        assert_eq!(
            notifications
                .iter()
                .map(|notification| notification.windows_id)
                .collect::<Vec<_>>(),
            vec![2, 3, 1]
        );
    }

    #[test]
    fn list_skips_read_and_parse_errors_then_sorts_valid_notifications() {
        let records = vec![Ok("old"), Err("read failed"), Ok("malformed"), Ok("new")];
        let notifications = parse_and_sort_notifications(records, |record| match record {
            "old" => Ok(build_notification_payload(
                1,
                10,
                "app".into(),
                "App".into(),
                vec![],
            )),
            "new" => Ok(build_notification_payload(
                2,
                30,
                "app".into(),
                "App".into(),
                vec![],
            )),
            _ => Err("parse failed"),
        });

        assert_eq!(notifications.len(), 2);
        assert_eq!(notifications[0].windows_id, 2);
        assert_eq!(notifications[1].windows_id, 1);
    }

    #[test]
    fn app_id_validation_preserves_allowed_shell_id_characters() {
        assert_eq!(
            validate_app_id(" {GUID}\\app.exe ").unwrap(),
            "{GUID}\\app.exe"
        );
        assert!(validate_app_id("").is_err());
        assert!(validate_app_id("package:app").is_err());
        assert!(validate_app_id("../app").is_err());
        assert!(validate_app_id(&"a".repeat(513)).is_err());
    }

    #[test]
    fn typed_notification_events_are_best_effort_on_sink_errors() {
        let sink = RecordingSink {
            events: Mutex::new(Vec::new()),
            fail: true,
        };
        let payload = build_notification_payload(7, 12, "app.id".into(), "App".into(), vec![]);
        emit_best_effort(&sink, ShellEvent::WindowsNotificationAdded(payload.clone()));
        emit_best_effort(&sink, ShellEvent::WindowsNotificationRemoved(7));

        let events = sink.events.lock().unwrap();
        assert_eq!(events[0], ShellEvent::WindowsNotificationAdded(payload));
        assert_eq!(events[1], ShellEvent::WindowsNotificationRemoved(7));
    }
}
