use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

/// Battery status snapshot for UI display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BatteryMetrics {
    pub percent: u8,
    pub charging: bool,
    pub present: bool,
}

/// Stateful CPU usage sampler using `GetSystemTimes` deltas.
#[derive(Debug, Default)]
pub struct CpuSampler {
    prev: Option<(u64, u64, u64)>,
}

impl CpuSampler {
    /// Creates a new uninitialized CPU sampler.
    pub fn new() -> Self {
        Self { prev: None }
    }

    /// Samples current system CPU usage as an integer percentage (0..=100).
    /// Returns `0` on the first sample (baseline) or if the Win32 call fails.
    pub fn sample_percent(&mut self) -> u8 {
        let Some((idle, kernel, user)) = read_system_times() else {
            return 0;
        };

        let percent = match self.prev {
            Some((prev_idle, prev_kernel, prev_user)) => compute_cpu_percent(
                idle.saturating_sub(prev_idle),
                kernel.saturating_sub(prev_kernel),
                user.saturating_sub(prev_user),
            ),
            None => 0,
        };

        self.prev = Some((idle, kernel, user));
        percent
    }
}

/// Computes CPU usage percentage (0..=100) from `GetSystemTimes` deltas.
///
/// Note: On Windows, `kernel_delta` already includes `idle_delta`.
pub fn compute_cpu_percent(idle_delta: u64, kernel_delta: u64, user_delta: u64) -> u8 {
    let total = kernel_delta.saturating_add(user_delta);
    if total == 0 {
        return 0;
    }
    let busy = total.saturating_sub(idle_delta);
    ((busy as f64 / total as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

/// Computes RAM usage percentage (0..=100) from total and available physical memory bytes.
pub fn compute_ram_percent(total_phys: u64, avail_phys: u64) -> u8 {
    if total_phys == 0 {
        return 0;
    }
    let used = total_phys.saturating_sub(avail_phys);
    ((used as f64 / total_phys as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

/// Parses raw `SYSTEM_POWER_STATUS` fields into `BatteryMetrics`.
pub fn parse_battery_status(
    ac_line_status: u8,
    battery_flag: u8,
    life_percent: u8,
) -> BatteryMetrics {
    // 128 (0x80) = no system battery, 255 (0xFF) = unknown.
    let present = (battery_flag & 128) == 0 && battery_flag != 255;
    if !present {
        return BatteryMetrics::default();
    }

    let percent = if life_percent <= 100 { life_percent } else { 0 };
    // Bit 3 (8) = charging; ACLineStatus == 1 = AC online.
    let charging = (battery_flag & 8) != 0 || ac_line_status == 1;

    BatteryMetrics {
        percent,
        charging,
        present: true,
    }
}

/// Reads current physical RAM usage percentage (0..=100).
pub fn read_ram_usage_percent() -> u8 {
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };

    // SAFETY: `mem.dwLength` is initialized to the exact struct size as required by Win32.
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok();
    if !ok {
        return 0;
    }

    compute_ram_percent(mem.ullTotalPhys, mem.ullAvailPhys)
}

/// Reads current system battery status.
pub fn read_battery_status() -> BatteryMetrics {
    let mut status = SYSTEM_POWER_STATUS::default();

    // SAFETY: `status` is a valid mutable `SYSTEM_POWER_STATUS` pointer.
    let ok = unsafe { GetSystemPowerStatus(&mut status) }.is_ok();
    if !ok {
        return BatteryMetrics::default();
    }

    parse_battery_status(
        status.ACLineStatus,
        status.BatteryFlag,
        status.BatteryLifePercent,
    )
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();

    // SAFETY: All three out-pointers are valid mutable `FILETIME` values.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;

    Some((
        filetime_to_u64(idle),
        filetime_to_u64(kernel),
        filetime_to_u64(user),
    ))
}

#[inline]
fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_zero_total_returns_zero() {
        assert_eq!(compute_cpu_percent(0, 0, 0), 0);
    }

    #[test]
    fn cpu_percent_all_idle_returns_zero() {
        assert_eq!(compute_cpu_percent(1000, 1000, 0), 0);
    }

    #[test]
    fn cpu_percent_half_busy() {
        // kernel = 600 (includes 500 idle), user = 400 -> total = 1000, busy = 500 -> 50%
        assert_eq!(compute_cpu_percent(500, 600, 400), 50);
    }

    #[test]
    fn cpu_percent_clamps_when_idle_exceeds_total() {
        assert_eq!(compute_cpu_percent(1200, 1000, 0), 0);
    }

    #[test]
    fn ram_percent_handles_zero_and_normal_values() {
        assert_eq!(compute_ram_percent(0, 0), 0);
        assert_eq!(compute_ram_percent(16_000, 16_000), 0);
        assert_eq!(compute_ram_percent(16_000, 4_000), 75);
        assert_eq!(compute_ram_percent(16_000, 0), 100);
        assert_eq!(compute_ram_percent(16_000, 20_000), 0);
    }

    #[test]
    fn battery_status_no_battery_or_unknown() {
        assert_eq!(
            parse_battery_status(1, 128, 255),
            BatteryMetrics {
                percent: 0,
                charging: false,
                present: false,
            }
        );
        assert_eq!(
            parse_battery_status(255, 255, 255),
            BatteryMetrics {
                percent: 0,
                charging: false,
                present: false,
            }
        );
    }

    #[test]
    fn battery_status_charging_and_discharging() {
        assert_eq!(
            parse_battery_status(1, 9, 82),
            BatteryMetrics {
                percent: 82,
                charging: true,
                present: true,
            }
        );
        assert_eq!(
            parse_battery_status(0, 1, 64),
            BatteryMetrics {
                percent: 64,
                charging: false,
                present: true,
            }
        );
        assert_eq!(
            parse_battery_status(0, 0, 255),
            BatteryMetrics {
                percent: 0,
                charging: false,
                present: true,
            }
        );
    }
}
