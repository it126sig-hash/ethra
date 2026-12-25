//! Single bounded, replaceable Alt+Tab load request; native work never runs on the UI thread.
use super::{finish_load, OverlayWindow, UI_STATE};
use ethra_core::alttab::AltTabOpenPayload;
use ethra_win32::alttab::{get_alttab_windows, HookThreadError};
use ethra_win32::icon::{application_icon, switcher_icon};
use slint::Weak;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

pub(super) struct LoadRequest {
    pub(super) generation: u64,
    pub(super) payload: AltTabOpenPayload,
}

#[derive(Default)]
pub(super) struct LoaderState {
    pub(super) pending: Option<LoadRequest>,
    icons: Option<(u64, Vec<PathBuf>)>,
    stopping: bool,
}

#[derive(Default)]
pub(super) struct LoaderMailbox {
    pub(super) state: Mutex<LoaderState>,
    pub(super) changed: Condvar,
    pub(super) generation: AtomicU64,
}

pub(super) struct WindowLoader {
    pub(super) mailbox: Arc<LoaderMailbox>,
    thread: Option<JoinHandle<()>>,
}

impl LoaderMailbox {
    pub(super) fn request_icons(&self, generation: u64, paths: Vec<PathBuf>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.icons = (!paths.is_empty()).then_some((generation, paths));
        self.changed.notify_one();
    }

    // Resolve only the leading matches, in small batches. The same worker gives a
    // newly opened drawer priority over any outstanding shortcut icon requests.
    fn load_icons(&self, weak: &Weak<OverlayWindow>, generation: u64, paths: Vec<PathBuf>) {
        for batch in paths.chunks(6) {
            if self.generation.load(Ordering::Acquire) != generation
                || self
                    .state
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .icons
                    .is_some()
            {
                return;
            }
            let icons: Vec<_> = batch
                .iter()
                .map(|path| (path.clone(), application_icon(&path.to_string_lossy())))
                .collect();
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                UI_STATE.with(|cell| {
                    let Some(state) = cell.borrow().clone() else {
                        return;
                    };
                    let mut st = state.borrow_mut();
                    if st.generation != generation {
                        return;
                    }
                    let Some(launcher) = st.launcher.as_mut() else {
                        return;
                    };
                    for (path, icon) in icons {
                        launcher
                            .icons
                            .insert(path, icon.as_ref().map(super::rgba_to_slint_image));
                    }
                    super::launcher::render(&ui, &st);
                });
            });
        }
    }
}

impl WindowLoader {
    pub(super) fn start(weak: Weak<OverlayWindow>) -> Result<Self, HookThreadError> {
        let mailbox = Arc::new(LoaderMailbox::default());
        let worker = Arc::clone(&mailbox);
        let thread = std::thread::Builder::new()
            .name("ethra-alttab-load".into())
            .spawn(move || {
                let apartment = unsafe {
                    windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_MULTITHREADED,
                    )
                };
                loop {
                    let request = {
                        let mut state = worker.state.lock().unwrap_or_else(|p| p.into_inner());
                        while state.pending.is_none() && state.icons.is_none() && !state.stopping {
                            state = worker
                                .changed
                                .wait(state)
                                .unwrap_or_else(|p| p.into_inner());
                        }
                        if state.stopping {
                            break;
                        }
                        if let Some(request) = state.pending.take() {
                            state.icons = None;
                            request
                        } else {
                            let (generation, paths) = state.icons.take().unwrap();
                            drop(state);
                            worker.load_icons(&weak, generation, paths);
                            continue;
                        }
                    };
                    let windows = get_alttab_windows();
                    let mut icons = HashMap::new();
                    for window in &windows {
                        if worker.generation.load(Ordering::Acquire) != request.generation {
                            break;
                        }
                        icons.insert(window.hwnd, switcher_icon(window.hwnd, &window.path));
                    }
                    if worker.generation.load(Ordering::Acquire) != request.generation {
                        continue;
                    }
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else {
                            return;
                        };
                        UI_STATE.with(|cell| {
                            let state = cell.borrow().clone();
                            if let Some(state) = state {
                                finish_load(&ui, &state, request, windows, icons);
                            }
                        });
                    });
                }
                if apartment.is_ok() {
                    unsafe { windows::Win32::System::Com::CoUninitialize() };
                }
            })
            .map_err(|error| HookThreadError::new(format!("start Alt+Tab loader: {error}")))?;
        Ok(Self {
            mailbox,
            thread: Some(thread),
        })
    }

    pub(super) fn shutdown(&mut self) {
        self.mailbox.generation.fetch_add(1, Ordering::AcqRel);
        {
            let mut state = self.mailbox.state.lock().unwrap_or_else(|p| p.into_inner());
            state.stopping = true;
            state.pending = None;
        }
        self.mailbox.changed.notify_one();
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("Alt+Tab loader panicked");
            }
        }
    }
}

impl Drop for WindowLoader {
    fn drop(&mut self) {
        self.shutdown();
    }
}
