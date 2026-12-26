mod holidays;
mod tray;
mod start;

use super::preview::{contains, window_rect};
use crate::notch::{current_local_date, month_grid, month_label, CalendarDate};
use crate::{rgba_to_slint_image, DockQuickPanelWindow, DockSystemRow, DockTrayEntry, DockWindow};
use ethra_core::types::ScreenRect;
use ethra_win32::dock_quick_system::{
    DeviceAction, DockQuickSystem, QuickCommand, QuickSnapshot, QuickTab,
};
use ethra_win32::window::{apply_overlay_styles, get_target_monitor_rect, hwnd_from_handle};
use slint::winit_030::{winit::platform::windows::WindowExtWindows, WinitWindowAccessor};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, PhysicalPosition, PhysicalSize, SharedString,
    Timer, TimerMode, VecModel,
};
use std::cell::RefCell;
use std::error::Error;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SW_SHOWNORMAL};

pub(super) use tray::{native_taskbar_rect, DockTrayHost};
use tray::{ResultEvent, TrayWorker};

const EAR: f32 = 16.0;
const SHADOW: f32 = 18.0;
const MORPH_POLL: Duration = Duration::from_millis(16);
const MORPH_TIME: Duration = Duration::from_millis(260);
const HEIGHT_TIME: Duration = Duration::from_millis(180);
const PANEL_POLL: Duration = Duration::from_millis(35);
const RAIL_POLL: Duration = Duration::from_millis(250);
const TRAY_TAB: i32 = 5;
const START_TAB: i32 = 6;
const NOTIFICATION_REPEAT: Duration = Duration::from_millis(450);

// Delay writes until rapid pointer or key changes settle. Each control keeps
// its own final value, even when the panel closes before the next tick.
#[derive(Default)]
struct LevelInput {
    pending: Option<i32>,
    changed: Option<Instant>,
}

impl LevelInput {
    fn edit(&mut self, level: i32) {
        self.pending = Some(level.clamp(0, 100));
        self.changed = Some(Instant::now());
    }

    fn take_ready(&mut self, now: Instant) -> Option<i32> {
        if now.duration_since(self.changed?) < Duration::from_millis(65) {
            return None;
        }
        let level = self.pending.take()?;
        self.changed = Some(now);
        Some(level)
    }

    fn accepts_snapshot(&self, now: Instant) -> bool {
        self.pending.is_none()
            && self
                .changed
                .is_none_or(|time| now.duration_since(time) >= Duration::from_millis(450))
    }
}

#[test]
fn slider_edits_keep_latest_value_and_ignore_overlapping_poll() {
    let mut input = LevelInput::default();
    input.edit(10);
    input.edit(85);
    let start = input.changed.unwrap();
    assert_eq!(input.take_ready(start), None);
    let sent = start + Duration::from_millis(100);
    assert_eq!(input.take_ready(sent), Some(85));
    assert_eq!(input.take_ready(sent), None);
    assert!(!input.accepts_snapshot(sent));
    assert!(input.accepts_snapshot(sent + Duration::from_secs(1)));
}

pub(super) struct QuickPanel {
    volume: LevelInput,
    brightness: LevelInput,
    window: DockQuickPanelWindow,
    system: DockQuickSystem,
    tray: TrayWorker,
    tray_generation: u64,
    tray_ready: bool,
    tray_interaction: bool,
    start_folders: Vec<start::FolderLink>,
    start_receiver: Option<std::sync::mpsc::Receiver<start::StartEvent>>,
    start_action: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    start_confirmation: start::Confirmation,
    escape_was_down: bool,
    restoring: std::collections::HashSet<String>,
    notification_requested: bool,
    notification_in_flight: bool,
    last_notification: Option<Instant>,
    timer: Timer,
    calendar: CalendarDate,
    today: CalendarDate,
    wifi_rows: Rc<VecModel<DockSystemRow>>,
    bluetooth_rows: Rc<VecModel<DockSystemRow>>,
    power_rows: Rc<VecModel<DockSystemRow>>,
    placement: Option<Placement>,
    bounds: Option<BoundsMotion>,
    morph: Morph,
    last_clock: Option<(u16, u16, u16)>,
    button_was_down: bool,
    message: Option<(String, Instant)>,
}

#[derive(Clone, Copy, PartialEq)]
struct Placement {
    rail: RECT,
    scale: f32,
    width: f32,
    height: f32,
    attach_top: bool,
    tray_anchor: Option<i32>,
}

struct Morph {
    open: bool,
    linear: f32,
    sampled_at: Instant,
}

impl Morph {
    fn new(now: Instant) -> Self {
        Self {
            open: false,
            linear: 0.0,
            sampled_at: now,
        }
    }

    fn set_open(&mut self, open: bool, now: Instant) {
        self.advance(now);
        self.open = open;
    }

    fn advance(&mut self, now: Instant) -> f32 {
        let distance = (now - self.sampled_at).as_secs_f32() / MORPH_TIME.as_secs_f32();
        self.sampled_at = now;
        let direction = if self.open { 1.0 } else { -1.0 };
        self.linear = (self.linear + distance * direction).clamp(0.0, 1.0);
        self.linear * self.linear * (3.0 - 2.0 * self.linear)
    }
}

struct BoundsMotion {
    current: RECT,
    from: RECT,
    target: RECT,
    started_at: Instant,
}

impl BoundsMotion {
    fn new(from: RECT, target: RECT, now: Instant) -> Self {
        Self {
            current: from,
            from,
            target,
            started_at: now,
        }
    }

    fn sample(&self, now: Instant) -> RECT {
        let t = ((now - self.started_at).as_secs_f32() / HEIGHT_TIME.as_secs_f32()).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        let interpolate = |from: i32, to: i32| from + ((to - from) as f32 * eased).round() as i32;
        RECT {
            right: interpolate(self.from.right, self.target.right),
            top: interpolate(self.from.top, self.target.top),
            bottom: interpolate(self.from.bottom, self.target.bottom),
            ..self.target
        }
    }
}

