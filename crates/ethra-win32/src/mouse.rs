use crate::alttab::{
    clear_hook_event_sink_if_idle, emit_hook_event, is_alttab_active, set_hook_event_sink,
    HookThreadError, HookThreadHandle,
};
use crate::window::{get_monitor_rect, get_work_area_rect};
use ethra_core::alttab::{AltTabEvent, AltTabMode, AltTabOpenPayload, AltTabSource};
use ethra_core::events::EventSink;
use ethra_core::types::ScreenRect;
use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, KillTimer, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx,
    HHOOK, LLMHF_INJECTED, MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_MOUSEMOVE,
};

const DWELL_MS: u64 = 140;
// Match `AltTabEdgeBar` in `ui/panels/alttab.slint` (3x84 idle, 6x120 hovered).
const BAR_WIDTH_IDLE: i32 = 3;
const BAR_WIDTH_HOVERED: i32 = 6;
const BAR_HALF_HEIGHT_IDLE: i32 = 42;
const BAR_HALF_HEIGHT_HOVERED: i32 = 60;

#[derive(Clone, Default, PartialEq)]
struct EdgeConfig {
    enabled: bool,
    left: bool,
    display: String,
    generation: u64,
}

static EDGE_CONFIG: OnceLock<Mutex<EdgeConfig>> = OnceLock::new();

fn edge_config() -> &'static Mutex<EdgeConfig> {
    EDGE_CONFIG.get_or_init(|| Mutex::new(EdgeConfig::default()))
}

pub fn set_edge_trigger_config(enabled: bool, position: &str, display: &str) {
    let mut config = edge_config().lock().unwrap_or_else(|e| e.into_inner());
    let left = position.eq_ignore_ascii_case("left");
    if config.enabled != enabled || config.left != left || config.display != display {
        config.generation = config.generation.wrapping_add(1);
    }
    config.enabled = enabled;
    config.left = left;
    config.display = display.to_string();
}

#[derive(Default)]
struct EdgeDwell {
    generation: u64,
    hovered: bool,
    entered_ms: Option<u64>,
}

impl EdgeDwell {
    /// Both movement and timer samples use the same state; remaining still can finish dwell.
    fn sample(
        &mut self,
        hovered: bool,
        enabled: bool,
        generation: u64,
        now: u64,
    ) -> (Option<bool>, bool) {
        let changed_config = self.generation != generation;
        self.generation = generation;
        if changed_config {
            self.entered_ms = None;
        }
        let hovered = hovered && enabled;
        let hover_event = (hovered != self.hovered).then_some(hovered);
        if hovered && (!self.hovered || changed_config) {
            self.entered_ms = Some(now);
        } else if !hovered {
            self.entered_ms = None;
        }
        self.hovered = hovered;
        let open = self
            .entered_ms
            .is_some_and(|entered| now.saturating_sub(entered) >= DWELL_MS);
        if open {
            self.entered_ms = None;
        }
        (hover_event, open)
    }
}

struct EdgeTimer(usize);

impl Drop for EdgeTimer {
    fn drop(&mut self) {
        // TLS is destroyed on the owning hook thread after its message pump exits.
        let _ = unsafe { KillTimer(None, self.0) };
    }
}

thread_local! {
    static DWELL: RefCell<EdgeDwell> = RefCell::new(EdgeDwell::default());
    static TIMER: RefCell<Option<EdgeTimer>> = const { RefCell::new(None) };
    static GEOMETRY: RefCell<Option<(u64, Instant, ScreenRect, ScreenRect)>> = const { RefCell::new(None) };
}

fn edge_geometry(config: &EdgeConfig) -> (ScreenRect, ScreenRect) {
    GEOMETRY.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((generation, updated, monitor, work)) = cache.as_ref() {
            if *generation == config.generation && updated.elapsed().as_millis() < 250 {
                return (*monitor, *work);
            }
        }
        let monitor = get_monitor_rect(Some(&config.display));
        let work = get_work_area_rect(Some(&config.display));
        *cache = Some((config.generation, Instant::now(), monitor, work));
        (monitor, work)
    })
}

fn in_edge_band(
    point: POINT,
    monitor: ScreenRect,
    work: ScreenRect,
    left: bool,
    was_hovered: bool,
) -> bool {
    let width = if was_hovered {
        BAR_WIDTH_HOVERED
    } else {
        BAR_WIDTH_IDLE
    };
    let half_height = if was_hovered {
        BAR_HALF_HEIGHT_HOVERED
    } else {
        BAR_HALF_HEIGHT_IDLE
    };
    let visual_edge = if left {
        work.x
    } else {
        work.x + work.width - 1
    };
    let in_x_band = if left {
        point.x >= visual_edge && point.x <= visual_edge.saturating_add(width - 1)
    } else {
        point.x <= visual_edge && point.x >= visual_edge.saturating_sub(width - 1)
    };
    let center_y = work.y + work.height / 2;
    let in_y_band = point.y >= center_y.saturating_sub(half_height)
        && point.y <= center_y.saturating_add(half_height);
    let in_monitor = point.x >= monitor.x && point.x < monitor.x + monitor.width;
    in_monitor && in_x_band && in_y_band
}

