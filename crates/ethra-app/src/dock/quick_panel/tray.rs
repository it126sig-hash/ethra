use ethra_core::types::RgbaImageData;
use ethra_win32::icon::get_window_icon_rgba;
use ethra_win32::notifications::open_action_center;
use ethra_win32::tray::{TrayHost, enumerate_with_name_resolver, interact, process_image_path};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};
use windows::core::{PCWSTR, w};

#[derive(Default)]
pub(in crate::dock) struct TaskbarState {
    leased: bool,
    original: Option<RECT>,
    active: bool,
}

impl TaskbarState {
    pub(in crate::dock) fn record_lease(&mut self, original: Option<RECT>) {
        self.leased = true;
        self.original = original;
    }
}

#[derive(Default)]
pub(in crate::dock) struct DockTrayHost {
    taskbar: Mutex<TaskbarState>,
    stopping: AtomicBool,
}

impl DockTrayHost {
    pub(in crate::dock) fn prepare_takeover(&self) -> Option<MutexGuard<'_, TaskbarState>> {
        self.taskbar.try_lock().ok().filter(|state| !state.active)
    }
}

impl TrayHost for DockTrayHost {
    fn is_shutting_down(&self) -> bool {
        // Let an admitted exposure drop restore the hidden window's original
        // parked position before the main thread releases the lease.
        self.stopping.load(Ordering::Acquire)
            && !self.taskbar.lock().is_ok_and(|state| state.active)
    }

    fn taskbar_is_hidden(&self) -> bool {
        self.taskbar.lock().is_ok_and(|state| state.leased)
    }

    fn original_tray_rect(&self) -> Option<RECT> {
        self.taskbar.lock().ok()?.original
    }

    fn try_begin_interaction(&self) -> bool {
        let Ok(mut state) = self.taskbar.lock() else {
            return false;
        };
        if state.active || self.stopping.load(Ordering::Acquire) {
            return false;
        }
        state.active = true;
        true
    }

    fn set_interaction_active(&self, active: bool) {
        if let Ok(mut state) = self.taskbar.lock() {
            state.active = active;
        }
    }

    fn restore_taskbar(&self) {
        // The main thread restores Explorer after joining this worker.
    }

    fn process_image_path(&self, pid: u32) -> Option<String> {
        process_image_path(pid)
    }

    fn friendly_process_name(&self, path: &str) -> String {
        friendly_name(path)
    }

    fn cancel_menu_wait(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn allow_shell_style_changes(&self) -> bool {
        false
    }
}

pub(in crate::dock) fn native_taskbar_rect() -> Option<RECT> {
    let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(rect)
}

pub(super) struct Entry {
    pub id: String,
    pub name: String,
    pub icon: Option<RgbaImageData>,
}

enum Request {
    Native(POINT),
    Refresh(u64),
    Restore {
        key: String,
        path: String,
        managed: bool,
    },
    Activate {
        id: String,
        context: bool,
        generation: u64,
    },
    Notifications,
}

pub(super) enum ResultEvent {
    Native(Result<(), String>),
    Entries(u64, Vec<Entry>),
    Restored(String),
    Activation {
        generation: u64,
        context: bool,
        result: Result<(), String>,
    },
    Notifications(Result<(), String>),
}

pub(super) struct TrayWorker {
    commands: Option<Sender<Request>>,
    results: Receiver<ResultEvent>,
    handle: Option<JoinHandle<()>>,
    host: Arc<DockTrayHost>,
    generation: Arc<AtomicU64>,
}

impl TrayWorker {
    pub fn start(host: Arc<DockTrayHost>) -> io::Result<Self> {
        let (commands, requests) = mpsc::channel();
        let (ready, startup) = mpsc::channel();
        let (events, results) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let worker_host = Arc::clone(&host);
        let latest = Arc::clone(&generation);
        let handle = thread::Builder::new()
            .name("dock-native-tray".into())
            .spawn(move || {
                // Shell icon reads can otherwise select an incompatible apartment before UIA.
                let _apartment = match ethra_win32::tray::ComApartment::enter_mta() {
                    Ok(apartment) => apartment,
                    Err(error) => {
                        let _ = ready.send(Err(io::Error::other(error)));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                while let Ok(request) = requests.recv() {
                    if worker_host.stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let event = match request {
                        Request::Native(anchor) => ResultEvent::Native(
                            ethra_win32::tray::open_native_tray(anchor, worker_host.as_ref()),
                        ),
                        Request::Refresh(generation) => {
                            if generation != latest.load(Ordering::Acquire) {
                                continue;
                            }
                            let apps = read_entries(|| {
                                generation == latest.load(Ordering::Acquire)
                                    && !worker_host.stopping.load(Ordering::Acquire)
                            });
                            if generation != latest.load(Ordering::Acquire) {
                                continue;
                            }
                            ResultEvent::Entries(generation, apps)
                        }
                        Request::Activate {
                            id,
                            context,
                            generation,
                        } => ResultEvent::Activation {
                            generation,
                            context,
                            result: interact(&id, context, worker_host.as_ref()),
                        },
                        Request::Restore { key, path, managed } => {
                            restore_or_launch(&key, &path, managed, &worker_host);
                            ResultEvent::Restored(key)
                        }
                        Request::Notifications => ResultEvent::Notifications(open_action_center()),
                    };
                    if events.send(event).is_err() {
                        break;
                    }
                }
            })?;
        startup.recv().map_err(io::Error::other)??;
        Ok(Self {
            commands: Some(commands),
            results,
            handle: Some(handle),
            host,
            generation,
        })
    }

    pub fn invalidate(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn refresh(&self) -> Result<u64, String> {
        let generation = self.invalidate();
        self.send(Request::Refresh(generation))?;
        Ok(generation)
    }

    pub fn activate(&self, id: String, context: bool, generation: u64) -> Result<(), String> {
        self.send(Request::Activate {
            id,
            context,
            generation,
        })
    }

    pub fn restore(&self, key: String, path: String, managed: bool) -> Result<(), String> {
        self.send(Request::Restore { key, path, managed })
    }

    pub fn open_native(&self, anchor: POINT) -> Result<(), String> {
        self.send(Request::Native(anchor))
    }

    pub fn open_notifications(&self) -> Result<(), String> {
        self.send(Request::Notifications)
    }

    fn send(&self, request: Request) -> Result<(), String> {
        self.commands
            .as_ref()
            .ok_or("Windows tray is stopping")?
            .send(request)
            .map_err(|_| "Windows tray is unavailable".into())
    }

    pub fn drain(&self) -> impl Iterator<Item = ResultEvent> + '_ {
        self.results.try_iter()
    }

    pub fn stop(&mut self) {
        self.host.stopping.store(true, Ordering::Release);
        drop(self.commands.take());
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                eprintln!("Dock native tray worker panicked");
            }
        }
    }
}

impl Drop for TrayWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn can_restore(path: &str) -> bool {
    let exe = Path::new(path);
    exe.is_absolute()
        && exe
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        && !ethra_core::dock::is_browser_host(path)
}

fn unique_target<'a>(path: &str, apps: &'a [ethra_core::tray::TrayApp]) -> Option<&'a str> {
    let mut ids = apps
        .iter()
        .filter(|app| app.path.eq_ignore_ascii_case(path))
        .flat_map(|app| app.tray_ids.iter());
    let id = ids.next()?;
    ids.next().is_none().then_some(id.as_str())
}

