#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod dock;
mod dock_model;
pub mod event_sink;
mod launcher;
mod notch;
mod renderer;
mod settings;
mod updates;
pub mod weather;

use ethra_core::types::RgbaImageData;
use ethra_core::window::{WindowControlError, WindowId};
use ethra_win32::window::{
    apply_overlay_styles, begin_window_drag, hwnd_from_handle, set_click_through,
};
use ethra_win32::window_controller::Win32WindowController;
use event_sink::{SlintEventRouter, SlintEventSink, UnregisteredEventBehavior};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, PhysicalPosition, Rgba8Pixel, SharedPixelBuffer};
use std::error::Error;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute,
};

pub(crate) fn apply_mica(window: &slint::Window) {
    if let Some(hwnd) = hwnd_from_handle(&window.window_handle()) {
        unsafe {
            let backdrop_type = DWMSBT_MAINWINDOW.0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop_type as *const i32 as _,
                std::mem::size_of_val(&backdrop_type) as u32,
            );
        }
    }
}

fn rgba_preview_sample() -> RgbaImageData {
    let width = 32;
    let height = 24;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);

    for y in 0..height {
        for x in 0..width {
            let alpha = ((x * 11 + y * 17) % 256) as u8;
            let (red, green, blue) = if x < width / 2 {
                (70 + (y * 4) as u8, 120, 240)
            } else {
                (240, 90 + (y * 5) as u8, 70)
            };
            rgba.extend_from_slice(&[red, green, blue, alpha]);
        }
    }

    RgbaImageData {
        width,
        height,
        rgba,
    }
}

fn rgba_to_slint_image(data: &RgbaImageData) -> Image {
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&data.rgba, data.width, data.height);
    Image::from_rgba8(buffer)
}

fn apply_click_through(window: &EthraPocOverlayWindow, click_through: bool) {
    window.window().with_winit_window(|native_window| {
        use slint::winit_030::winit::platform::windows::WindowExtWindows;

        native_window.set_skip_taskbar(true);
        let _ = native_window.set_cursor_hittest(!click_through);
    });

    if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
        apply_overlay_styles(hwnd);
        set_click_through(hwnd, click_through);
    }
}

fn schedule_native_setup(window: slint::Weak<EthraPocOverlayWindow>) {
    for delay_ms in [50_u64, 300, 1000] {
        let weak_window = window.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak_window.upgrade() {
                    window
                        .window()
                        .set_position(PhysicalPosition::new(900, 100));
                    let click_through = window.get_click_through();
                    apply_click_through(&window, click_through);
                }
            });
        });
    }
}

fn schedule_mica_setup(window: slint::Weak<EthraPocControlWindow>) {
    for delay_ms in [50_u64, 300, 1000] {
        let weak_window = window.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak_window.upgrade() {
                    apply_mica(window.window());
                }
            });
        });
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TrayMenuMode {
    Poc,
    Settings,
    Launcher,
}

