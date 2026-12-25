use super::{CapturedDockPreview, DockPreviewWorker, LiveSettings, RenderItem};
use crate::{rgba_to_slint_image, DockPreviewRow, DockPreviewWindow, DockWindow};
use ethra_core::dock::item_key;
use ethra_win32::window::{apply_overlay_styles, get_target_monitor_rect, hwnd_from_handle};
use slint::winit_030::{winit::platform::windows::WindowExtWindows, WinitWindowAccessor};
use slint::{ComponentHandle, Model, PhysicalPosition, PhysicalSize, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{mpsc::Receiver, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};

const DWELL: Duration = Duration::from_millis(100);
const LEAVE_GRACE: Duration = Duration::from_millis(180);
const EXIT: Duration = Duration::from_millis(260); // Match dock-preview.slint.

type Windows = Arc<[(isize, String)]>;
pub(super) type Groups = Arc<Mutex<HashMap<String, Windows>>>;

pub(super) fn update_groups(groups: &Groups, items: &[RenderItem]) {
    let running = items.iter().filter_map(|render| {
        let app = &render.item.app;
        let windows = app.all_hwnds.as_deref()?;
        (app.is_running && !windows.is_empty()).then(|| (item_key(app), Windows::from(windows)))
    });
    if let Ok(mut groups) = groups.lock() {
        *groups = running.collect();
    }
}

struct Target {
    key: String,
    center_y: f32,
    entered: Instant,
    left: Option<Instant>,
    windows: Windows,
    generation: u64,
}

struct Preview {
    live: Arc<LiveSettings>,
    popup: DockPreviewWindow,
    timer: Timer,
    groups: Groups,
    worker: DockPreviewWorker,
    results: Receiver<CapturedDockPreview>,
    rows: Rc<VecModel<DockPreviewRow>>,
    target: Option<Target>,
    hide_at: Option<Instant>,
    placement: Option<Placement>,
    openness: f32,
    last_morph_tick: Instant,
}

pub(super) fn install(
    dock: &DockWindow,
    live: Arc<LiveSettings>,
) -> Result<(Groups, impl Fn()), slint::PlatformError> {
    let groups = Groups::default();
    let (worker, results) = DockPreviewWorker::new();
    let popup = DockPreviewWindow::new()?;
    let rows = Rc::new(VecModel::default());
    popup.set_rows(rows.clone().into());
    let preview = Rc::new(RefCell::new(Preview {
        live,
        popup,
        timer: Timer::default(),
        groups: groups.clone(),
        worker,
        results,
        rows,
        target: None,
        hide_at: None,
        placement: None,
        openness: 0.0,
        last_morph_tick: Instant::now(),
    }));

    let weak = Rc::downgrade(&preview);
    preview.borrow().popup.on_activate_window(move |index| {
        let Some(preview) = weak.upgrade() else {
            return;
        };
        let mut preview = preview.borrow_mut();
        // Use the displayed snapshot, even if a refresh just reordered the group.
        if let Some(&(hwnd, _)) = preview
            .target
            .as_ref()
            .and_then(|t| t.windows.get(index as usize))
        {
            preview.close();
            let _ = ethra_win32::alttab::switch_to_window(hwnd);
        }
    });

    let weak = Rc::downgrade(&preview);
    let rail = dock.as_weak();
    preview
        .borrow()
        .timer
        .start(TimerMode::Repeated, Duration::from_millis(20), move || {
            if let (Some(preview), Some(dock)) = (weak.upgrade(), rail.upgrade()) {
                preview.borrow_mut().tick(&dock);
            }
        });
    preview.borrow().timer.stop();
    let dismiss = Rc::downgrade(&preview);
    let rail = dock.as_weak();
    dock.on_preview_hover(move |key, center_y, entered| {
        if entered
            && rail
                .upgrade()
                .is_some_and(|dock| dock.get_active_system_tab() < 0)
        {
            preview.borrow_mut().enter(key.as_str(), center_y);
        }
    });
    Ok((groups, move || {
        if let Some(preview) = dismiss.upgrade() {
            let mut preview = preview.borrow_mut();
            preview.close();
            preview.finish_close();
        }
    }))
}

impl Preview {
    fn enter(&mut self, key: &str, center_y: f32) {
        if !self.live.preview_enabled.load(Ordering::Relaxed) {
            return;
        }
        if let Some(target) = &mut self.target {
            if target.key == key {
                target.center_y = center_y;
                target.left = None;
                return;
            }
            // Invalidate the old click mapping and capture immediately. Keep the
            // visible surface alive until the next tick installs the new group.
            self.worker.cancel();
        }
        self.target = Some(Target {
            key: key.into(),
            center_y,
            entered: Instant::now(),
            left: None,
            windows: Windows::default(),
            generation: 0,
        });
        self.timer.restart();
    }

    fn advance_morph(&mut self, now: Instant) {
        let step = now.duration_since(self.last_morph_tick).as_secs_f32() / EXIT.as_secs_f32();
        self.last_morph_tick = now;
        let direction = if self.popup.get_opened() { 1.0 } else { -1.0 };
        let openness = (self.openness + direction * step).clamp(0.0, 1.0);
        if self.openness != openness {
            self.openness = openness;
            self.popup.set_progress(openness * openness * (3.0 - 2.0 * openness));
            self.popup.window().request_redraw();
        }
    }

    fn close(&mut self) {
        self.target = None;
        self.worker.cancel();
        if self.popup.get_opened() {
            self.popup.set_opened(false);
            let now = Instant::now();
            self.last_morph_tick = now;
            self.hide_at = Some(now + EXIT.mul_f32(self.openness));
        }
    }

    fn finish_close(&mut self) {
        let _ = self.popup.hide();
        self.rows.set_vec(Vec::new());
        self.placement = None;
        self.hide_at = None;
        self.openness = 0.0;
        self.popup.set_progress(0.0);
    }

    fn tick(&mut self, dock: &DockWindow) {
        let now = Instant::now();
        self.advance_morph(now);
        if self.hide_at.is_some_and(|deadline| now >= deadline) {
            self.finish_close();
        }
        if self.target.is_some() && !self.live.preview_enabled.load(Ordering::Relaxed) {
            self.close();
        }
        let Some(target) = &mut self.target else {
            if self.hide_at.is_none() {
                self.timer.stop();
            }
            return;
        };
        let Some(rail) = window_rect(dock.window()) else {
            self.close();
            return;
        };
        let scale = dock.window().scale_factor();
        let center = rail.top + (target.center_y * scale).round() as i32;
        // Slint can replace a hovered tile on model refresh without a leave event.
        // Track both native surfaces, including the gap crossed on the way to a card.
        let mut point = POINT::default();
        let inside = unsafe { GetCursorPos(&mut point) }.is_ok()
            && (over_tile(rail, center, scale, point)
                || (self.popup.get_opened()
                    && window_rect(self.popup.window()).is_some_and(|rect| contains(rect, point))));
        if !inside {
            if target.windows.is_empty() || target.left.get_or_insert(now).elapsed() >= LEAVE_GRACE
            {
                self.close();
            }
            return;
        }
        target.left = None;
        if !self.popup.window().is_visible() && target.entered.elapsed() < DWELL {
            return;
        }
        let group = self
            .groups
            .lock()
            .ok()
            .and_then(|groups| groups.get(&target.key).cloned());
        let Some(windows) = group else {
            self.close();
            return;
        };
        if windows != target.windows {
            let Some(app) = dock
                .get_apps()
                .iter()
                .find(|app| app.key.as_str() == target.key)
            else {
                self.close();
                return;
            };
            self.popup.set_app(app);
            self.rows.set_vec(
                windows
                    .iter()
                    .map(|(_, title)| DockPreviewRow {
                        title: title.as_str().into(),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            );
            target.generation = self.worker.request(target.key.clone(), windows.to_vec());
            target.windows = windows;
        }
        let anchor = Anchor {
            x: rail.right,
            center,
            scale,
            rows: target.windows.len().min(4),
        };
        if self.placement.as_ref().is_none_or(|p| p.anchor != anchor) {
            let previous = self.placement.as_ref().map(|p| p.current);
            self.placement = Some(Placement::new(anchor, previous, now));
        }
        if let Some(placement) = &mut self.placement {
            placement.advance(&self.popup, now);
        }
        if !self.popup.window().is_visible() && !show(&self.popup) {
            self.close();
            return;
        }
        self.hide_at = None;
        if !self.popup.get_opened() {
            self.last_morph_tick = now;
            self.popup.set_opened(true);
        }
        for result in self.results.try_iter() {
            if result.generation != target.generation || result.app_key != target.key {
                continue;
            }
            let Some(image) = result.image else { continue };
            if let Some(index) = target
                .windows
                .iter()
                .position(|(hwnd, _)| *hwnd == result.hwnd)
            {
                self.rows.set_row_data(
                    index,
                    DockPreviewRow {
                        title: result.title.into(),
                        thumbnail: rgba_to_slint_image(&image),
                        has_thumbnail: true,
                    },
                );
            }
        }
    }
}

pub(super) fn window_rect(window: &slint::Window) -> Option<RECT> {
    let hwnd = hwnd_from_handle(&window.window_handle())?;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(rect)
}

pub(super) fn contains(rect: RECT, point: POINT) -> bool {
    (rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y)
}

fn over_tile(rail: RECT, center: i32, scale: f32, point: POINT) -> bool {
    let x = (rail.left + rail.right) / 2;
    // Match the responsive tile in dock.slint.
    let tile_width = ((rail.right - rail.left) as f32 / scale - 8.0).clamp(32.0, 48.0);
    contains(rail, point)
        && (point.x - x).abs() <= (tile_width * scale / 2.0).ceil() as i32
        && (point.y - center).abs() <= (17.0 * scale).ceil() as i32
}

#[derive(Clone, Copy, PartialEq)]
struct Anchor {
    x: i32,
    center: i32,
    scale: f32,
    rows: usize,
}

struct Placement {
    anchor: Anchor,
    start: Instant,
    from: RECT,
    current: RECT,
    goal: RECT,
}

impl Placement {
    fn new(anchor: Anchor, previous: Option<RECT>, start: Instant) -> Self {
        let monitor = get_target_monitor_rect(Some("primary"));
        let Anchor {
            x,
            center,
            scale,
            rows,
        } = anchor;
        // Match the 16px ears, header, and up to four visible cards in Slint.
        let width = ((276.0 * scale).round() as i32).min((monitor.x + monitor.width - x).max(1));
        let height = (((80 + 156 * rows) as f32 * scale).round() as i32).min(monitor.height.max(1));
        let top = (center - height / 2).clamp(monitor.y, monitor.y + monitor.height - height);
        let goal = RECT {
            left: x,
            right: x + width,
            top,
            bottom: top + height,
        };
        Self {
            anchor,
            start,
            from: previous.unwrap_or(goal),
            current: previous.unwrap_or_default(),
            goal,
        }
    }

    fn advance(&mut self, popup: &DockPreviewWindow, now: Instant) {
        // Retarget from the displayed frame. Interpolate both edges together
        // to stay within the monitor, but follow rail width changes immediately.
        let t = (now.duration_since(self.start).as_secs_f32() / EXIT.as_secs_f32()).min(1.0);
        let ease = 1.0 - (1.0 - t).powi(3);
        let interpolate = |a: i32, b: i32| a + ((b - a) as f32 * ease).round() as i32;
        let next = RECT {
            top: interpolate(self.from.top, self.goal.top),
            bottom: interpolate(self.from.bottom, self.goal.bottom),
            ..self.goal
        };
        let size =
            |r: RECT| PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32);
        let window = popup.window();
        if size(next) != size(self.current) {
            window.set_size(size(next));
        }
        if next.left != self.current.left || next.top != self.current.top {
            window.set_position(PhysicalPosition::new(next.left, next.top));
        }
        if next != self.current || now == self.start {
            popup.set_anchor_y((self.anchor.center - next.top) as f32 / self.anchor.scale);
            self.current = next;
        }
    }
}

fn show(popup: &DockPreviewWindow) -> bool {
    let window = popup.window();
    let Some(hwnd) = hwnd_from_handle(&window.window_handle()) else {
        return false;
    };
    window.with_winit_window(|native| native.set_skip_taskbar(true));
    apply_overlay_styles(hwnd);
    if popup.show().is_err() {
        return false;
    }
    // Winit rewrites GWL_EXSTYLE as part of its visibility transition.
    apply_overlay_styles(hwnd);
    true
}