pub(super) fn install(
    dock: &DockWindow,
    dismiss_preview: impl Fn() + 'static,
    tray_host: Arc<DockTrayHost>,
) -> Result<Rc<RefCell<QuickPanel>>, Box<dyn Error>> {
    let popup = DockQuickPanelWindow::new()?;
    popup.set_progress(0.0);
    let today = local_calendar_date();
    let wifi_rows = Rc::new(VecModel::default());
    let bluetooth_rows = Rc::new(VecModel::default());
    let power_rows = Rc::new(VecModel::default());
    popup.set_wifi_rows(wifi_rows.clone().into());
    popup.set_bluetooth_rows(bluetooth_rows.clone().into());
    popup.set_power_rows(power_rows.clone().into());
    let panel = Rc::new(RefCell::new(QuickPanel {
        volume: LevelInput::default(),
        brightness: LevelInput::default(),
        window: popup.clone_strong(),
        system: DockQuickSystem::start()?,
        tray: TrayWorker::start(tray_host)?,
        tray_generation: 0,
        tray_ready: false,
        tray_interaction: false,
        start_folders: Vec::new(),
        start_receiver: None,
        start_action: None,
        start_confirmation: start::Confirmation::default(),
        escape_was_down: false,
        restoring: Default::default(),
        notification_requested: false,
        notification_in_flight: false,
        last_notification: None,
        timer: Timer::default(),
        calendar: today,
        today,
        wifi_rows,
        bluetooth_rows,
        power_rows,
        placement: None,
        bounds: None,
        morph: Morph::new(Instant::now()),
        last_clock: None,
        button_was_down: false,
        message: None,
    }));
    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    panel
        .borrow()
        .timer
        .start(TimerMode::Repeated, RAIL_POLL, move || {
            if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
                panel.borrow_mut().tick(&dock);
            }
        });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    let dismiss_preview = Rc::new(dismiss_preview);
    let dismiss_before_tab = Rc::clone(&dismiss_preview);
    dock.on_system_tab(move |tab| {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            let mut panel = panel.borrow_mut();
            if dock.get_active_system_tab() == tab && panel.morph.open {
                panel.close(&dock);
            } else {
                dismiss_before_tab();
                panel.open(&dock, tab);
            }
        }
    });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    let start_rail = dock.as_weak();
    let start_panel = Rc::downgrade(&panel);
    let dismiss_start_preview = Rc::clone(&dismiss_preview);
    dock.on_open_start_menu(move || {
        if let (Some(panel), Some(dock)) = (start_panel.upgrade(), start_rail.upgrade()) {
            let mut panel = panel.borrow_mut();
            if dock.get_active_system_tab() == START_TAB && panel.morph.open {
                panel.close(&dock);
            } else {
                dismiss_start_preview();
                panel.open(&dock, START_TAB);
            }
        }
    });

    dock.on_open_native_tray(move || {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            dismiss_preview();
            panel.borrow_mut().open_native_tray(&dock);
        }
    });

    let weak = Rc::downgrade(&panel);
    dock.on_open_notifications(move || {
        if let Some(panel) = weak.upgrade() {
            panel.borrow_mut().request_notifications();
        }
    });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    popup.on_select_tab(move |tab| {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            let mut panel = panel.borrow_mut();
            if dock.get_active_system_tab() != tab || !panel.morph.open {
                panel.open(&dock, tab);
            }
        }
    });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    let close = move || {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            panel.borrow_mut().close(&dock);
        }
    };
    popup.on_close_panel(close.clone());
    popup.window().on_close_requested(move || {
        close();
        CloseRequestResponse::KeepWindowShown
    });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    popup.on_action(move |action| {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            panel.borrow_mut().action(&dock, action.as_str());
        }
    });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    popup.on_activate_row(move |tab, id, action| {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            panel
                .borrow_mut()
                .activate_row(&dock, tab, id.as_str(), action.as_str());
        }
    });

    let rail = dock.as_weak();
    let weak = Rc::downgrade(&panel);
    let start_rail = dock.as_weak();
    let start_panel = Rc::downgrade(&panel);
    popup.on_start_folder(move |id| {
        if let (Some(panel), Some(dock)) = (start_panel.upgrade(), start_rail.upgrade()) {
            panel.borrow_mut().open_start_folder(&dock, id.as_str());
        }
    });
    let unpin_rail = dock.as_weak();
    let unpin_panel = Rc::downgrade(&panel);
    popup.on_start_unpin(move |id| {
        if let (Some(panel), Some(dock)) = (unpin_panel.upgrade(), unpin_rail.upgrade()) {
            panel.borrow_mut().unpin_start_folder(&dock, id.as_str());
        }
    });
    let start_rail = dock.as_weak();
    let start_panel = Rc::downgrade(&panel);
    popup.on_start_action(move |action| {
        if let (Some(panel), Some(dock)) = (start_panel.upgrade(), start_rail.upgrade()) {
            panel.borrow_mut().handle_start_action(&dock, action.as_str());
        }
    });

    popup.on_tray_activate(move |id, context| {
        if let (Some(panel), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
            panel
                .borrow_mut()
                .activate_tray(&dock, id.as_str(), context);
        }
    });

    let weak = Rc::downgrade(&panel);
    popup.on_change_volume(move |level| {
        if let Some(panel) = weak.upgrade() {
            let mut panel = panel.borrow_mut();
            panel.volume.edit(level);
            panel.window.set_volume(level);
        }
    });

    let weak = Rc::downgrade(&panel);
    popup.on_change_brightness(move |level| {
        if let Some(panel) = weak.upgrade() {
            let mut panel = panel.borrow_mut();
            panel.brightness.edit(level);
            panel.window.set_brightness(level);
        }
    });

    let weak = Rc::downgrade(&panel);
    popup.on_shift_month(move |direction| {
        if let Some(panel) = weak.upgrade() {
            let mut panel = panel.borrow_mut();
            panel.calendar.shift_month(direction.signum());
            panel.render_calendar();
        }
    });
    Ok(panel)
}

impl QuickPanel {
    pub(super) fn stop_native_tray(&mut self) {
        self.tray.stop();
    }

    fn open(&mut self, dock: &DockWindow, tab: i32) {
        let kind = tab_kind(tab);
        if kind.is_none() && tab != TRAY_TAB && tab != START_TAB {
            return;
        }
        if self.notification_requested || self.notification_in_flight {
            return;
        }
        let Some(rail) = window_rect(dock.window()) else {
            return;
        };
        let now = Instant::now();
        self.message = None;
        self.window.set_status_message("".into());
        if dock.get_active_system_tab() == TRAY_TAB && tab != TRAY_TAB {
            self.tray_generation = self.tray.invalidate();
        }
        self.window.set_selected_id(Default::default());
        self.cancel_start_confirmation();
        self.window.set_tab(tab);
        if tab == START_TAB { self.refresh_start(); self.escape_was_down = escape_pressed(); }
        if let Some(kind) = kind {
            self.prepare_rows(kind);
        }
        if kind == Some(QuickTab::Calendar) {
            self.today = local_calendar_date();
            self.calendar = self.today;
            self.render_calendar();
            self.refresh_calendar_time();
        }
        dock.set_active_system_tab(tab);
        self.morph.set_open(true, now);
        self.place(dock, rail, now);
        if !self.window.window().is_visible() {
            if !show_panel(&self.window) {
                self.finish_close(dock);
                return;
            }
            // Winit can apply its initial native bounds when the window is shown.
            self.placement = None;
            self.morph.sampled_at = Instant::now();
        }
        self.button_was_down = pointer_pressed();
        self.timer.set_interval(MORPH_POLL);
        self.send(QuickCommand::SetTab(kind));
        if tab == TRAY_TAB {
            self.refresh_tray();
        }
    }

    fn close(&mut self, dock: &DockWindow) {
        if self.morph.open {
            self.cancel_start_confirmation();
            self.morph.set_open(false, Instant::now());
            if dock.get_active_system_tab() == TRAY_TAB {
                self.tray_generation = self.tray.invalidate();
            }
            let _ = self.system.send(QuickCommand::SetTab(None));
            self.timer.set_interval(MORPH_POLL);
            if self.morph.linear <= 0.0 {
                self.finish_close(dock);
            }
        }
    }

    fn finish_close(&mut self, dock: &DockWindow) {
        let _ = self.window.hide();
        self.morph = Morph::new(Instant::now());
        self.window.set_progress(0.0);
        self.placement = None;
        self.bounds = None;
        self.timer.set_interval(RAIL_POLL);
        dock.set_active_system_tab(-1);
    }