pub(crate) fn create_tray_icon(mode: TrayMenuMode) -> Result<TrayIcon, Box<dyn Error>> {
    let mut rgba = vec![0_u8; 32 * 32 * 4];
    for y in 0..32 {
        for x in 0..32 {
            let offset = (y * 32 + x) * 4;
            let dx = x as i32 - 16;
            let dy = y as i32 - 16;
            if dx * dx + dy * dy <= 15 * 15 {
                rgba[offset..offset + 4].copy_from_slice(&[91, 110, 225, 255]);
            }
            if (10..22).contains(&x) && (10..22).contains(&y) {
                rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    let icon = Icon::from_rgba(rgba, 32, 32)?;
    let (show_id, show_label, quit_label, tooltip) = match mode {
        TrayMenuMode::Poc => (
            "show-controls",
            "Show Controls",
            "Quit PoC",
            "ETHRA Slint PoC",
        ),
        TrayMenuMode::Settings => (
            "show-settings",
            "Show Settings",
            "Quit Ethra",
            "Ethra Settings",
        ),
        TrayMenuMode::Launcher => ("show-settings", "Open Settings", "Quit Ethra", "Ethra"),
    };
    let build_tray_icon = || -> Result<TrayIcon, Box<dyn Error>> {
        let show_controls = MenuItem::with_id(show_id, show_label, true, None);
        let separator = PredefinedMenuItem::separator();
        let quit = MenuItem::with_id("quit", quit_label, true, None);
        let menu = Menu::with_items(&[&show_controls, &separator, &quit])?;

        Ok(TrayIconBuilder::new()
            .with_tooltip(tooltip)
            .with_icon(icon.clone())
            .with_menu(Box::new(menu))
            .build()?)
    };

    let tray_icon = build_tray_icon()?;
    if let Err(first_error) = tray_icon.set_icon(Some(icon.clone())) {
        eprintln!(
            "Tray icon registration check failed after initial add: {first_error}; retrying once"
        );
        drop(tray_icon);

        let retry_icon = build_tray_icon()?;
        if let Err(retry_error) = retry_icon.set_icon(Some(icon)) {
            eprintln!(
                "Tray icon registration retry failed: {retry_error}; keeping the PoC running"
            );
        } else {
            eprintln!("Tray icon registration verified after retry");
        }
        return Ok(retry_icon);
    }

    eprintln!("Tray icon registration verified");
    Ok(tray_icon)
}

struct WindowRegistrationGuard {
    controller: Arc<Win32WindowController>,
    registered: Vec<WindowId>,
}

impl WindowRegistrationGuard {
    fn new(controller: Arc<Win32WindowController>) -> Self {
        Self {
            controller,
            registered: Vec::new(),
        }
    }

    fn register(&mut self, id: WindowId, hwnd: isize) -> Result<(), WindowControlError> {
        self.controller.register_window(id.clone(), hwnd)?;
        self.registered.push(id);
        Ok(())
    }

    fn contains(&self, id: &WindowId) -> bool {
        self.registered.contains(id)
    }

    fn finish(&mut self) -> Result<(), std::io::Error> {
        if self.registered.is_empty() {
            return Ok(());
        }
        let registered_count = self.registered.len();
        let mut errors = Vec::new();
        let mut failed = Vec::new();
        while let Some(id) = self.registered.pop() {
            if let Err(error) = self.controller.unregister_window(&id) {
                errors.push(format!("{}: {error}", id.as_str()));
                failed.push(id);
            }
        }
        self.registered.extend(failed.into_iter().rev());
        if errors.is_empty() {
            eprintln!("Window controller cleaned up {registered_count} registration(s)");
            Ok(())
        } else {
            Err(std::io::Error::other(errors.join("; ")))
        }
    }
}

impl Drop for WindowRegistrationGuard {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Window registration cleanup failed: {error}"
            );
        }
    }
}

enum RegistrationStatus {
    Pending,
    Ready,
    Failed(String),
}

struct WindowRegistrationStartup {
    guard: WindowRegistrationGuard,
    status: RegistrationStatus,
}

fn attempt_window_registration(
    startup: Arc<Mutex<WindowRegistrationStartup>>,
    controls: slint::Weak<EthraPocControlWindow>,
    overlay: slint::Weak<EthraPocOverlayWindow>,
    is_last_attempt: bool,
) {
    let Ok(mut startup) = startup.lock() else {
        let _ = slint::quit_event_loop();
        return;
    };
    if !matches!(startup.status, RegistrationStatus::Pending) {
        return;
    }

    let controls_id = WindowId::from("controls");
    if !startup.guard.contains(&controls_id) {
        if let Some(window) = controls.upgrade() {
            if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
                if let Err(error) = startup.guard.register(controls_id.clone(), hwnd.0 as isize) {
                    startup.status = RegistrationStatus::Failed(format!(
                        "could not register controls HWND: {error}"
                    ));
                    let _ = slint::quit_event_loop();
                    return;
                }
            }
        }
    }

    let overlay_id = WindowId::from("overlay");
    if !startup.guard.contains(&overlay_id) {
        if let Some(window) = overlay.upgrade() {
            if let Some(hwnd) = hwnd_from_handle(&window.window().window_handle()) {
                if let Err(error) = startup.guard.register(overlay_id.clone(), hwnd.0 as isize) {
                    startup.status = RegistrationStatus::Failed(format!(
                        "could not register overlay HWND: {error}"
                    ));
                    let _ = slint::quit_event_loop();
                    return;
                }
            }
        }
    }

    if startup.guard.contains(&controls_id) && startup.guard.contains(&overlay_id) {
        startup.status = RegistrationStatus::Ready;
        eprintln!("Window controller registered controls and overlay HWNDs");
    } else if is_last_attempt {
        let missing = if !startup.guard.contains(&controls_id) {
            "controls"
        } else {
            "overlay"
        };
        startup.status = RegistrationStatus::Failed(format!(
            "could not obtain {missing} HWND after bounded retries"
        ));
        let _ = slint::quit_event_loop();
    }
}

