use super::{NotificationUiState, WindowsNotificationPayload};
use std::cmp::Reverse;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Preview {
    pub id: Option<String>,
    pub until: Instant,
    started_at: Instant,
    pub source: String,
    pub title: String,
    pub body: String,
    pub battery: Option<u8>,
    pub low: bool,
    duration: Duration,
}

impl Preview {
    // System events have no Windows toast ID and never enter the notification list.
    pub(super) fn new(
        id: Option<String>,
        source: &str,
        title: &str,
        body: &str,
        now: Instant,
    ) -> Self {
        let line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let longest = [source, title, body]
            .iter()
            .map(|s| s.chars().count())
            .max()
            .unwrap_or(0);
        let duration =
            Duration::from_millis(3000 + longest.saturating_sub(32).min(90) as u64 * 100);
        Self {
            id,
            until: now + duration,
            started_at: now,
            duration,
            battery: None,
            low: false,
            source: line(source),
            title: line(title),
            body: line(body),
        }
    }
}

pub(super) fn sync_preview(
    window: &super::NotchWindow,
    state: &std::sync::Mutex<NotificationUiState>,
    displayed_until: &mut Option<Instant>,
    dragging: bool,
) -> bool {
    sync_preview_at(window, state, displayed_until, dragging, Instant::now())
}

fn duration_for_overflow(overflow: f32) -> Duration {
    // Same 42 logical px/s and 550ms initial hold as PreviewLine. A final
    // pause lets the user read the last portion without accelerating it.
    Duration::from_secs_f32((0.55 + overflow.max(0.0) / 42.0 + 0.7).clamp(3.0, 20.0))
}

fn sync_preview_at(
    window: &super::NotchWindow,
    state: &std::sync::Mutex<NotificationUiState>,
    displayed_until: &mut Option<Instant>,
    dragging: bool,
    now: Instant,
) -> bool {
    let busy = dragging || window.get_expanded() || window.get_hover_active() || window.get_pinned();
    let mut state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if busy || state.preview.as_ref().is_some_and(|preview| preview.until <= now) {
        state.preview = None;
    }
    if let Some(preview) = state.preview.as_mut() {
        let first_display = *displayed_until != Some(preview.until)
            || window.get_preview_source().as_str() != preview.source
            || window.get_preview_title().as_str() != preview.title
            || window.get_preview_body().as_str() != preview.body;
        if first_display {
            window.set_preview_percent(preview.battery.map(i32::from).unwrap_or(-1));
            window.set_preview_low(preview.low);
            window.set_preview_source(preview.source.clone().into());
            window.set_preview_title(preview.title.clone().into());
            window.set_preview_body(preview.body.clone().into());
            preview.duration = duration_for_overflow(window.get_preview_max_overflow());
            preview.until = preview.started_at + preview.duration;
            *displayed_until = Some(preview.until);
        }
        if preview.until > now {
            window.set_preview_elapsed_seconds(now.saturating_duration_since(preview.started_at).as_secs_f32());
            let changed = !window.get_preview_active();
            window.set_preview_active(true);
            return changed && !busy;
        }
        state.preview = None;
    }
    if window.get_preview_elapsed_seconds() != 0.0 { window.set_preview_elapsed_seconds(0.0); }
    let changed = window.get_preview_active();
    window.set_preview_active(false);
    *displayed_until = None;
    changed && !busy
}

impl NotificationUiState {
    // The event sink and periodic snapshots share the same notification IDs.
    pub(super) fn accept_notifications(
        &mut self,
        mut items: Vec<WindowsNotificationPayload>,
        unread: bool,
        now: Instant,
    ) {
        items.sort_by_key(|item| Reverse(item.timestamp));
        items.truncate(100);
        if self.initialized && unread {
            if let Some(latest) = items
                .first()
                .filter(|item| !self.seen_ids.contains(&item.id))
            {
                self.preview = Some(Preview::new(
                    Some(latest.id.clone()),
                    &latest.app_name,
                    &latest.title,
                    &latest.body,
                    now,
                ));
            }
            for item in &items {
                if !self.seen_ids.contains(&item.id) {
                    self.unread_ids.insert(item.id.clone());
                }
            }
        }
        self.initialized = true;
        self.seen_ids = items.iter().map(|item| item.id.clone()).collect();
        self.unread_ids.retain(|id| self.seen_ids.contains(id));
        self.notifications = items;
        self.reconcile_preview(now);
    }