    fn tick(&mut self, dock: &DockWindow) {
        let now = Instant::now();
        if let Some(value) = self.volume.take_ready(now) {
            self.send(QuickCommand::SetVolume(value));
        }
        if let Some(value) = self.brightness.take_ready(now) {
            self.send(QuickCommand::SetBrightness(value));
        }
        self.poll_start(dock);
        let tray_events: Vec<_> = self.tray.drain().collect();
        for event in tray_events {
            self.apply_tray_event(dock, event);
        }
        if let Some(snapshot) = self.system.take_snapshot() {
            self.apply_snapshot(dock, snapshot);
        }
        if let Some(error) = self.system.take_error() {
            self.report_error(error);
        }
        if self.notification_requested && self.morph.open {
            self.close(dock);
        }
        if dock.get_active_system_tab() < 0 {
            self.dispatch_notifications();
            return;
        }
        let now = Instant::now();
        let progress = self.morph.advance(now);
        if !self.morph.open && self.morph.linear <= 0.0 {
            self.finish_close(dock);
            self.dispatch_notifications();
            return;
        }
        if self.window.get_progress() != progress {
            self.window.set_progress(progress);
            self.window.window().request_redraw();
        }
        let Some(rail) = window_rect(dock.window()) else {
            self.close(dock);
            return;
        };
        self.place(dock, rail, now);
        if !self.morph.open {
            return;
        }
        let animating = self.morph.linear < 1.0
            || self
                .bounds
                .as_ref()
                .is_some_and(|bounds| bounds.current != bounds.target);
        let interval = if animating { MORPH_POLL } else { PANEL_POLL };
        if self.timer.interval() != interval {
            self.timer.set_interval(interval);
        }
        if dock.get_active_system_tab() == 4 {
            self.refresh_calendar_time();
        }
        if dock.get_active_system_tab() == START_TAB {
            let escape = escape_pressed();
            if escape && !self.escape_was_down { self.close(dock); }
            self.escape_was_down = escape;
        }
        let down = pointer_pressed();
        if down && !self.button_was_down && !self.tray_interaction {
            let mut pointer = POINT::default();
            if unsafe { GetCursorPos(&mut pointer) }.is_ok()
                && (!contains(rail, pointer) || (dock.get_active_system_tab() == START_TAB
                    && (pointer.y as f32 - (rail.top as f32 + dock.get_start_center_y() * dock.window().scale_factor())).abs() > 20.0 * dock.window().scale_factor()))
                && !window_rect(self.window.window()).is_some_and(|rect| {
                    body_contains(
                        rect,
                        dock.window().scale_factor(),
                        progress,
                        self.window.get_anchor_y(),
                        self.window.get_tab() == START_TAB,
                        pointer,
                    )
                })
            {
                self.close(dock);
            }
        }
        self.button_was_down = down;
        self.refresh_status();
    }

    fn place(&mut self, dock: &DockWindow, rail: RECT, now: Instant) {
        let placement = Placement {
            rail,
            scale: dock.window().scale_factor(),
            width: self.window.get_panel_width(),
            height: self.window.get_panel_height(),
            attach_top: self.window.get_tab() == START_TAB,
            tray_anchor: (self.window.get_tab() == TRAY_TAB).then(|| {
                let scale = dock.window().scale_factor();
                dock.get_system_tab_centers().row_data(TRAY_TAB as usize)
                    .map_or(rail.bottom, |y| rail.top + (y * scale).round() as i32)
            }),
        };
        let mut force = self.placement.is_none();
        if self.placement != Some(placement) {
            self.placement = Some(placement);
            let monitor = monitor_for_rail(rail);
            let target = panel_bounds(placement, monitor.clone());
            if self
                .bounds
                .as_ref()
                .is_none_or(|bounds| bounds.target != target)
            {
                let mut from = self.bounds.as_ref().map_or(target, |bounds| bounds.current);
                if placement.attach_top {
                    let height = (from.bottom - from.top).clamp(1, monitor.height.max(1));
                    let width = (from.right - from.left).clamp(1, (monitor.x + monitor.width.max(1)) - target.left);
                    force |= from.top != target.top || from.left != target.left || from.bottom != target.top + height || from.right != target.left + width;
                    from.left = target.left;
                    from.right = target.left + width;
                    from.top = target.top;
                    from.bottom = target.top + height;
                }
                // A switch to the tray must move the native window immediately
                // to the chevron's monitor, then animate subsequent height changes.
                if placement.tray_anchor.is_some() {
                    let height = (from.bottom - from.top).clamp(1, monitor.height.max(1));
                    let center = placement.tray_anchor.unwrap();
                    from.top = (center - height / 2).clamp(monitor.y, monitor.y + monitor.height.max(1) - height);
                    from.bottom = from.top + height;
                    force = true;
                }
                self.bounds = Some(BoundsMotion::new(from, target, now));
            }
        }
        if let Some(bounds) = &mut self.bounds {
            let next = bounds.sample(now);
            if force || next != bounds.current {
                let window = self.window.window();
                window.set_size(PhysicalSize::new(
                    (next.right - next.left) as u32,
                    (next.bottom - next.top) as u32,
                ));
                window.set_position(PhysicalPosition::new(next.left, next.top));
                bounds.current = next;
            }
            let center = if self.window.get_tab() == START_TAB {
                rail.top as f32 + dock.get_start_center_y() * placement.scale
            } else {
                dock.get_system_tab_centers()
                    .row_data(self.window.get_tab() as usize)
                    .map_or(next.bottom as f32, |y| rail.top as f32 + y * placement.scale)
            };
            let anchor = ((center - next.top as f32) / placement.scale)
                .clamp(0.0, (next.bottom - next.top) as f32 / placement.scale);
            if self.window.get_anchor_y() != anchor {
                self.window.set_anchor_y(anchor);
            }
        }
    }

    fn cancel_start_confirmation(&mut self) {
        self.start_confirmation.cancel();
        self.window.set_start_confirm("".into());
    }

    fn refresh_start(&mut self) {
        if self.start_receiver.is_none() {
            self.window.set_start_loading(true);
            self.window.set_start_reboot_required(false);
            self.start_receiver = Some(start::load_async());
        }
    }