fn schedule_window_registration_attempts(
    startup: Arc<Mutex<WindowRegistrationStartup>>,
    controls: slint::Weak<EthraPocControlWindow>,
    overlay: slint::Weak<EthraPocOverlayWindow>,
) {
    for (attempt, delay_ms) in [50_u64, 300, 1000].into_iter().enumerate() {
        let startup = Arc::clone(&startup);
        let controls = controls.clone();
        let overlay = overlay.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let is_last_attempt = attempt == 2;
            let _ = slint::invoke_from_event_loop(move || {
                attempt_window_registration(startup, controls, overlay, is_last_attempt);
            });
        });
    }
}

fn select_app_renderer(renderer: &str) -> Result<(), Box<dyn Error>> {
    let mut backend = slint::BackendSelector::new().backend_name("winit".into());
    if std::env::args_os().any(|argument| argument == "--dock") {
        // The rail and hover preview must both map without activating their HWND.
        backend = backend.with_winit_window_attributes_hook(|attrs| attrs.with_active(false));
    }
    match renderer {
        "software" => backend.renderer_name("software".into()).select()?,
        "femtovg-wgpu" => backend
            .renderer_name("femtovg-wgpu".into())
            .require_d3d()
            .select()?,
        other => return Err(format!("unsupported ETHRA_APP_RENDERER: {other}").into()),
    }
    Ok(())
}

fn watchdog_arguments(
    arguments: impl IntoIterator<Item = OsString>,
) -> Result<Option<(u32, PathBuf)>, Box<dyn Error>> {
    let mut arguments = arguments.into_iter();
    let Some(mode) = arguments.next() else {
        return Ok(None);
    };
    if mode != "--taskbar-watchdog" {
        return Ok(None);
    }
    let pid = arguments
        .next()
        .ok_or("taskbar watchdog is missing its owner PID")?
        .to_string_lossy()
        .parse::<u32>()?;
    let marker = arguments
        .next()
        .map(PathBuf::from)
        .ok_or("taskbar watchdog is missing its recovery marker")?;
    if arguments.next().is_some() {
        return Err("taskbar watchdog received unexpected arguments".into());
    }
    Ok(Some((pid, marker)))
}