    pub(super) fn reconcile_preview(&mut self, now: Instant) {
        if self.preview.as_ref().is_some_and(|preview| {
            preview.until <= now
                || preview
                    .id
                    .as_ref()
                    .is_some_and(|id| !self.notifications.iter().any(|item| &item.id == id))
        }) {
            self.preview = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notch::{remove_notification_from_state, upsert_notification};

    #[test]
    fn marquee_moves_same_logical_pixels_per_second_with_measured_reading_time() {
        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        use slint::ComponentHandle;
        slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
            renderer_name: Some("software".into()), mock_time: true, ..Default::default()
        }))).unwrap();
        let window = super::super::NotchWindow::new().unwrap();
        window.show().unwrap();
        window.window().set_size(slint::PhysicalSize::new(338, 78));
        let state = std::sync::Mutex::new(NotificationUiState::default());
        let mut displayed = None;
        let mut start = Instant::now();
        let snapshot = || window.window().take_snapshot().unwrap();
        let mask = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>, x: usize, y: usize| {
            let p = image.as_slice()[y * 338 + x];
            p.r > 130 && p.g > 130 && p.b > 130
        };
        let crop = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
            (10..50).flat_map(|y| (75..310).map(move |x| (x, y)))
                .map(|(x,y)| mask(image,x,y)).collect::<Vec<_>>()
        };
        state.lock().unwrap().preview = Some(Preview::new(None, "", "", "Short message", start));
        sync_preview_at(&window, &state, &mut displayed, false, start);
        let short = snapshot();
        assert_eq!(window.get_preview_max_overflow(), 0.0);
        assert_eq!(state.lock().unwrap().preview.as_ref().unwrap().duration, Duration::from_secs(3));
        sync_preview_at(&window, &state, &mut displayed, false, start + Duration::from_millis(1550));
        assert_eq!(crop(&short), crop(&snapshot()));

        let medium = "Read the message at a normal pace. The text should move smoothly without ever racing the reader.";
        let mut frames = Vec::new();
        for (label, body) in [("medium", medium.to_string()), ("long", medium.repeat(10))] {
            start += Duration::from_secs(2);
            state.lock().unwrap().preview = Some(Preview::new(None, "", "", &body, start));
            sync_preview_at(&window, &state, &mut displayed, false, start);
            assert_eq!(window.get_preview_elapsed_seconds(), 0.0);
            let overflow = window.get_preview_max_overflow();
            assert!(overflow > 42.0, "{label} overflow={overflow}");
            let duration = state.lock().unwrap().preview.as_ref().unwrap().duration;
            assert_eq!(duration, duration_for_overflow(overflow));
            if label == "long" { assert_eq!(duration, Duration::from_secs(20)); }
            else { assert!(duration > Duration::from_secs(3) && duration < Duration::from_secs(20)); }
            let first = snapshot();
            sync_preview_at(&window, &state, &mut displayed, false, start + Duration::from_millis(550));
            assert_eq!(crop(&first), crop(&snapshot()), "initial hold changed");
            sync_preview_at(&window, &state, &mut displayed, false, start + Duration::from_millis(1550));
            let moved = snapshot();
            // Compare actual bright glyph pixels before/after the 42px translation,
            // excluding clipped edges. A long string must not scroll faster.
            let mut overlap = 0;
            let mut union = 0;
            for y in 10..50 {
                for x in 75..268 {
                    let a = mask(&first, x + 42, y);
                    let b = mask(&moved, x, y);
                    overlap += usize::from(a && b);
                    union += usize::from(a || b);
                }
            }
            assert!(union > 100 && overlap as f32 / union as f32 > 0.80,
                "{label} actual glyph shift was not 42px: {overlap}/{union}");
            frames.push(crop(&moved));
            if let Some(dir) = std::env::var_os("ETHRA_LAYOUT_QA_OUTPUT") {
                use std::io::Write;
                for (suffix, image) in [("hold", &first), ("moved", &moved)] {
                    let path = std::path::PathBuf::from(&dir).join(format!("notch-{label}-{suffix}.ppm"));
                    let mut file = std::fs::File::create(path).unwrap();
                    write!(file, "P6\n338 78\n255\n").unwrap();
                    let rgb: Vec<u8> = image.as_slice().iter().flat_map(|p| [p.r,p.g,p.b]).collect();
                    file.write_all(&rgb).unwrap();
                }
            }
            if label == "medium" {
                sync_preview_at(&window, &state, &mut displayed, false, start + duration - Duration::from_millis(650));
                let end = snapshot();
                sync_preview_at(&window, &state, &mut displayed, false, start + duration - Duration::from_millis(100));
                assert_eq!(crop(&end), crop(&snapshot()), "final reading pause must not loop");
            }
        }
        assert_eq!(frames[0], frames[1], "same leading text must be at same position");
        let expiry = state.lock().unwrap().preview.as_ref().unwrap().until;
        assert!(sync_preview_at(&window, &state, &mut displayed, false, expiry));
        assert!(!window.get_preview_active());
        assert_eq!(window.get_preview_elapsed_seconds(), 0.0);
        window.hide().unwrap();
    }

    fn toast(id: u32) -> WindowsNotificationPayload {
        WindowsNotificationPayload {
            id: id.to_string(),
            windows_id: id,
            app_id: "app".into(),
            app_name: "App".into(),
            title: "Title".into(),
            body: "Body".into(),
            timestamp: i64::from(id),
            active: true,
        }
    }

    #[test]
    fn baseline_and_duplicate_events_are_silent() {
        let mut state = NotificationUiState::default();
        let now = Instant::now();
        state.accept_notifications(vec![toast(1)], true, now);
        assert!(state.preview.is_none() && state.unread_ids.is_empty());
        upsert_notification(&mut state, toast(2), true);
        let first = state.preview.clone().unwrap();
        state.accept_notifications(vec![toast(1), toast(2)], true, now + Duration::from_secs(1));
        assert_eq!(state.preview.as_ref(), Some(&first));
        state.reconcile_preview(first.until);
        assert!(state.preview.is_none());
    }

    #[test]
    fn burst_uses_latest_and_cancels_on_removal_or_clear() {
        let mut state = NotificationUiState::default();
        let now = Instant::now();
        state.accept_notifications(vec![], true, now);
        state.accept_notifications(vec![toast(2), toast(4), toast(3)], true, now);
        upsert_notification(&mut state, toast(1), true);
        assert_eq!(state.preview.as_ref().unwrap().id.as_deref(), Some("4"));
        remove_notification_from_state(&mut state, 4);
        assert!(state.preview.is_none());
        upsert_notification(&mut state, toast(5), true);
        assert_eq!(state.preview.as_ref().unwrap().id.as_deref(), Some("5"));
        state.accept_notifications(vec![], true, now);
        assert!(state.preview.is_none());
        state.accept_notifications(vec![toast(6)], false, now);
        assert!(state.preview.is_none() && state.unread_ids.is_empty());
    }

    #[test]
    fn system_preview_survives_empty_snapshot_until_expiry() {
        let now = Instant::now();
        let mut state = NotificationUiState {
            preview: Some(Preview::new(None, "Power", "Charging", "AC\non", now)),
            ..Default::default()
        };
        state.accept_notifications(vec![], true, now);
        assert_eq!(state.preview.as_ref().unwrap().body, "AC on");
        assert!(state.notifications.is_empty() && state.unread_ids.is_empty());
        state.reconcile_preview(now + Duration::from_secs(3));
        assert!(state.preview.is_none());
    }
}