fn sample_cursor(point: Option<POINT>) {
    static START: OnceLock<Instant> = OnceLock::new();
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let config = edge_config()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let was_hovered = DWELL.with(|state| state.borrow().hovered);
    let hovered = config.enabled
        && !is_alttab_active()
        && point.is_some_and(|point| {
            let (monitor, work) = edge_geometry(&config);
            in_edge_band(point, monitor, work, config.left, was_hovered)
        });
    let (hover_event, open) = DWELL.with(|state| {
        state
            .borrow_mut()
            .sample(hovered, config.enabled, config.generation, now)
    });
    if let Some(hovered) = hover_event {
        emit_hook_event(AltTabEvent::EdgeHover(hovered));
    }
    if open {
        emit_hook_event(AltTabEvent::Open(AltTabOpenPayload {
            direction: 0,
            mode: AltTabMode::All,
            active_hwnd: 0,
            pinned: true,
            source: AltTabSource::Edge,
        }));
    }
}

unsafe extern "system" fn edge_timer_proc(_: HWND, _: u32, _: usize, _: u32) {
    let mut point = POINT::default();
    sample_cursor(GetCursorPos(&mut point).ok().map(|_| point));
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if wparam.0 == WM_MOUSEMOVE as usize {
            sample_cursor(Some(ms.pt));
        } else if ms.flags & LLMHF_INJECTED == 0 && crate::alttab::win_tap::mouse(wparam.0 as u32, ms.mouseData) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam)
}

/// Start the dedicated OS thread running WH_MOUSE_LL and its stationary-cursor dwell timer.
pub fn start_mouse_hook(
    event_sink: Arc<dyn EventSink>,
) -> Result<HookThreadHandle, HookThreadError> {
    set_hook_event_sink(event_sink)?;
    let result = HookThreadHandle::spawn("ethra-alttab-mouse-hook", || unsafe {
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0)
            .map_err(|error| error.to_string())?;
        let timer = SetTimer(None, 0, 16, Some(edge_timer_proc));
        if timer == 0 {
            let _ = UnhookWindowsHookEx(hook);
            return Err("Failed to create Alt+Tab edge dwell timer".to_string());
        }
        TIMER.with(|slot| *slot.borrow_mut() = Some(EdgeTimer(timer)));
        Ok(hook)
    });
    if result.is_err() {
        clear_hook_event_sink_if_idle();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stationary_cursor_finishes_dwell_once_without_more_movement() {
        let mut state = EdgeDwell::default();
        assert_eq!(state.sample(true, true, 0, 0), (Some(true), false));
        assert_eq!(state.sample(true, true, 0, 139), (None, false));
        assert_eq!(state.sample(true, true, 0, 140), (None, true));
        assert_eq!(state.sample(true, true, 0, 1000), (None, false));
    }

    #[test]
    fn leaving_or_disabling_edge_cancels_pending_dwell() {
        for disabled in [false, true] {
            let mut state = EdgeDwell::default();
            state.sample(true, true, 0, 0);
            assert_eq!(
                state.sample(disabled, !disabled, 0, 100),
                (Some(false), false)
            );
            assert_eq!(state.sample(false, !disabled, 0, 300), (None, false));
            assert_eq!(state.sample(true, true, 0, 400), (Some(true), false));
        }
    }

    #[test]
    fn changing_display_or_side_requires_a_new_dwell() {
        let mut state = EdgeDwell::default();
        state.sample(true, true, 0, 0);
        assert_eq!(state.sample(true, true, 1, 130), (None, false));
        assert_eq!(state.sample(true, true, 1, 140), (None, false));
        assert_eq!(state.sample(true, true, 1, 270), (None, true));
    }

    #[test]
    fn edge_band_matches_visible_trigger_bar_only() {
        let monitor = ScreenRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let work = ScreenRect {
            x: -1872,
            y: 40,
            width: 1872,
            height: 1000,
        };
        // Center of work area is y = 540.
        // Exact visual edge hits within the idle bar (3x84).
        assert!(in_edge_band(
            POINT { x: -1872, y: 540 },
            monitor,
            work,
            true,
            false
        ));
        assert!(in_edge_band(
            POINT { x: -1870, y: 498 },
            monitor,
            work,
            true,
            false
        ));
        assert!(in_edge_band(
            POINT { x: -1, y: 582 },
            monitor,
            work,
            false,
            false
        ));
        // Outside idle bar height or width is rejected.
        assert!(!in_edge_band(
            POINT { x: -1872, y: 497 },
            monitor,
            work,
            true,
            false
        ));
        assert!(!in_edge_band(
            POINT { x: -1872, y: 583 },
            monitor,
            work,
            true,
            false
        ));
        assert!(!in_edge_band(
            POINT { x: -1869, y: 540 },
            monitor,
            work,
            true,
            false
        ));
        assert!(!in_edge_band(
            POINT { x: -1872, y: 240 },
            monitor,
            work,
            true,
            false
        ));
        // Physical monitor edge separate from side AppBar visual edge is rejected.
        assert!(!in_edge_band(
            POINT { x: -1920, y: 540 },
            monitor,
            work,
            true,
            false
        ));
        // Once hovered, the expanded bar (6x120) stays within the hit region.
        assert!(in_edge_band(
            POINT { x: -1867, y: 480 },
            monitor,
            work,
            true,
            true
        ));
        assert!(in_edge_band(
            POINT { x: -6, y: 600 },
            monitor,
            work,
            false,
            true
        ));
        assert!(!in_edge_band(
            POINT { x: -1866, y: 540 },
            monitor,
            work,
            true,
            true
        ));
        assert!(!in_edge_band(
            POINT { x: 0, y: 540 },
            monitor,
            work,
            false,
            false
        ));
        assert!(!in_edge_band(
            POINT { x: -1921, y: 540 },
            monitor,
            work,
            true,
            false
        ));
    }
}
