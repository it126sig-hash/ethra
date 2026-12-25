use std::cell::RefCell;
use std::error::Error;
use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use slint::{Timer, TimerMode};
use tray_icon::menu::MenuEvent;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};

const POLL: Duration = Duration::from_millis(100);
const OPEN_SETTINGS: PCWSTR = w!("BloomSlintOpenSettings");
const QUIT: PCWSTR = w!("BloomSlintQuit");

pub(super) fn shutdown_timer(stopping: Arc<AtomicBool>) -> Timer {
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, POLL, move || {
        if stopping.load(Ordering::Acquire) {
            let _ = slint::quit_event_loop();
        }
    });
    timer
}

struct KernelHandle(HANDLE);

impl Drop for KernelHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn request_settings() -> windows::core::Result<()> {
    signal(OPEN_SETTINGS)
}

pub(super) fn request_quit() -> windows::core::Result<()> {
    signal(QUIT)
}

fn signal(name: PCWSTR) -> windows::core::Result<()> {
    let event = KernelHandle(unsafe { OpenEventW(EVENT_MODIFY_STATE, false, name)? });
    unsafe { SetEvent(event.0) }
}

fn focus_settings(pid: u32) {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe extern "system" fn visit(hwnd: HWND, target: LPARAM) -> windows::core::BOOL {
        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == target.0 as u32 && IsWindowVisible(hwnd).as_bool() {
                ethra_win32::alttab::switch_to_window(hwnd.0 as isize);
                return false.into();
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(pid as isize));
    }
}

#[derive(Default)]
struct Workers {
    shell: Vec<Child>,
    settings: Option<Child>,
}

impl Drop for Workers {
    fn drop(&mut self) {
        let children = self.shell.iter_mut().chain(self.settings.iter_mut());
        for child in children {
            drop(child.stdin.take());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for child in self.shell.iter_mut().chain(self.settings.iter_mut()) {
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
                    _ => {
                        // The independent Dock watchdog handles forced termination.
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
    }
}

fn spawn(executable: &Path, args: &[&str], mode: super::renderer::RendererMode) -> io::Result<Child> {
    let mut command = Command::new(executable);
    if let Some(preference) = mode.preference_for_worker(args) {
        command.env(super::renderer::APP_PREFERENCE_ENV, preference);
    } else {
        // Do not make the optional Settings window inherit shell preferences.
        command.env_remove(super::renderer::APP_PREFERENCE_ENV);
    }
    command
        .args(args)
        .env("ETHRA_LAUNCHER_PID", std::process::id().to_string())
        .arg(ethra_core::managed_process::FLAG)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", executable.display())))
}

pub(super) fn run() -> Result<(), Box<dyn Error>> {
    let handle = unsafe { CreateMutexW(None, false, w!("BloomSlintLauncher"))? };
    let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _instance = KernelHandle(handle);
    if already_running {
        return Ok(());
    }

    let startup = Instant::now();
    let settings_request =
        KernelHandle(unsafe { CreateEventW(None, false, false, OPEN_SETTINGS)? });
    let quit_request = KernelHandle(unsafe { CreateEventW(None, false, false, QUIT)? });
    let executable = std::env::current_exe()?;
    let overlay = executable.with_file_name("ethra-overlay.exe");
    let mode = match ethra_core::settings::load_default_raw_settings() {
        Ok(settings) => super::renderer::RendererMode::from_setting(
            settings.get(super::renderer::MODE_KEY).map(String::as_str),
        ),
        Err(error) => {
            eprintln!("Could not read renderer preference: {error}; using WGPU default");
            super::renderer::RendererMode::default()
        }
    };
    let mut workers = Workers::default();
    // The Dock owns native taskbar readiness independently. Launch it first and
    // let the other workers initialize in parallel rather than blocking on them.
    for (worker, args, role) in [
        (executable.as_path(), &["--dock"][..], "Dock"),
        (executable.as_path(), &["--notch"][..], "Notch"),
        (overlay.as_path(), &[][..], "Overlay"),
    ] {
        workers.shell.push(spawn(worker, args, mode)?);
        eprintln!("Ethra startup: {role} spawned at {} ms", startup.elapsed().as_millis());
    }
    // Launcher tray rendering is not a prerequisite for worker startup.
    super::select_app_renderer("software")?;
    let workers = Rc::new(RefCell::new(workers));

    let _tray = super::create_tray_icon(super::TrayMenuMode::Launcher)?;
    let timer = Timer::default();
    let workers_for_timer = workers.clone();
    timer.start(TimerMode::Repeated, POLL, move || {
        let mut workers = workers_for_timer.borrow_mut();
        if unsafe { WaitForSingleObject(quit_request.0, 0) } == WAIT_OBJECT_0
            || workers
                .shell
                .iter_mut()
                .any(|child| !matches!(child.try_wait(), Ok(None)))
        {
            let _ = slint::quit_event_loop();
            return;
        }
        if workers
            .settings
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
        {
            workers.settings = None;
        }
        let mut open_settings =
            unsafe { WaitForSingleObject(settings_request.0, 0) } == WAIT_OBJECT_0;
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id().as_ref() {
                "quit" => {
                    let _ = slint::quit_event_loop();
                    return;
                }
                "show-settings" => open_settings = true,
                _ => {}
            }
        }
        if open_settings {
            if let Some(child) = &workers.settings {
                focus_settings(child.id());
                return;
            }
            match spawn(&executable, &["--settings"], mode) {
                Ok(child) => workers.settings = Some(child),
                Err(error) => eprintln!("Could not open Ethra Settings: {error}"),
            }
        }
    });
    super::updates::start_automatic();
    slint::run_event_loop_until_quit()?;
    Ok(())
}