fn restore_or_launch(key: &str, path: &str, managed: bool, host: &DockTrayHost) {
    use crate::dock::{menu, read_items};
    use ethra_core::dock::item_key;

    let apps = enumerate_with_name_resolver(friendly_name);
    // Re-resolve the pin after the scan and before a fallback. A window may
    // have appeared while the click was queued behind another interaction.
    let resolve = || {
        if host.cancel_menu_wait() {
            return None;
        }
        read_items(None)
            .into_iter()
            .find(|item| item_key(&item.app) == key && item.app.path.eq_ignore_ascii_case(path))
            .map(|item| item.app)
    };
    let Some(mut app) = resolve() else { return };
    if app.hwnd.is_none() {
        if let Some(id) = unique_target(path, &apps) {
            // Do not show arbitrary hidden HWNDs (often message-only).
            // Use the same UIA default action as a left click in the tray.
            match interact(id, false, host) {
                Ok(()) => {
                    // UIA acknowledgement may precede the restored top-level
                    // window. Keep repeated clicks coalesced while it appears.
                    for _ in 0..5 {
                        thread::sleep(std::time::Duration::from_millis(80));
                        let Some(current) = resolve() else { return };
                        if let Some(hwnd) = current.hwnd {
                            let _ = ethra_win32::alttab::switch_to_window(hwnd);
                            break;
                        }
                    }
                    return;
                }
                Err(error) => eprintln!("Dock tray restore failed: {error}"),
            }
            let Some(current) = resolve() else { return };
            app = current;
        }
    }
    if let Some(hwnd) = app.hwnd {
        let _ = ethra_win32::alttab::switch_to_window(hwnd);
    } else {
        menu::launch(&app, managed);
    }
}

fn friendly_name(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

fn read_entries(active: impl Fn() -> bool) -> Vec<Entry> {
    enumerate_with_name_resolver(friendly_name)
        .into_iter()
        .take_while(|_| active())
        .filter_map(|app| {
            let id = app.tray_ids.into_iter().next()?;
            let hwnd = app.window_handles.first().copied().unwrap_or_default();
            Some(Entry {
                id,
                name: app.name,
                icon: get_window_icon_rgba(hwnd, &app.path),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_matches_only_one_icon_by_full_executable_path() {
        let mut app = ethra_core::tray::TrayApp {
            name: "Chat".into(),
            path: r"C:\Apps\Chat.exe".into(),
            tray_ids: vec!["42".into()],
            window_handles: vec![],
        };
        assert!(can_restore(&app.path));
        assert!(!can_restore(r"C:\Apps\chrome.exe"));
        assert!(!can_restore("app!pwa"));
        assert_eq!(
            unique_target(r"c:\apps\CHAT.EXE", std::slice::from_ref(&app)),
            Some("42")
        );
        assert_eq!(
            unique_target(r"C:\Other\Chat.exe", std::slice::from_ref(&app)),
            None
        );
        app.tray_ids.push("43".into());
        assert_eq!(unique_target(r"C:\Apps\Chat.exe", &[app]), None);
    }

    #[test]
    fn shutdown_cancels_menu_wait_but_retains_lease_until_exposure_drops() {
        let host = DockTrayHost::default();
        let bounds = RECT {
            left: 0,
            top: 950,
            right: 1920,
            bottom: 1000,
        };
        host.prepare_takeover().unwrap().record_lease(Some(bounds));
        assert!(host.try_begin_interaction());
        assert!(host.prepare_takeover().is_none());
        host.stopping.store(true, Ordering::Release);
        assert!(host.cancel_menu_wait());
        assert!(!host.is_shutting_down());
        assert!(host.taskbar_is_hidden());
        assert_eq!(host.original_tray_rect(), Some(bounds));
        host.set_interaction_active(false);
        assert!(host.is_shutting_down());
        assert!(!host.try_begin_interaction());
    }
}
