use super::{hwnd_from_handle, item_key, read_items, DockWindow};
use ethra_core::types::AppInfo;
use slint::{ComponentHandle, Model};
use std::{process::Command, rc::Rc};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{HWND, POINT},
        UI::WindowsAndMessaging::*,
    },
};

fn targets(app: &AppInfo) -> Vec<(isize, String)> {
    let mut list = app.all_hwnds.clone().unwrap_or_default();
    if list.is_empty() {
        if let Some(h) = app.hwnd {
            list.push((h, app.name.clone()));
        }
    }
    list
}

fn close_labels(windows: &[(isize, String)]) -> Vec<SharedString> {
    // Empty disables Close, one target closes directly, multiple open the picker.
    let mut labels = Vec::new();
    if windows.len() > 1 {
        labels.push(SharedString::from("‹  Back"));
    }
    labels.extend(
        windows
            .iter()
            .enumerate()
            .map(|(i, (_, title))| SharedString::from(format!("{}  {}", i + 1, title))),
    );
    labels
}

#[test]
fn close_distinguishes_dormant_single_and_multiple_windows() {
    let windows = [(13, "One".into()), (17, "Two".into())];
    assert!(close_labels(&[]).is_empty());
    assert_eq!(close_labels(&windows[..1]).len(), 1);
    let picker = close_labels(&windows);
    assert_eq!(picker.len(), 3);
    assert_eq!(picker[0], "‹  Back");
    assert_eq!(picker[1], "1  One");
    assert_eq!(picker[2], "2  Two");
}

fn settings(managed: bool) -> bool {
    if managed {
        crate::launcher::request_settings().is_ok()
    } else {
        std::env::current_exe()
            .and_then(|exe| Command::new(exe).arg("--settings").spawn())
            .is_ok()
    }
}

pub(super) fn launch(app: &AppInfo, managed: bool) {
    let path = &app.path;
    let launched = if path == "bloom-settings" {
        settings(managed)
    } else if path.contains('!')
        || ethra_core::dock::chrome_web_app_id(path).is_some()
        || path.contains("._crx_")
    {
        Command::new("explorer.exe")
            .arg(format!(r"shell:AppsFolder\{path}"))
            .spawn()
            .is_ok()
    } else if let Some(id) = app.profile_id.as_deref().filter(|s| !s.is_empty()) {
        Command::new(path)
            .arg(format!("--profile-directory={id}"))
            .arg("--new-window")
            .spawn()
            .is_ok()
    } else {
        ethra_win32::alttab::launch_new_instance(path)
    };
    if !launched {
        eprintln!("Dock could not launch {}", app.name);
    }
}

use super::preview::{contains, window_rect};
use crate::DockMenu;
use slint::winit_030::{winit::platform::windows::WindowExtWindows, WinitWindowAccessor};
use slint::{PhysicalPosition, SharedString, Timer, TimerMode};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};

fn system_action(owner: HWND, managed: bool, id: i32) {
    let success = match id {
        1 => Command::new("taskmgr.exe").spawn().is_ok(),
        2 => settings(managed),
        3 if managed => crate::launcher::request_quit().is_ok(),
        3 => slint::quit_event_loop().is_ok(),
        _ => true,
    };
    if !success {
        unsafe {
            let _ = MessageBoxW(
                Some(owner),
                &HSTRING::from("Could not complete this action."),
                &HSTRING::from("Ethra"),
                MB_ICONERROR,
            );
        }
    }
}