    fn poll_start(&mut self, dock: &DockWindow) {
        if let Some(receiver) = &self.start_receiver {
            loop {
                match receiver.try_recv() {
                    Ok(start::StartEvent::Folders(folders)) => {
                        self.start_folders = folders;
                        let rows = self.start_folders.iter().map(|folder| DockSystemRow {
                            id: folder.path.clone().into(), title: folder.name.clone().into(),
                            actionable: true, saved: folder.custom, ..Default::default()
                        }).collect::<Vec<_>>();
                        self.window.set_start_folders(Rc::new(VecModel::from(rows)).into());
                        self.window.set_start_loading(false);
                    }
                    Ok(start::StartEvent::RebootRequired(required)) => {
                        self.window.set_start_reboot_required(required);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.start_receiver = None;
                        self.window.set_start_loading(false);
                        break;
                    }
                }
            }
        }
        let result = self.start_action.as_ref().and_then(|r| match r.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("Request interrupted".into())),
            _ => None,
        });
        if let Some(result) = result {
            self.start_action = None;
            self.window.set_start_busy(false);
            if dock.get_active_system_tab() == START_TAB && self.morph.open {
                match result {
                    Ok(()) => self.close(dock),
                    Err(error) => self.report_error(error),
                }
            }
        }
    }

    fn start_background(&mut self, action: impl FnOnce() -> Result<(), String> + Send + 'static) {
        let (send, receive) = std::sync::mpsc::channel();
        self.start_action = Some(receive);
        self.window.set_start_busy(true);
        std::thread::spawn(move || { let _ = send.send(action()); });
    }

    fn open_start_folder(&mut self, dock: &DockWindow, id: &str) {
        if dock.get_active_system_tab() != START_TAB || !self.morph.open
            || self.start_action.is_some() || self.start_confirmation.label() != "" { return; }
        let Some(folder) = self.start_folders.iter().find(|folder| folder.path == id).cloned() else { return; };
        self.start_background(move || start::open_folder(folder));
    }

    fn unpin_start_folder(&mut self, dock: &DockWindow, id: &str) {
        if dock.get_active_system_tab() != START_TAB || !self.morph.open
            || self.start_action.is_some() || self.start_confirmation.label() != "" { return; }
        let Some(folder) = self.start_folders.iter().find(|folder| folder.custom && folder.path == id).cloned()
            else { return; };
        self.start_background(move || start::unpin_folder(folder));
    }

    fn handle_start_action(&mut self, dock: &DockWindow, action: &str) {
        if dock.get_active_system_tab() != START_TAB || !self.morph.open || self.start_action.is_some() { return; }
        match action {
            "cancel" => self.cancel_start_confirmation(),
            "pin" if self.start_confirmation.label() == "" => self.start_background(start::pick_folder),
            "confirm" => {
                if let Some(power) = self.start_confirmation.take() {
                    self.window.set_start_confirm("".into());
                    self.start_background(move || start::execute_power(power));
                }
            }
            "update" if self.window.get_start_reboot_required() && self.start_confirmation.label() == "" => {
                self.open_target(dock, w!("ms-settings:windowsupdate"));
            }
            _ if self.start_confirmation.label() == "" => {
                if let Some(power) = start::PowerAction::from_request(action) {
                    self.start_confirmation.request(power);
                    self.window.set_start_confirm(self.start_confirmation.label().into());
                }
            }
            _ => {}
        }
    }

    fn prepare_rows(&mut self, kind: QuickTab) {
        match kind {
            QuickTab::Wifi => {
                if !retain_preview(&self.wifi_rows) {
                    self.window.set_wifi_message("Loading networks…".into());
                }
            }
            QuickTab::Bluetooth => {
                if !retain_preview(&self.bluetooth_rows) {
                    self.window.set_bluetooth_message("Loading devices…".into());
                }
            }
            QuickTab::Battery => {
                self.power_rows.set_vec(Vec::new());
                self.window.set_power_message("Loading power plans…".into());
            }
            QuickTab::Control | QuickTab::Calendar => (),
        }
    }

    fn apply_snapshot(&mut self, dock: &DockWindow, snapshot: QuickSnapshot) {
        let battery = if snapshot.battery.present {
            i32::from(snapshot.battery.percent)
        } else {
            -1
        };
        dock.set_wifi_enabled(snapshot.wifi_enabled);
        dock.set_bluetooth_enabled(snapshot.bluetooth_enabled);
        dock.set_battery_percent(battery);
        dock.set_battery_charging(snapshot.battery.charging);
        self.window.set_wifi_enabled(snapshot.wifi_enabled);
        self.window
            .set_bluetooth_enabled(snapshot.bluetooth_enabled);
        self.window.set_battery_percent(battery);
        self.window.set_battery_charging(snapshot.battery.charging);
        if snapshot.tab != tab_kind(dock.get_active_system_tab()) {
            return;
        }
        match snapshot.tab {
            Some(QuickTab::Wifi) => self.render_wifi(snapshot),
            Some(QuickTab::Bluetooth) => self.render_bluetooth(snapshot),
            Some(QuickTab::Battery) => self.render_power(snapshot),
            Some(QuickTab::Control) => {
                self.window
                    .set_wifi_name(snapshot.wifi_name.unwrap_or_default().into());
                let now = Instant::now();
                if self.volume.accepts_snapshot(now) {
                    self.window.set_volume(snapshot.volume.unwrap_or(-1));
                }
                if self.brightness.accepts_snapshot(now) {
                    self.window
                        .set_brightness(snapshot.brightness.unwrap_or(-1));
                }
            }
            _ => (),
        }
    }

    fn request_notifications(&mut self) {
        if self.notification_requested
            || self.notification_in_flight
            || self
                .last_notification
                .is_some_and(|last| last.elapsed() < NOTIFICATION_REPEAT)
        {
            return;
        }
        self.notification_requested = true;
        // Even when already closed, let the next timer tick hand off the input
        // injection after Slint returns from the click callback.
        self.timer.set_interval(MORPH_POLL);
    }

    fn dispatch_notifications(&mut self) {
        if !std::mem::take(&mut self.notification_requested) {
            return;
        }
        self.timer.set_interval(RAIL_POLL);
        self.last_notification = Some(Instant::now());
        match self.tray.open_notifications() {
            Ok(()) => self.notification_in_flight = true,
            Err(error) => eprintln!("Dock couldn't open Windows notifications: {error}"),
        }
    }

    fn refresh_tray(&mut self) {
        self.tray_ready = false;
        self.window.set_tray_message("Scanning tray apps…".into());
        match self.tray.refresh() {
            Ok(generation) => self.tray_generation = generation,
            Err(error) => self.window.set_tray_message(error.into()),
        }
    }

    pub(super) fn restore_pin(
        &mut self,
        key: &str,
        app: &ethra_core::types::AppInfo,
        managed: bool,
    ) -> bool {
        if app.profile_id.is_some() || !tray::can_restore(&app.path) {
            return false;
        }
        if self.restoring.contains(key) {
            return true;
        }
        if self
            .tray
            .restore(key.to_owned(), app.path.clone(), managed)
            .is_err()
        {
            return false;
        }
        self.restoring.insert(key.to_owned());
        true
    }

    fn open_native_tray(&mut self, dock: &DockWindow) {
        if self.tray_interaction {
            return;
        }
        let mut anchor = POINT::default();
        if unsafe { GetCursorPos(&mut anchor) }.is_err() {
            return;
        }
        if let Some(rail) = window_rect(dock.window()) {
            anchor.x = rail.right + 6;
        }
        self.close(dock);
        match self.tray.open_native(anchor) {
            Ok(()) => self.tray_interaction = true,
            Err(error) => {
                self.open(dock, TRAY_TAB);
                self.report_error(error);
            }
        }
    }

    fn activate_tray(&mut self, dock: &DockWindow, id: &str, context: bool) {
        if dock.get_active_system_tab() != TRAY_TAB
            || !self.morph.open
            || !self.tray_ready
            || self.tray_interaction
            || !self
                .window
                .get_tray_apps()
                .iter()
                .any(|entry| entry.id == id)
        {
            return;
        }
        match self.tray.activate(id.into(), context, self.tray_generation) {
            Ok(()) => self.tray_interaction = true,
            Err(error) => self.report_error(error),
        }
    }

    fn apply_tray_event(&mut self, dock: &DockWindow, event: ResultEvent) {
        let visible = dock.get_active_system_tab() == TRAY_TAB && self.morph.open;
        match event {
            ResultEvent::Native(result) => {
                self.tray_interaction = false;
                if let Err(error) = result {
                    self.open(dock, TRAY_TAB);
                    self.report_error(error);
                }
            }
            ResultEvent::Entries(generation, entries)
                if visible && generation == self.tray_generation =>
            {
                let message = if entries.is_empty() {
                    "No background tray apps running"
                } else {
                    ""
                };
                let rows = entries
                    .into_iter()
                    .map(|entry| {
                        let glyph = entry
                            .name
                            .chars()
                            .find(|ch| ch.is_alphanumeric())
                            .unwrap_or('?');
                        DockTrayEntry {
                            id: entry.id.into(),
                            name: entry.name.into(),
                            glyph: glyph.to_uppercase().collect::<String>().into(),
                            icon: entry
                                .icon
                                .as_ref()
                                .map(rgba_to_slint_image)
                                .unwrap_or_default(),
                        }
                    })
                    .collect::<Vec<_>>();
                self.window
                    .set_tray_apps(Rc::new(VecModel::from(rows)).into());
                self.tray_ready = true;
                self.window.set_tray_message(message.into());
            }
            ResultEvent::Entries(..) => (),
            ResultEvent::Activation {
                generation,
                context,
                result,
            } => {
                self.tray_interaction = false;
                if visible && generation == self.tray_generation {
                    match result {
                        Ok(()) if !context => self.close(dock),
                        Err(error) => self.report_error(error),
                        Ok(()) => (),
                    }
                }
            }
            ResultEvent::Restored(key) => {
                self.restoring.remove(&key);
            }
            ResultEvent::Notifications(result) => {
                self.notification_in_flight = false;
                if let Err(error) = result {
                    eprintln!("Dock couldn't open Windows notifications: {error}");
                }
            }
        }
    }

    fn render_wifi(&mut self, snapshot: QuickSnapshot) {
        let (message, rows) = match snapshot.wifi_networks {
            Some(Ok(list)) if list.location_denied => (
                "Windows location access is required to list nearby networks".into(),
                Vec::new(),
            ),
            Some(Ok(list)) => {
                let connected_details = [list.local_ip.as_deref(), list.vpn_name.as_deref()];
                let mut rows = Vec::with_capacity(list.networks.len());
                for network in list.networks {
                    let secured = network.security != "open";
                    let detail = if network.connected {
                        let mut parts = vec!["Connected"];
                        parts.extend(connected_details.into_iter().flatten());
                        parts.join(" · ")
                    } else if network.saved {
                        "Saved".into()
                    } else if secured {
                        "Secured".into()
                    } else {
                        "Open network".into()
                    };
                    rows.push(DockSystemRow {
                        id: network.ssid.as_str().into(),
                        title: network.ssid.into(),
                        detail: detail.into(),
                        active: network.connected,
                        actionable: true,
                        saved: network.saved,
                        direct: network.saved || network.connected,
                        secured,
                    });
                }
                (empty_message(&rows, "No nearby Wi-Fi networks"), rows)
            }
            Some(Err(error)) => (friendly_error(error), Vec::new()),
            None => ("Wi-Fi is off".into(), Vec::new()),
        };
        self.window.set_wifi_message(message.into());
        if !rows
            .iter()
            .any(|row| row.id == self.window.get_selected_id())
        {
            self.window.set_selected_id(Default::default());
        }
        update_rows(&self.wifi_rows, rows);
    }

    fn render_bluetooth(&self, snapshot: QuickSnapshot) {
        let mut kinds = Vec::<SharedString>::new();
        let (message, rows): (_, Vec<_>) = match snapshot.bluetooth_devices {
            Some(Ok(devices)) => {
                let rows: Vec<_> = devices
                    .into_iter()
                    .map(|device| {
                        kinds.push(device.kind.into());
                        let connection = if device.connected {
                            "Connected"
                        } else {
                            "Not connected"
                        };
                        let detail = device.battery.map_or_else(
                            || connection.to_string(),
                            |battery| format!("{connection} · {battery}%"),
                        );
                        DockSystemRow {
                            id: device.id.into(),
                            title: device.name.into(),
                            detail: detail.into(),
                            active: device.connected,
                            actionable: true,
                            saved: true,
                            direct: device.can_connect,
                            secured: false,
                        }
                    })
                    .collect();
                (empty_message(&rows, "No paired Bluetooth devices"), rows)
            }
            Some(Err(error)) => (friendly_error(error), Vec::new()),
            None => ("Bluetooth is off".into(), Vec::new()),
        };
        self.window.set_bluetooth_message(message.into());
        if !self
            .window
            .get_bluetooth_kinds()
            .iter()
            .eq(kinds.iter().cloned())
        {
            self.window
                .set_bluetooth_kinds(Rc::new(VecModel::from(kinds)).into());
        }
        if !rows
            .iter()
            .any(|row| row.id == self.window.get_selected_id())
        {
            self.window.set_selected_id(Default::default());
        }
        update_rows(&self.bluetooth_rows, rows);
    }

    fn render_power(&self, snapshot: QuickSnapshot) {
        let (message, rows): (_, Vec<_>) = match snapshot.power_plans {
            Some(Ok(plans)) => {
                let rows: Vec<_> = plans
                    .into_iter()
                    .map(|plan| DockSystemRow {
                        id: plan.id.into(),
                        title: plan.name.into(),
                        active: plan.active,
                        actionable: !plan.active,
                        ..Default::default()
                    })
                    .collect();
                (empty_message(&rows, "No Windows power plans"), rows)
            }
            Some(Err(error)) => (friendly_error(error), Vec::new()),
            None => ("Windows power plans unavailable".into(), Vec::new()),
        };
        self.window.set_power_message(message.into());
        update_rows(&self.power_rows, rows);
    }

    fn render_calendar(&self) {
        let CalendarDate { year, month, .. } = self.calendar;
        let today = if (year, month) == (self.today.year, self.today.month) {
            self.today.day
        } else {
            0
        };
        self.window
            .set_calendar_label(month_label(year, month).into());
        self.window
            .set_calendar_days(Rc::new(VecModel::from(month_grid(year, month))).into());
        self.window.set_calendar_today(today);
        let (markers, summary) = holidays::calendar(year, month);
        self.window.set_holiday_markers(Rc::new(VecModel::from(markers)).into());
        self.window.set_holiday_summary(summary.into());
    }

    fn refresh_calendar_time(&mut self) {
        let now = unsafe { GetLocalTime() };
        let clock = (now.wHour, now.wMinute, now.wSecond);
        if self.last_clock != Some(clock) {
            self.last_clock = Some(clock);
            let (hour, minute, second) = clock;
            self.window
                .set_calendar_clock(format!("{hour:02}:{minute:02}:{second:02}").into());
        }
        let today = CalendarDate {
            year: i32::from(now.wYear),
            month: u32::from(now.wMonth),
            day: i32::from(now.wDay),
        };
        if today != self.today {
            if (self.calendar.year, self.calendar.month) == (self.today.year, self.today.month) {
                self.calendar = today;
            }
            self.today = today;
            self.render_calendar();
        }
    }

    fn activate_row(&mut self, dock: &DockWindow, tab: i32, id: &str, requested: &str) {
        if !self.morph.open || tab != dock.get_active_system_tab() || self.system.is_busy() {
            return;
        }
        let rows = match tab_kind(tab) {
            Some(QuickTab::Bluetooth) => self.window.get_bluetooth_rows(),
            Some(QuickTab::Wifi) => self.window.get_wifi_rows(),
            Some(QuickTab::Battery) => self.window.get_power_rows(),
            _ => return,
        };
        let Some(row) = rows.iter().find(|row| row.id == id && row.actionable) else {
            return;
        };
        if tab_kind(tab) == Some(QuickTab::Battery) {
            self.send(QuickCommand::SetPowerPlan(id.into()));
            return;
        }
        if self.window.get_selected_id() != id {
            return;
        }
        let action = match requested {
            "connect" if !row.active => DeviceAction::Connect,
            "disconnect" if row.active => DeviceAction::Disconnect,
            "forget" if row.saved => DeviceAction::Forget,
            _ => return,
        };
        self.window.set_selected_id(Default::default());
        let wifi = tab_kind(tab) == Some(QuickTab::Wifi);
        if !row.direct && action != DeviceAction::Forget {
            self.open_target(
                dock,
                if wifi {
                    w!("ms-settings:network-wifi")
                } else {
                    w!("ms-settings:bluetooth")
                },
            );
        } else if wifi {
            self.send(QuickCommand::WifiAction(id.into(), action));
        } else {
            self.send(QuickCommand::BluetoothAction(id.into(), action));
        }
    }

    fn action(&mut self, dock: &DockWindow, action: &str) {
        let command = match action {
            "wifi-toggle" => QuickCommand::WifiToggle,
            "wifi-scan" => QuickCommand::WifiScan,
            "bluetooth-toggle" => QuickCommand::BluetoothToggle,
            "tray-refresh" => {
                if dock.get_active_system_tab() == TRAY_TAB && self.morph.open {
                    self.refresh_tray();
                }
                return;
            }
            "windows-quick-settings" | "project-display" => {
                let result = if action == "windows-quick-settings" {
                    ethra_win32::notifications::open_quick_settings()
                } else {
                    ethra_win32::notifications::open_projection_picker()
                };
                match result {
                    Ok(()) => self.close(dock),
                    Err(error) => self.report_error(error),
                }
                return;
            }
            "today" => {
                self.today = local_calendar_date();
                self.calendar = self.today;
                self.render_calendar();
                return;
            }
            _ => {
                let target = match action {
                    "wifi-settings" => w!("ms-settings:network-wifi"),
                    "bluetooth-settings" | "bluetooth-add" => w!("ms-settings:bluetooth"),
                    "power-settings" => w!("ms-settings:powersleep"),
                    "focus" => w!("ms-settings:quiethours"),
                    "settings" => w!("ms-settings:"),
                    "tray-settings" => w!("ms-settings:taskbar"),
                    "task-manager" => w!("Taskmgr.exe"),
                    "control-panel" => w!("control.exe"),
                    _ => return,
                };
                self.open_target(dock, target);
                return;
            }
        };
        if !self.system.is_busy() {
            self.send(command);
        }
    }

    fn open_target(&mut self, dock: &DockWindow, target: PCWSTR) {
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                target,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if result.0 as usize > 32 {
            self.close(dock);
        } else {
            self.report_error("Windows couldn't open this system tool".into());
        }
    }

    fn send(&mut self, command: QuickCommand) {
        self.message = None;
        if let Err(error) = self.system.send(command) {
            self.report_error(error);
        }
    }

    fn report_error(&mut self, error: String) {
        self.message = Some((
            friendly_error(error),
            Instant::now() + Duration::from_secs(5),
        ));
    }

    fn refresh_status(&mut self) {
        if self
            .message
            .as_ref()
            .is_some_and(|(_, until)| Instant::now() >= *until)
        {
            self.message = None;
        }
        let message = if let Some((message, _)) = &self.message {
            message
        } else if self.system.is_busy() {
            "Updating Windows settings…"
        } else {
            ""
        };
        if self.window.get_status_message() != message {
            self.window.set_status_message(message.into());
        }
    }
}

