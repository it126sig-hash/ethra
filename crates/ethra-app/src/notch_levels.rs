use super::{NotchWindow, should_control_poll_be_active};
use ethra_win32::audio::{try_get_master_volume, try_set_master_volume};
use ethra_win32::brightness::{try_get_brightness, try_set_brightness};
use slint::{ComponentHandle, Timer, TimerMode};
use std::sync::{Arc, Mutex, mpsc::SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Pending {
    volume: Option<f32>,
    brightness: Option<u32>,
    volume_revision: u64,
    brightness_revision: u64,
    refresh: bool,
    stop: bool,
}

impl Pending {
    fn set_volume(&mut self, fraction: f32) {
        self.volume = Some(fraction.clamp(0.0, 1.0));
        self.volume_revision = self.volume_revision.wrapping_add(1);
    }

    fn set_brightness(&mut self, percent: i32) {
        self.brightness = Some(percent.clamp(0, 100) as u32);
        self.brightness_revision = self.brightness_revision.wrapping_add(1);
    }

    fn take(&mut self) -> Self {
        Self {
            volume: self.volume.take(),
            brightness: self.brightness.take(),
            refresh: std::mem::take(&mut self.refresh),
            ..*self
        }
    }
}

#[derive(Clone)]
struct Requests {
    pending: Arc<Mutex<Pending>>,
    wake: SyncSender<()>,
}

impl Requests {
    fn update(&self, change: impl FnOnce(&mut Pending)) {
        change(&mut self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        // Only wakeups are coalesced. The newest value for each slider remains in pending.
        let _ = self.wake.try_send(());
    }
}

pub(super) struct Levels {
    requests: Requests,
    poll: Timer,
    worker: JoinHandle<()>,
}

impl Levels {
    pub(super) fn stop(self) {
        self.poll.stop();
        self.requests.update(|p| p.stop = true);
        if self.worker.join().is_err() {
            eprintln!("Notch level worker panicked");
        }
    }
}

pub(super) fn start(window: &NotchWindow) -> Levels {
    let (wake, rx) = std::sync::mpsc::sync_channel(1);
    let pending = Arc::new(Mutex::new(Pending::default()));
    let requests = Requests {
        pending: pending.clone(),
        wake,
    };
    let weak = window.as_weak();
    let worker = thread::spawn(move || {
        while rx.recv().is_ok() {
            let batch = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
            let volume = (batch.refresh || batch.volume.is_some()).then(|| {
                if let Some(requested) = batch.volume {
                    let result = try_set_master_volume(requested);
                    if result.is_none() {
                        eprintln!("Windows could not adjust the audio output");
                    }
                    result.or_else(try_get_master_volume)
                } else {
                    try_get_master_volume()
                }
            });
            // WMI/DDC can be slow or unavailable. Publish the audio result
            // before reading brightness, so a slow monitor does not disable
            // the volume control while it is being probed.
            if let Some(level) = volume {
                let pending = pending.clone();
                let weak = weak.clone();
                let revision = batch.volume_revision;
                if slint::invoke_from_event_loop(move || {
                    let Some(window) = weak.upgrade() else { return };
                    if revision != pending.lock().unwrap_or_else(|e| e.into_inner()).volume_revision {
                        return;
                    }
                    window.set_volume_available(level.is_some());
                    if let Some((fraction, muted)) = level {
                        window.set_volume_fraction(fraction.clamp(0.0, 1.0));
                        window.set_volume_muted(muted);
                    }
                }).is_err() {
                    break;
                }
            }
            let brightness = (batch.refresh || batch.brightness.is_some()).then(|| {
                if let Some(requested) = batch.brightness {
                    let result = try_set_brightness(requested);
                    if result.is_none() {
                        eprintln!("Windows could not adjust display brightness");
                    }
                    result.or_else(try_get_brightness)
                } else {
                    try_get_brightness()
                }
            });
            if batch.stop {
                break;
            }
            let pending = pending.clone();
            let weak = weak.clone();
            if slint::invoke_from_event_loop(move || {
                let Some(window) = weak.upgrade() else { return };
                let current = pending.lock().unwrap_or_else(|e| e.into_inner());
                let brightness =
                    brightness.filter(|_| batch.brightness_revision == current.brightness_revision);
                drop(current);
                if let Some(level) = brightness {
                    window.set_brightness_available(level.is_some());
                    if let Some(percent) = level {
                        window.set_brightness_percent(percent.min(100) as i32);
                    }
                }
            })
            .is_err()
            {
                break;
            }
        }
    });

    let volume = requests.clone();
    window.on_set_volume(move |value| volume.update(|p| p.set_volume(value)));
    let brightness = requests.clone();
    window.on_set_brightness(move |value| brightness.update(|p| p.set_brightness(value)));
    let poll = Timer::default();
    let weak = window.as_weak();
    let refresh = requests.clone();
    let mut last: Option<Instant> = None;
    poll.start(TimerMode::Repeated, Duration::from_millis(150), move || {
        let Some(window) = weak.upgrade() else { return };
        if !should_control_poll_be_active(
            window.get_expanded(),
            window.get_hover_active(),
            window.get_selected_tab(),
        ) {
            last = None;
        } else if last.is_none_or(|time| time.elapsed() >= Duration::from_secs(1)) {
            refresh.update(|p| p.refresh = true);
            last = Some(Instant::now());
        }
    });
    Levels {
        requests,
        poll,
        worker,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_wakeup_slot_keeps_both_final_values() {
        let (wake, rx) = std::sync::mpsc::sync_channel(1);
        let requests = Requests {
            pending: Arc::default(),
            wake,
        };
        for value in 0..=93 {
            requests.update(|p| p.set_brightness(value));
            requests.update(|p| p.set_volume(value as f32 / 100.0));
        }
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_err());
        let batch = requests.pending.lock().unwrap().take();
        assert_eq!(batch.brightness, Some(93));
        assert_eq!(batch.volume, Some(0.93));
    }

    #[test]
    fn new_drag_only_invalidates_its_own_readback() {
        let mut pending = Pending::default();
        pending.set_volume(0.1);
        pending.set_brightness(50);
        let first = pending.take();
        pending.set_volume(2.0);
        let next = pending.take();
        assert_ne!(first.volume_revision, next.volume_revision);
        assert_eq!(first.brightness_revision, next.brightness_revision);
        assert_eq!(next.volume, Some(1.0));
        assert!(next.brightness.is_none());
    }
}