fn show(dock: &DockWindow, popup: &DockMenu, watcher: &Timer) {
    watcher.stop();
    let win = popup.window();
    let Some(hwnd) = hwnd_from_handle(&win.window_handle()) else {
        return;
    };
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) }.is_err() {
        return;
    }
    let monitor = super::get_target_monitor_rect(Some("primary"));
    let scale = dock.window().scale_factor();
    let x = cursor
        .x
        .min(monitor.x + monitor.width - (242.0 * scale).ceil() as i32)
        .max(monitor.x);
    let y = cursor
        .y
        .min(monitor.y + monitor.height - (126.0 * scale).ceil() as i32)
        .max(monitor.y);
    win.with_winit_window(|native| native.set_skip_taskbar(true));
    super::exclude_from_shell_switchers(hwnd);
    win.set_position(PhysicalPosition::new(x, y));
    if popup.show().is_err() {
        return;
    }
    win.set_position(PhysicalPosition::new(x, y));
    super::exclude_from_shell_switchers(hwnd);
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
    popup.invoke_reset_menu();
    let weak = popup.as_weak();
    let mut focused = false;
    watcher.start(
        TimerMode::Repeated,
        std::time::Duration::from_millis(32),
        move || {
            let Some(menu) = weak.upgrade() else { return };
            let active = unsafe { GetForegroundWindow() } == hwnd;
            let outside = unsafe {
                (GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0
                    || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0)
                    && GetCursorPos(&mut cursor).is_ok()
                    && window_rect(menu.window()).is_some_and(|rect| !contains(rect, cursor))
            };
            if outside || (focused && !active) {
                menu.invoke_choose(0);
            }
            focused |= active;
        },
    );
}

pub(super) fn install(
    window: &DockWindow,
    managed: bool,
    dismiss: Rc<dyn Fn()>,
    groups: super::preview::Groups,
) {
    let Ok(popup) = DockMenu::new() else {
        eprintln!("Could not initialize dock menu");
        return;
    };
    let watcher = Rc::new(Timer::default());
    let weak = window.as_weak();
    let open = Rc::new(move |key: Option<SharedString>| {
        let Some(window) = weak.upgrade() else { return };
        let Some(owner) = hwnd_from_handle(&window.window().window_handle()) else {
            return;
        };
        dismiss();
        // The dock model and preview groups are published together on the UI thread.
        // Hold the displayed HWND order until selection, then check the live target.
        let mut windows = std::sync::Arc::<[(isize, String)]>::default();
        let mut pinned = false;
        let actions = if let Some(key) = &key {
            let Some(item) = window.get_apps().iter().find(|i| i.key == *key) else {
                return;
            };
            pinned = item.pinned;
            windows = groups
                .lock()
                .ok()
                .and_then(|g| g.get(key.as_str()).cloned())
                .unwrap_or_default();
            [
                "Run app again",
                if windows.len() > 1 {
                    "Close   ›"
                } else {
                    "Close"
                },
                if pinned {
                    "Unpin from dock"
                } else {
                    "Pin to dock"
                },
            ]
        } else {
            ["Task Manager", "Settings", "Quit Ethra"]
        };
        let labels = close_labels(&windows);
        popup.set_application(key.is_some());
        popup.set_actions(
            Rc::new(slint::VecModel::from(
                actions.map(SharedString::from).to_vec(),
            ))
            .into(),
        );
        popup.set_targets(Rc::new(slint::VecModel::from(labels)).into());
        let weak_menu = popup.as_weak();
        let weak_dock = window.as_weak();
        let stop = watcher.clone();
        popup.on_choose(move |id| {
            stop.stop();
            if let Some(menu) = weak_menu.upgrade() {
                let _ = menu.hide();
            }
            if id == 0 {
                return;
            }
            let Some(window) = weak_dock.upgrade() else {
                return;
            };
            let Some(key) = &key else {
                system_action(owner, managed, id);
                return;
            };
            let Some(item) = read_items(None)
                .into_iter()
                .find(|i| item_key(&i.app) == key.as_str())
            else {
                return;
            };
            match id {
                1 => launch(&item.app, managed),
                2 => {
                    if item.pinned == pinned {
                        window.invoke_toggle_pin(key.clone());
                    }
                }
                _ => {
                    if let Some((hwnd, _)) = windows.get((id - 3) as usize) {
                        if targets(&item.app).iter().any(|(h, _)| h == hwnd) {
                            ethra_win32::alttab::close_window(*hwnd);
                        }
                    }
                }
            }
        });
        show(&window, &popup, &watcher);
    });
    let system = open.clone();
    window.on_dock_menu(move || system(None));
    window.on_app_menu(move |key| open(Some(key)));
}