fn tab_kind(tab: i32) -> Option<QuickTab> {
    match tab {
        0 => Some(QuickTab::Bluetooth),
        1 => Some(QuickTab::Wifi),
        2 => Some(QuickTab::Battery),
        3 => Some(QuickTab::Control),
        4 => Some(QuickTab::Calendar),
        _ => None,
    }
}

fn local_calendar_date() -> CalendarDate {
    let (year, month, day) = current_local_date();
    CalendarDate { year, month, day }
}

fn friendly_error(error: String) -> String {
    match error.as_str() {
        "no-adapter" => "No Wi-Fi adapter found".into(),
        "not-found" => "The device is no longer available".into(),
        "unsupported" => "This action is unavailable for the selected device".into(),
        "timeout" => "Windows didn't finish connecting in time".into(),
        _ => error,
    }
}

fn empty_message(rows: &[DockSystemRow], message: &str) -> String {
    if rows.is_empty() {
        message.into()
    } else {
        String::new()
    }
}

// Keep the last layout and labels while the worker validates the current devices.
fn retain_preview(model: &VecModel<DockSystemRow>) -> bool {
    for (index, mut row) in model.iter().enumerate() {
        if row.actionable {
            row.actionable = false;
            model.set_row_data(index, row);
        }
    }
    model.row_count() > 0
}

