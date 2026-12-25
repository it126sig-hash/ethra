use crate::bridge::sync_overlay_click_through;
use crate::models::rgba_to_slint_image;
use crate::{MixerTileRow, OverlayWindow};
use ethra_core::audio::{AudioSessionInfo, OverlayHudEvent};
use ethra_core::settings::EthraSettings;
use ethra_win32::audio::{
    get_audio_sessions, get_master_volume, hide_native_osd, set_app_mute, set_app_volume,
    set_master_volume, start_volume_poll_worker,
};
use ethra_win32::brightness::{get_brightness, set_brightness, start_brightness_poll_worker};
use ethra_win32::icon::get_window_icon_rgba;
use slint::{ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
struct ControlsUiState {
    hide_timer: Option<Timer>,
    sessions: Vec<AudioSessionInfo>,
}

thread_local! {
    static CONTROLS_STATE: RefCell<Option<Rc<RefCell<ControlsUiState>>>> = const { RefCell::new(None) };
}

pub fn apply_controls_settings(ui: &OverlayWindow, settings: &EthraSettings) {
    ui.set_volume_overlay_enabled(settings.volume_overlay_enabled);
    ui.set_brightness_overlay_enabled(settings.brightness_overlay_enabled);
    ui.set_corners_enabled(settings.corners_enabled);
    ui.set_corner_size(settings.corner_size as f32);
}

pub fn init_controls_bridge(ui: &OverlayWindow, settings: &EthraSettings) {
    let state = Rc::new(RefCell::new(ControlsUiState::default()));
    CONTROLS_STATE.with(|cell| {
        *cell.borrow_mut() = Some(Rc::clone(&state));
    });

    apply_controls_settings(ui, settings);

    // Seed initial volume/brightness off the main thread so COM MTA/WMI never runs on the STA UI thread.
    {
        let weak_seed = ui.as_weak();
        std::thread::spawn(move || {
            let (init_vol, init_muted) = get_master_volume();
            let init_bright = get_brightness();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_seed.upgrade() {
                    ui.set_controls_volume(init_vol);
                    ui.set_controls_muted(init_muted);
                    if let Some(b) = init_bright {
                        ui.set_controls_brightness(b as i32);
                    }
                }
            });
        });
    }

    // Volume slider change
    {
        let ui_weak = ui.as_weak();
        let state_ref = Rc::clone(&state);
        ui.on_controls_volume_changed(move |vol| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let clamped = vol.clamp(0.0, 1.0);
            ui.set_controls_volume(clamped);
            ui.set_controls_muted(clamped <= 0.001);
            show_controls_with_auto_hide(&ui, &state_ref);
            std::thread::spawn(move || set_master_volume(clamped));
        });
    }

    // Brightness slider change
    {
        let ui_weak = ui.as_weak();
        let state_ref = Rc::clone(&state);
        ui.on_controls_brightness_changed(move |val| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let clamped = val.clamp(0, 100);
            ui.set_controls_brightness(clamped);
            show_controls_with_auto_hide(&ui, &state_ref);
            std::thread::spawn(move || set_brightness(clamped as u32));
        });
    }

    // Toggle per-app volume mixer
    {
        let ui_weak = ui.as_weak();
        let state_ref = Rc::clone(&state);
        ui.on_controls_toggle_mixer(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let next = !ui.get_mixer_expanded();
            ui.set_mixer_expanded(next);
            if next {
                state_ref.borrow_mut().hide_timer = None;
                refresh_mixer_sessions(&ui, &state_ref);
            } else {
                schedule_auto_hide(&ui, &state_ref);
            }
        });
    }

    // Per-app volume slider
    {
        let ui_weak = ui.as_weak();
        let state_ref = Rc::clone(&state);
        ui.on_controls_app_volume_changed(move |pid, vol| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let clamped = vol.clamp(0.0, 1.0);
            {
                let mut st = state_ref.borrow_mut();
                for s in &mut st.sessions {
                    if s.pid as i32 == pid {
                        s.volume = clamped;
                        if clamped > 0.0 {
                            s.is_muted = false;
                        }
                    }
                }
                let sessions_clone = st.sessions.clone();
                drop(st);
                rebuild_mixer_rows(&ui, &sessions_clone);
            }
            std::thread::spawn(move || set_app_volume(pid as u32, clamped));
        });
    }

    // Per-app mute toggle
    {
        let ui_weak = ui.as_weak();
        let state_ref = Rc::clone(&state);
        ui.on_controls_app_mute_toggled(move |pid| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let mut next_muted = false;
            {
                let mut st = state_ref.borrow_mut();
                for s in &mut st.sessions {
                    if s.pid as i32 == pid {
                        s.is_muted = !s.is_muted;
                        next_muted = s.is_muted;
                    }
                }
                let sessions_clone = st.sessions.clone();
                drop(st);
                rebuild_mixer_rows(&ui, &sessions_clone);
            }
            std::thread::spawn(move || set_app_mute(pid as u32, next_muted));
        });
    }

    // Outside click hides controls & mixer
    {
        let ui_weak = ui.as_weak();
        let state_ref = Rc::clone(&state);
        ui.on_controls_outside_click(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            hide_controls(&ui, &state_ref);
        });
    }

    // Start volume & brightness poll workers
    let weak_hud = ui.as_weak();
    let hud_cb: Arc<dyn Fn(OverlayHudEvent) + Send + Sync> = Arc::new(move |ev| {
        let w = weak_hud.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = w.upgrade() else {
                return;
            };
            CONTROLS_STATE.with(|cell| {
                if let Some(state_ref) = cell.borrow().as_ref() {
                    handle_hud_event(&ui, state_ref, ev);
                }
            });
        });
    });

    start_volume_poll_worker(Arc::clone(&hud_cb));
    start_brightness_poll_worker(hud_cb);
}