fn main() -> Result<(), Box<dyn Error>> {
    if let Some((pid, marker)) = watchdog_arguments(std::env::args_os().skip(1))? {
        ethra_win32::taskbar::run_taskbar_watchdog(pid, marker);
        return Ok(());
    }

    // Ensure STA/OLE is initialized on the main thread before Slint/winit creates windows.
    unsafe {
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }

    if std::env::args_os().nth(1).is_none() {
        return launcher::run();
    }

    let renderer_override = std::env::var("ETHRA_APP_RENDERER").ok();
    let renderer_preference = std::env::var(renderer::APP_PREFERENCE_ENV).ok();
    let is_shell_worker = std::env::args().any(|arg| arg == "--dock" || arg == "--notch");
    let preferred = renderer::preferred_app_renderer(renderer_preference.as_deref(), is_shell_worker);
    let renderer = renderer::select_app_with_preference(
        renderer_override.as_deref(),
        preferred,
        select_app_renderer,
    )?;
    eprintln!("ethra-app renderer: winit-{renderer}");

    let launcher_stop = ethra_core::managed_process::watch_launcher()?;
    let managed = launcher_stop.is_some();
    let _launcher_timer = launcher_stop.map(launcher::shutdown_timer);

    if std::env::args().any(|argument| argument == "--dock") {
        return dock::run(managed);
    }

    if std::env::args().any(|argument| argument == "--settings") {
        return settings::run(managed);
    }

    if std::env::args().any(|argument| argument == "--notch") {
        return notch::run();
    }

    let controls = EthraPocControlWindow::new()?;
    let overlay = EthraPocOverlayWindow::new()?;

    let event_router = SlintEventRouter::new(UnregisteredEventBehavior::Log);
    let dispatch_router = event_router.clone();
    let _event_sink = SlintEventSink::new(move |name, payload| {
        dispatch_router.dispatch(name, payload);
    });

    controls.set_click_through(true);
    overlay.set_click_through(true);

    let controls_weak = controls.as_weak();
    let overlay_weak = overlay.as_weak();
    controls.on_toggle_click_through(move || {
        if let (Some(controls), Some(overlay)) = (controls_weak.upgrade(), overlay_weak.upgrade()) {
            let click_through = controls.get_click_through();
            overlay.set_click_through(click_through);
            apply_click_through(&overlay, click_through);
        }
    });

    let controls_drag = controls.as_weak();
    controls.on_begin_window_drag(move || {
        if let Some(controls) = controls_drag.upgrade() {
            if let Some(hwnd) = hwnd_from_handle(&controls.window().window_handle()) {
                begin_window_drag(hwnd);
            }
        }
    });

    let controls_for_menu = controls.as_weak();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let menu_id = event.id().as_ref().to_owned();
        let controls = controls_for_menu.clone();
        let _ = slint::invoke_from_event_loop(move || match menu_id.as_str() {
            "show-controls" => {
                if let Some(controls) = controls.upgrade() {
                    let _ = controls.window().show();
                    controls.window().with_winit_window(|native_window| {
                        native_window.set_visible(true);
                        native_window.focus_window();
                    });
                }
            }
            "quit" => {
                let _ = slint::quit_event_loop();
            }
            _ => {}
        });
    }));
    let _tray_icon = match create_tray_icon(TrayMenuMode::Poc) {
        Ok(tray_icon) => Some(tray_icon),
        Err(error) => {
            eprintln!("Tray icon creation failed: {error}; keeping the PoC running");
            None
        }
    };

    let rgba_preview = rgba_preview_sample();
    controls.set_rgba_preview(rgba_to_slint_image(&rgba_preview));

    controls.show()?;
    overlay.show()?;
    let registration_startup = Arc::new(Mutex::new(WindowRegistrationStartup {
        guard: WindowRegistrationGuard::new(Arc::new(Win32WindowController::new())),
        status: RegistrationStatus::Pending,
    }));
    schedule_window_registration_attempts(
        Arc::clone(&registration_startup),
        controls.as_weak(),
        overlay.as_weak(),
    );
    schedule_mica_setup(controls.as_weak());
    schedule_native_setup(overlay.as_weak());
    let event_loop_result = slint::run_event_loop();
    let lock_poisoned = registration_startup.is_poisoned();
    let mut startup = registration_startup
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut startup_error = match &startup.status {
        RegistrationStatus::Pending if startup.guard.registered.is_empty() => None,
        RegistrationStatus::Pending => {
            Some("event loop stopped before both window registrations completed".to_string())
        }
        RegistrationStatus::Ready => None,
        RegistrationStatus::Failed(error) => Some(error.clone()),
    };
    if lock_poisoned {
        let poisoned_error = "window registration startup state was poisoned".to_string();
        startup_error = Some(match startup_error {
            Some(error) => format!("{poisoned_error}; {error}"),
            None => poisoned_error,
        });
    }
    let cleanup_result = startup.guard.finish();
    drop(startup);

    match (event_loop_result, startup_error, cleanup_result) {
        (Ok(()), None, Ok(())) => Ok(()),
        (Err(event_error), None, Ok(())) => Err(Box::new(event_error)),
        (Ok(()), Some(startup_error), Ok(())) => {
            Err(Box::new(std::io::Error::other(startup_error)))
        }
        (Ok(()), None, Err(cleanup_error)) => Err(Box::new(cleanup_error)),
        (event_result, startup_error, cleanup_result) => {
            let mut message = match event_result {
                Err(event_error) => format!("{event_error}"),
                Ok(()) => String::new(),
            };
            if let Some(startup_error) = startup_error {
                if !message.is_empty() {
                    message.push_str("; ");
                }
                message.push_str(&format!("window registration failed: {startup_error}"));
            }
            if let Err(cleanup_error) = cleanup_result {
                if !message.is_empty() {
                    message.push_str("; ");
                }
                message.push_str(&format!(
                    "window registration cleanup also failed: {cleanup_error}"
                ));
            }
            Err(Box::new(std::io::Error::other(message)))
        }
    }
}

#[cfg(test)]
mod watchdog_argument_tests {
    use super::watchdog_arguments;
    use std::ffi::OsString;
    use std::path::PathBuf;

    #[test]
    fn watchdog_mode_preserves_marker_paths_with_spaces() {
        let args = [
            OsString::from("--taskbar-watchdog"),
            OsString::from("123"),
            OsString::from(r"C:\Users\Bloom User\taskbar_hidden.flag"),
        ];
        assert_eq!(
            watchdog_arguments(args).unwrap(),
            Some((
                123,
                PathBuf::from(r"C:\Users\Bloom User\taskbar_hidden.flag")
            ))
        );
    }

    #[test]
    fn watchdog_mode_rejects_missing_or_extra_arguments() {
        assert!(watchdog_arguments([OsString::from("--taskbar-watchdog")]).is_err());
        assert!(
            watchdog_arguments([
                OsString::from("--taskbar-watchdog"),
                OsString::from("123"),
                OsString::from("marker"),
                OsString::from("extra"),
            ])
            .is_err()
        );
    }
}