#[test]
fn retained_rows_require_fresh_data_before_activation() {
    let model = VecModel::default();
    assert!(!retain_preview(&model));
    let row = DockSystemRow {
        id: "device".into(),
        actionable: true,
        ..Default::default()
    };
    update_rows(&model, vec![row.clone()]);
    assert!(retain_preview(&model));
    let cached = model.row_data(0).unwrap();
    assert_eq!(cached.id, row.id);
    assert!(!cached.actionable);
    update_rows(&model, vec![row]);
    assert!(model.row_data(0).unwrap().actionable);
    update_rows(&model, Vec::new());
    assert!(!retain_preview(&model));
}

fn update_rows(model: &VecModel<DockSystemRow>, rows: Vec<DockSystemRow>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}

fn escape_pressed() -> bool { unsafe { GetAsyncKeyState(VK_ESCAPE.0.into()) < 0 } }

fn pointer_pressed() -> bool {
    [VK_LBUTTON, VK_RBUTTON]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
}

fn body_contains(rect: RECT, scale: f32, progress: f32, anchor: f32, attach_top: bool, pointer: POINT) -> bool {
    let top = rect.top + if attach_top { 0 } else { (anchor * scale * (1.0 - progress)).round() as i32 };
    let height = ((rect.bottom - rect.top) as f32 * progress).round() as i32;
    let width = ((rect.right - rect.left) as f32 * progress).round() as i32;
    let ear = (EAR * scale).round() as i32;
    let shadow = (SHADOW * scale).round() as i32;
    contains(
        RECT {
            left: rect.left,
            top: top + if attach_top { 0 } else { ear },
            right: rect.left + width - shadow,
            bottom: top + height - ear,
        },
        pointer,
    )
}

fn monitor_for_rail(rail: RECT) -> ScreenRect {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = unsafe { MonitorFromRect(&rail, MONITOR_DEFAULTTONEAREST) };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let rect = info.rcMonitor;
        ScreenRect { x: rect.left, y: rect.top, width: rect.right - rect.left, height: rect.bottom - rect.top }
    } else {
        get_target_monitor_rect(Some("primary"))
    }
}