fn handle_hud_event(
    ui: &OverlayWindow,
    state_ref: &Rc<RefCell<ControlsUiState>>,
    event: OverlayHudEvent,
) {
    match event {
        OverlayHudEvent::VolumeChanged { volume, is_muted } => {
            if !ui.get_volume_overlay_enabled() {
                return;
            }
            hide_native_osd();
            ui.set_controls_volume(volume);
            ui.set_controls_muted(is_muted);
            show_controls_with_auto_hide(ui, state_ref);
        }
        OverlayHudEvent::BrightnessChanged { brightness } => {
            if !ui.get_brightness_overlay_enabled() {
                return;
            }
            hide_native_osd();
            ui.set_controls_brightness(brightness as i32);
            show_controls_with_auto_hide(ui, state_ref);
        }
    }
}

fn show_controls_with_auto_hide(ui: &OverlayWindow, state_ref: &Rc<RefCell<ControlsUiState>>) {
    ui.set_controls_visible(true);
    sync_overlay_click_through(ui);
    if !ui.get_mixer_expanded() {
        schedule_auto_hide(ui, state_ref);
    }
}

fn schedule_auto_hide(ui: &OverlayWindow, state_ref: &Rc<RefCell<ControlsUiState>>) {
    let weak = ui.as_weak();
    let timer = Timer::default();
    let state_weak = Rc::clone(state_ref);
    timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(2000),
        move || {
            if let Some(ui) = weak.upgrade() {
                if !ui.get_mixer_expanded() {
                    hide_controls(&ui, &state_weak);
                }
            }
        },
    );
    state_ref.borrow_mut().hide_timer = Some(timer);
}

fn hide_controls(ui: &OverlayWindow, state_ref: &Rc<RefCell<ControlsUiState>>) {
    state_ref.borrow_mut().hide_timer = None;
    ui.set_mixer_expanded(false);
    ui.set_controls_visible(false);
    sync_overlay_click_through(ui);
}

fn refresh_mixer_sessions(ui: &OverlayWindow, state_ref: &Rc<RefCell<ControlsUiState>>) {
    let sessions = get_audio_sessions();
    state_ref.borrow_mut().sessions = sessions.clone();
    rebuild_mixer_rows(ui, &sessions);
}

fn rebuild_mixer_rows(ui: &OverlayWindow, sessions: &[AudioSessionInfo]) {
    let rows: Vec<MixerTileRow> = sessions
        .iter()
        .map(|s| {
            let icon_data = s
                .process_path
                .as_deref()
                .and_then(|p| get_window_icon_rgba(0, p));
            let (icon, has_icon) = match icon_data {
                Some(ref rgba) => (rgba_to_slint_image(rgba), true),
                None => (Image::default(), false),
            };
            let initial = s
                .name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_string());
            MixerTileRow {
                pid: s.pid as i32,
                name: SharedString::from(s.name.as_str()),
                initial: SharedString::from(initial),
                volume: s.volume,
                is_muted: s.is_muted,
                icon,
                has_icon,
            }
        })
        .collect();
    ui.set_mixer_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
}
