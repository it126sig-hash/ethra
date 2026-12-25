use super::notch_preview::Preview;
use std::time::Instant;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

#[derive(Default)]
pub(super) struct PowerWatcher {
    plugged: Option<bool>,
    percent: Option<u8>,
}

impl PowerWatcher {
    pub(super) fn poll(&mut self) -> Option<Preview> {
        let mut status = SYSTEM_POWER_STATUS::default();
        unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
        self.update(
            status.ACLineStatus,
            status.BatteryFlag,
            status.BatteryLifePercent,
        )
    }

    fn update(&mut self, ac: u8, flag: u8, percent: u8) -> Option<Preview> {
        if flag == 255 || ac > 1 {
            return None;
        }
        if flag & 128 != 0 {
            *self = Self::default();
            return None;
        }
        let plugged = ac == 1;
        let changed = self
            .plugged
            .replace(plugged)
            .is_some_and(|old| old != plugged);
        let level = (percent <= 100).then_some(percent);
        let crossing = level.and_then(|value| self.percent.replace(value));
        let title = if changed {
            if plugged {
                "Power connected"
            } else {
                "Power disconnected"
            }
        } else if !plugged && percent <= 10 && crossing.is_some_and(|old| old > 10) {
            "Battery low"
        } else if percent == 100 && crossing.is_some_and(|old| old < 100) {
            "Battery full"
        } else {
            return None;
        };
        let body = match level {
            Some(0..=10) if !plugged => "Connect your charger",
            Some(100) => "Fully charged",
            _ if flag & 8 != 0 => "Charging",
            _ if plugged => "Plugged in",
            _ => "On battery",
        };
        let mut preview = Preview::new(None, "Power", title, body, Instant::now());
        preview.battery = level;
        preview.low = !plugged && level.is_some_and(|p| p <= 10);
        Some(preview)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_transitions_ignore_unknown_and_absent_batteries() {
        let mut watcher = PowerWatcher::default();
        assert!(watcher.update(1, 8, 80).is_none());
        assert!(watcher.update(255, 255, 255).is_none());
        assert_eq!(
            watcher.update(0, 1, 255).unwrap().title,
            "Power disconnected"
        );
        assert!(watcher.update(0, 1, 80).is_none());
        assert_eq!(watcher.update(1, 8, 80).unwrap().title, "Power connected");
        assert!(watcher.update(0, 128, 0).is_none());
        assert!(watcher.update(0, 1, 5).is_none());
    }

    #[test]
    fn thresholds_only_alert_on_entry() {
        let mut watcher = PowerWatcher::default();
        assert!(watcher.update(0, 1, 11).is_none());
        let alert = watcher.update(0, 2, 10).unwrap();
        assert_eq!(alert.title, "Battery low");
        assert!(alert.low);
        assert_eq!(alert.battery, Some(10));
        assert!(watcher.update(0, 2, 9).is_none());
        assert_eq!(watcher.update(1, 8, 9).unwrap().title, "Power connected");
        assert!(watcher.update(1, 8, 99).is_none());
        assert_eq!(watcher.update(1, 1, 100).unwrap().title, "Battery full");
        assert!(watcher.update(1, 1, 100).is_none());
    }
}