fn panel_bounds(placement: Placement, monitor: ScreenRect) -> RECT {
    let monitor_right = monitor.x + monitor.width.max(1);
    let monitor_bottom = monitor.y + monitor.height.max(1);
    let left = placement.rail.right.clamp(monitor.x, monitor_right - 1);
    let width = ((placement.width * placement.scale).round() as i32).clamp(1, monitor_right - left);
    let height =
        ((placement.height * placement.scale).round() as i32).clamp(1, monitor.height.max(1));
    let top = if placement.attach_top {
        monitor.y
    } else if let Some(anchor) = placement.tray_anchor {
        (anchor - height / 2).clamp(monitor.y, monitor_bottom - height)
    } else {
        placement.rail.bottom.clamp(monitor.y + height, monitor_bottom) - height
    };
    let bottom = top + height;
    RECT {
        left,
        right: left + width,
        top,
        bottom,
    }
}

fn show_panel(popup: &DockQuickPanelWindow) -> bool {
    let window = popup.window();
    let Some(hwnd) = hwnd_from_handle(&window.window_handle()) else {
        return false;
    };
    window.with_winit_window(|native| native.set_skip_taskbar(true));
    apply_overlay_styles(hwnd);
    if popup.show().is_err() {
        return false;
    }
    apply_overlay_styles(hwnd);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_panel_renders_folders_power_and_confirmation() {
        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
            renderer_name: Some("software".into()), mock_time: true, ..Default::default()
        }))).unwrap();
        let panel = DockQuickPanelWindow::new().unwrap();
        panel.set_tab(START_TAB);
        let rows = Rc::new(VecModel::from(["Downloads", "Documents", "User folder", "Projects"]
            .into_iter().enumerate().map(|(index, name)| DockSystemRow {
                id: index.to_string().into(), title: name.into(), actionable: true,
                ..Default::default()
            }).collect::<Vec<_>>()));
        panel.set_start_folders(rows.clone().into());
        panel.show().unwrap();
        let actions = Rc::new(RefCell::new(Vec::new()));
        let captured = actions.clone();
        panel.on_start_action(move |action| captured.borrow_mut().push(action.to_string()));
        // Fixture only: no native actions are installed, let alone executed.
        for (case, update, confirmation) in [
            ("normal", false, ""), ("update", true, ""), ("confirm", false, "Restart")
        ] {
            panel.set_start_reboot_required(update);
            panel.set_start_confirm(confirmation.into());
            let height = panel.get_panel_height() as u32;
            assert_eq!(panel.get_panel_width(), 280.0);
            assert!((340..=520).contains(&height));
            panel.window().set_size(PhysicalSize::new(280, height));
            let snapshot = panel.window().take_snapshot().unwrap();
            assert_eq!(snapshot.width(), 280);
            assert_eq!(snapshot.height(), height);
            // First screen row is fully opaque across the Start body, including its
            // formerly rounded top-right corner; the header has no close glyph.
            for x in [0, 30, 140, 260] {
                assert_eq!(snapshot.as_slice()[x].a, 255, "transparent Start top at x={x}");
            }
            assert!((0..39).all(|y| (150..250).all(|x| {
                let p = snapshot.as_slice()[y * 280 + x];
                p.r < 80 && p.g < 80 && p.b < 80
            })), "unexpected close glyph in Start header");
            if let Some(dir) = std::env::var_os("ETHRA_LAYOUT_QA_OUTPUT") {
                use std::io::Write;
                let path = std::path::PathBuf::from(dir).join(format!("start-{case}.ppm"));
                let mut file = std::fs::File::create(path).unwrap();
                write!(file, "P6\n{} {}\n255\n", snapshot.width(), snapshot.height()).unwrap();
                let rgb: Vec<u8> = snapshot.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                file.write_all(&rgb).unwrap();
            }
        }
        panel.set_anchor_y(40.0);
        panel.set_progress(0.5);
        let half = panel.window().take_snapshot().unwrap();
        assert_eq!(half.as_slice()[30].a, 255, "Start detached during morph");
        panel.set_progress(1.0);
        panel.set_tab(TRAY_TAB);
        panel.window().set_size(PhysicalSize::new(280, 171));
        let tray = panel.window().take_snapshot().unwrap();
        assert!(tray.as_slice()[140].a < 255, "tray top contour must remain unchanged");
        panel.set_tab(START_TAB);
        panel.invoke_start_action("cancel".into());
        assert_eq!(&*actions.borrow(), &["cancel"]);
        panel.set_start_confirm("".into());
        for index in 4..30 {
            rows.push(DockSystemRow { id: index.to_string().into(), title: format!("Pin {index}").into(),
                actionable: true, ..Default::default() });
        }
        assert_eq!(panel.get_panel_height(), 520.0);
        panel.hide().unwrap();
    }

    #[test]
    fn start_anchor_uses_top_and_clamps_at_scaled_monitor_edge() {
        let rail = RECT { left: 0, top: 22, right: 48, bottom: 800 };
        let monitor = ScreenRect { x: 0, y: 0, width: 1000, height: 800 };
        let bounds = panel_bounds(Placement {
            rail, scale: 1.5, width: 280.0, height: 345.0, attach_top: true, tray_anchor: None
        }, monitor);
        assert_eq!(bounds, RECT { left: 48, right: 468, top: 0, bottom: 518 });
        let rail = RECT { left: -1600, top: -830, right: -1528, bottom: -24 };
        let monitor = ScreenRect { x: -1600, y: -900, width: 1600, height: 876 };
        let clamped = panel_bounds(Placement {
            rail, scale: 2.0, width: 280.0, height: 520.0, attach_top: true, tray_anchor: None
        }, monitor);
        assert_eq!(clamped, RECT { left: -1528, right: -968, top: -900, bottom: -24 });
        assert!(body_contains(clamped, 2.0, 1.0, 50.0, true, POINT { x: -1400, y: -900 }));
        assert!(!body_contains(clamped, 2.0, 1.0, 50.0, false, POINT { x: -1400, y: -900 }));
        assert!(!body_contains(clamped, 2.0, 1.0, 50.0, true, POINT { x: -1400, y: -30 }));
    }

    #[test]
    fn tray_bounds_align_to_chevron_and_clamp_at_monitor_edges() {
        let rail = RECT { left: -1600, top: -900, right: -1528, bottom: -24 };
        let monitor = ScreenRect { x: -1600, y: -900, width: 1600, height: 876 };
        let placement = Placement { rail, scale: 1.5, width: 280.0, height: 200.0,
            attach_top: false, tray_anchor: Some(-400) };
        let bounds = panel_bounds(placement, monitor.clone());
        assert_eq!(bounds.top, -550);
        assert_eq!(bounds.bottom, -250);
        let near_bottom = panel_bounds(Placement { tray_anchor: Some(-50), ..placement }, monitor);
        assert_eq!(near_bottom.bottom, -24);
        assert!(near_bottom.top <= -50 && near_bottom.bottom >= -50);
    }

    #[test]
    fn tray_panel_compacts_and_wraps_as_entries_change() {
        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
            renderer_name: Some("software".into()), mock_time: true, ..Default::default()
        }))).unwrap();
        let panel = DockQuickPanelWindow::new().unwrap();
        let entries = Rc::new(VecModel::<DockTrayEntry>::default());
        panel.set_tab(TRAY_TAB);
        panel.set_tray_apps(entries.clone().into());
        panel.show().unwrap();
        let mut pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(14, 14);
        pixels.make_mut_slice().fill(slint::Rgba8Pixel { r: 255, g: 0, b: 0, a: 255 });
        let icon = slint::Image::from_rgba8(pixels);
        for (count, width, columns, rows, target_height) in [
            (0, 280, 5, 0, 171), (1, 280, 5, 1, 200), (5, 280, 5, 1, 200),
            (6, 290, 6, 1, 200), (8, 330, 7, 2, 240), (50, 330, 7, 8, 430),
            (8, 252, 5, 2, 240), (1, 280, 5, 1, 200), (0, 280, 5, 0, 171),
        ] {
            while entries.row_count() > count { entries.remove(entries.row_count() - 1); }
            while entries.row_count() < count {
                let n = entries.row_count();
                entries.push(DockTrayEntry { id: n.to_string().into(),
                    name: format!("Tray {n}").into(), glyph: "T".into(), icon: icon.clone() });
            }
            panel.window().set_size(PhysicalSize::new(width, target_height));
            assert_eq!(panel.get_tray_columns(), columns, "count {count}, width {width}");
            assert_eq!(panel.get_tray_rows(), rows, "count {count}, width {width}");
            assert_eq!(panel.get_panel_height(), target_height as f32);
            if width != 252 { assert_eq!(panel.get_panel_width(), width as f32); }
            let snapshot = panel.window().take_snapshot().unwrap();
            assert_eq!(snapshot.width(), width);
            assert_eq!(snapshot.height(), target_height);
            let mut visible_icon_pixels = 0;
            let mut first_x = width;
            let mut last_x = 0;
            for (i, pixel) in snapshot.as_slice().iter().enumerate() {
                if pixel.r > 240 && pixel.g < 10 && pixel.b < 10 {
                    visible_icon_pixels += 1;
                    let x = (i as u32) % width;
                    first_x = first_x.min(x);
                    last_x = last_x.max(x);
                }
            }
            if count <= 8 {
                assert_eq!(visible_icon_pixels, count * 14 * 14, "clipped/missing icons for count {count}, width {width}");
            } else {
                assert!(visible_icon_pixels >= 7 * 14 * 14 && visible_icon_pixels < count * 14 * 14);
            }
            if count > 0 { assert!(first_x > 10 && last_x < width - 20, "tray icons clip outer edge"); }
            if count == 50 {
                // The final icon must be reachable, not merely clipped at the height cap.
                let mut last = entries.row_data(count - 1).unwrap();
                let mut green = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(14, 14);
                green.make_mut_slice().fill(slint::Rgba8Pixel { r: 0, g: 255, b: 0, a: 255 });
                last.icon = slint::Image::from_rgba8(green);
                entries.set_row_data(count - 1, last);
                panel.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(140.0, 250.0),
                    delta_x: 0.0, delta_y: -180.0,
                });
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(500));
                let scrolled = panel.window().take_snapshot().unwrap();
                assert!(scrolled.as_slice().iter().any(|p| p.g > 240 && p.r < 10 && p.b < 10),
                    "overflow tray icon is not reachable by scroll");
            }
            if let Some(dir) = std::env::var_os("ETHRA_LAYOUT_QA_OUTPUT") {
                use std::io::Write;
                let path = std::path::PathBuf::from(dir).join(format!("tray-{count}-{width}.ppm"));
                let mut file = std::fs::File::create(path).unwrap();
                write!(file, "P6\n{} {}\n255\n", snapshot.width(), snapshot.height()).unwrap();
                let rgb: Vec<u8> = snapshot.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                file.write_all(&rgb).unwrap();
            }
        }
        panel.hide().unwrap();
    }

    #[test]
    fn places_panel_alongside_rail_using_physical_pixels() {
        let rail = RECT {
            left: -1920,
            top: -100,
            right: -1848,
            bottom: 980,
        };
        let monitor = ScreenRect {
            x: -1920,
            y: -100,
            width: 1920,
            height: 1080,
        };
        let bounds = panel_bounds(
            Placement {
                rail,
                scale: 1.5,
                width: 338.0,
                height: 384.0,
                attach_top: false,
                tray_anchor: None,
            },
            monitor,
        );
        assert_eq!(
            bounds,
            RECT {
                left: -1848,
                top: 404,
                right: -1341,
                bottom: 980
            }
        );
    }

    #[test]
    fn clamps_panel_to_small_monitor() {
        let rail = RECT {
            left: 0,
            top: 0,
            right: 48,
            bottom: 300,
        };
        let monitor = ScreenRect {
            x: 0,
            y: 0,
            width: 300,
            height: 300,
        };
        let bounds = panel_bounds(
            Placement {
                rail,
                scale: 1.0,
                width: 338.0,
                height: 456.0,
                attach_top: false,
                tray_anchor: None,
            },
            monitor,
        );
        assert_eq!(
            bounds,
            RECT {
                left: 48,
                top: 0,
                right: 300,
                bottom: 300
            }
        );
    }

    #[test]
    fn close_and_reopen_reverse_the_morph_without_jumping() {
        let start = Instant::now();
        let mut morph = Morph::new(start);
        morph.set_open(true, start);
        let midpoint = start + MORPH_TIME / 2;
        assert_eq!(morph.advance(midpoint), 0.5);
        morph.set_open(false, midpoint);
        assert_eq!(morph.advance(midpoint), 0.5);
        let interrupted = midpoint + MORPH_TIME / 4;
        let closing = morph.advance(interrupted);
        assert!(closing > 0.0 && closing < 0.5);
        morph.set_open(true, interrupted);
        assert_eq!(morph.advance(interrupted), closing);
        assert_eq!(morph.advance(interrupted + MORPH_TIME), 1.0);
        morph.set_open(false, interrupted + MORPH_TIME);
        assert_eq!(morph.advance(interrupted + MORPH_TIME * 2), 0.0);
    }

    #[test]
    fn retarget_height_from_the_displayed_frame_and_preserve_bottom() {
        let start = Instant::now();
        let old = RECT {
            left: 48,
            top: 854,
            right: 386,
            bottom: 1200,
        };
        let large = RECT { top: 712, ..old };
        let small = RECT { top: 842, ..old };
        let mut motion = BoundsMotion::new(old, large, start);
        let switched_at = start + HEIGHT_TIME / 2;
        motion.current = motion.sample(switched_at);
        let displayed = motion.current;
        assert!(displayed.top < old.top && displayed.top > large.top);
        let retarget = BoundsMotion::new(displayed, small, switched_at);
        assert_eq!(retarget.sample(switched_at), displayed);
        assert_eq!(retarget.sample(switched_at + HEIGHT_TIME), small);
    }

    #[test]
    fn outside_hit_test_ignores_ears_and_shadow() {
        let rect = RECT {
            left: 48,
            top: 700,
            right: 386,
            bottom: 1200,
        };
        assert!(body_contains(
            rect,
            1.0,
            1.0,
            400.0,
            false,
            POINT { x: 100, y: 900 }
        ));
        assert!(!body_contains(
            rect,
            1.0,
            1.0,
            400.0,
            false,
            POINT { x: 380, y: 900 }
        ));
        assert!(!body_contains(
            rect,
            1.0,
            1.0,
            400.0,
            false,
            POINT { x: 100, y: 1190 }
        ));
    }
}
