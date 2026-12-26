use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_SETSTATE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowA, GetWindowRect, IsWindowVisible, SetWindowPos, ShowWindow,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW,
};

const PRIMARY_TASKBAR_CLASS: &[u8] = b"Shell_TrayWnd\0";
const SECONDARY_TASKBAR_CLASS: &[u8] = b"Shell_SecondaryTrayWnd";
const PARKED_COORDINATE: i32 = -10_000;

#[derive(Debug, Clone, PartialEq)]
struct TaskbarMarker {
    original_state: Option<u32>,
    owner_pid: Option<u32>,
    primary: Option<RECT>,
    work_area: Option<RECT>,
    secondary: HashMap<isize, RECT>,
}

#[derive(Debug, Clone)]
struct TaskbarSnapshot {
    original_state: u32,
    primary: RECT,
    work_area: Option<RECT>,
    secondary: HashMap<isize, RECT>,
}

/// Owns a taskbar hide session and restores Explorer when dropped.
pub struct TaskbarLease {
    marker: PathBuf,
    owner_pid: u32,
    restored: bool,
    snapshot: TaskbarSnapshot,
}

impl TaskbarLease {
    /// Saves the current taskbar state, starts crash recovery, then hides all taskbars.
    pub fn acquire(marker: &Path, watchdog_executable: &Path) -> io::Result<Self> {
        if marker.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "taskbar recovery marker already exists",
            ));
        }

        let snapshot = capture_snapshot()?;
        let owner_pid = std::process::id();
        write_marker_atomic(marker, &serialize_marker(&snapshot, owner_pid))?;

        if let Err(error) = Command::new(watchdog_executable)
            .arg("--taskbar-watchdog")
            .arg(owner_pid.to_string())
            .arg(marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = fs::remove_file(marker);
            return Err(error);
        }

        if let Err(error) = hide_taskbars(&snapshot) {
            return match restore_from_marker(marker, Some(owner_pid)) {
                Ok(()) => Err(error),
                Err(restore_error) => Err(io::Error::other(format!(
                    "taskbar hide failed ({error}) and rollback is pending watchdog recovery ({restore_error})"
                ))),
            };
        }

        Ok(Self {
            marker: marker.to_owned(),
            owner_pid,
            restored: false,
            snapshot,
        })
    }

    fn verify_owner(&self) -> io::Result<()> {
        parse_marker(&fs::read_to_string(&self.marker)?)
            .filter(|saved| !self.restored && saved.owner_pid == Some(self.owner_pid) && saved.work_area.is_some())
            .ok_or_else(|| io::Error::other("Dock does not own work area recovery"))?;
        Ok(())
    }

    /// Check Explorer after AppBar re-layout. Never call while the tray worker
    /// owns a temporary native-tray exposure.
    pub fn ensure_hidden(&self) -> io::Result<()> {
        let primary = find_primary_taskbar()
            .ok_or_else(|| io::Error::other("Windows primary taskbar disappeared"))?;
        let secondary = secondary_taskbars();
        if secondary.len() != self.snapshot.secondary.len() {
            return Err(io::Error::other("Taskbar set changed during takeover"));
        }
        if std::iter::once(primary).chain(secondary)
            .any(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
        {
            self.verify_owner()?;
            hide_taskbars(&self.snapshot)?;
        }
        Ok(())
    }

    pub fn work_area_matches(&self, monitor: RECT, width: i32) -> io::Result<bool> {
        Ok(primary_work_area()? == self.dock_work_area(monitor, width)?)
    }

    fn dock_work_area(&self, monitor: RECT, width: i32) -> io::Result<RECT> {
        dock_work_area(
            self.snapshot.work_area.ok_or_else(|| io::Error::other("Original work area unavailable"))?,
            self.snapshot.primary, monitor, width,
        ).ok_or_else(|| io::Error::other("Dock leaves no valid available work area"))
    }

    /// Release only the captured native taskbar inset, then reserve the Dock.
    /// The complete original work area remains in the watchdog marker.
    pub fn set_dock_work_area(&self, monitor: RECT, width: i32) -> io::Result<()> {
        self.verify_owner()?;
        let area = self.dock_work_area(monitor, width)?;
        if primary_work_area()? != area {
            apply_primary_work_area(area, false)?;
        }
        Ok(())
    }

    /// Restores taskbars and removes the marker only after Windows verifies placement.
    pub fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        restore_from_marker(&self.marker, Some(self.owner_pid))?;
        self.restored = true;
        Ok(())
    }
}

impl Drop for TaskbarLease {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("Taskbar restore deferred to crash watchdog: {error}");
        }
    }
}

/// Recovers a marker left by a prior Bloom process after the host has exclusive ownership.
pub fn recover_stale_marker(marker: &Path) -> io::Result<()> {
    if !marker.exists() {
        return Ok(());
    }

    if let Some(pid) = fs::read_to_string(marker)
        .ok()
        .and_then(|contents| parse_marker(&contents))
        .and_then(|saved| saved.owner_pid)
    {
        if process_is_running(pid)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "taskbar recovery marker belongs to a running Bloom process",
            ));
        }
    }

    restore_from_marker(marker, None)
}

/// Entry point for the independent watchdog process.
pub fn run_taskbar_watchdog(parent_pid: u32, marker: PathBuf) {
    if wait_for_process_exit(parent_pid).is_err() {
        return;
    }

    for _ in 0..120 {
        let Some(saved) = fs::read_to_string(&marker)
            .ok()
            .and_then(|contents| parse_marker(&contents))
        else {
            return;
        };
        if saved.owner_pid != Some(parent_pid) {
            return;
        }
        if restore_from_marker(&marker, Some(parent_pid)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn capture_snapshot() -> io::Result<TaskbarSnapshot> {
    let primary_hwnd = find_primary_taskbar().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Windows primary taskbar was not found",
        )
    })?;
    let primary = placed_window_rect(primary_hwnd)
        .or_else(|| appbar_taskbar_rect(primary_hwnd))
        .ok_or_else(|| io::Error::other("primary taskbar has no placed rectangle"))?;

    let mut state_data = appbar_data(primary_hwnd);
    let original_state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut state_data) as u32 };
    let mut secondary = HashMap::new();
    for hwnd in secondary_taskbars() {
        let rect = placed_window_rect(hwnd)
            .or_else(|| appbar_taskbar_rect(hwnd))
            .ok_or_else(|| io::Error::other("secondary taskbar has no placed rectangle"))?;
        secondary.insert(hwnd.0 as isize, rect);
    }

    Ok(TaskbarSnapshot {
        original_state,
        work_area: Some(primary_work_area()?),
        primary,
        secondary,
    })
}

fn primary_work_area() -> io::Result<RECT> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut rect = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut rect as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }?;
    Ok(rect)
}

fn apply_primary_work_area(mut rect: RECT, notify: bool) -> io::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPIF_SENDCHANGE, SPI_SETWORKAREA,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some((&mut rect as *mut RECT).cast()),
            if notify {
                SPIF_SENDCHANGE
            } else {
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)
            },
        )
    }?;
    Ok(())
}

// The original Windows taskbar may be on any monitor edge. Preserve
// unrelated insets and reclaim only the boundary the taskbar occupied.
fn dock_work_area(mut area: RECT, taskbar: RECT, monitor: RECT, width: i32) -> Option<RECT> {
    let bar_width = taskbar.right - taskbar.left;
    let bar_height = taskbar.bottom - taskbar.top;
    if bar_width <= 0 || bar_height <= 0 || width <= 0 {
        return None;
    }
    if bar_width >= bar_height {
        if taskbar.bottom >= monitor.bottom && area.bottom == taskbar.top {
            area.bottom = monitor.bottom;
        } else if taskbar.top <= monitor.top && area.top == taskbar.bottom {
            area.top = monitor.top;
        }
    } else if taskbar.right >= monitor.right && area.right == taskbar.left {
        area.right = monitor.right;
    } else if taskbar.left <= monitor.left && area.left == taskbar.right {
        area.left = monitor.left;
    }
    // Preserve any unrelated appbar inset.
    area.left = area.left.max(monitor.left.checked_add(width)?);
    (area.left < area.right && area.top < area.bottom
        && area.left >= monitor.left && area.right <= monitor.right
        && area.top >= monitor.top && area.bottom <= monitor.bottom).then_some(area)
}

#[test]
fn dock_work_area_reclaims_native_bottom_and_preserves_other_insets() {
    let monitor = RECT { left: 0, top: 0, right: 1920, bottom: 1200 };
    let bottom = RECT { left: 0, top: 1152, right: 1920, bottom: 1200 };
    let area = RECT { left: 0, top: 24, right: 1900, bottom: 1152 };
    assert_eq!(dock_work_area(area, bottom, monitor, 48), Some(RECT {
        left: 48, top: 24, right: 1900, bottom: 1200
    }));
    let left = RECT { left: 0, top: 0, right: 48, bottom: 1200 };
    let area = RECT { left: 48, top: 0, right: 1920, bottom: 1200 };
    assert_eq!(dock_work_area(area, left, monitor, 64), Some(RECT {
        left: 64, top: 0, right: 1920, bottom: 1200
    }));
    assert!(dock_work_area(area, left, monitor, 1920).is_none());
}

fn hide_taskbars(snapshot: &TaskbarSnapshot) -> io::Result<()> {
    let primary = find_primary_taskbar().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Windows primary taskbar disappeared",
        )
    })?;
    // Hide the shell windows directly and keep the user's global AppBar state
    // unchanged. The marker still records that state for compatible recovery.
    let mut windows = vec![primary];
    windows.extend(secondary_taskbars());
    for hwnd in windows {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = SetWindowPos(
                hwnd,
                None,
                PARKED_COORDINATE,
                PARKED_COORDINATE,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW,
            );
        }
    }

    let mut current = Vec::new();
    current.push(primary);
    current.extend(secondary_taskbars());
    let hidden = current
        .into_iter()
        .all(|hwnd| !unsafe { IsWindowVisible(hwnd).as_bool() });
    if !hidden {
        return Err(io::Error::other("Windows did not hide every taskbar"));
    }

    // Ensure the snapshot is still the one captured before this hide operation.
    if snapshot.secondary.len() + 1 != current_taskbar_count(primary) {
        return Err(io::Error::other("taskbar set changed during takeover"));
    }
    Ok(())
}

fn current_taskbar_count(primary: HWND) -> usize {
    usize::from(!primary.0.is_null()) + secondary_taskbars().len()
}

fn restore_from_marker(marker: &Path, expected_owner: Option<u32>) -> io::Result<()> {
    let contents = fs::read_to_string(marker)?;
    let saved = parse_marker(&contents)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid taskbar marker"))?;
    if expected_owner.is_some() && saved.owner_pid != expected_owner {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "taskbar marker is owned by another process",
        ));
    }

    let primary = find_primary_taskbar()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "primary taskbar not found"))?;
    if let Some(state) = saved.original_state {
        let mut data = appbar_data(primary);
        data.lParam = LPARAM(state as isize);
        unsafe { SHAppBarMessage(ABM_SETSTATE, &mut data) };
        if unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data) } != state as usize {
            return Err(io::Error::other(
                "taskbar auto-hide state restore could not be verified",
            ));
        }
    }

    let primary_rect = saved.primary.or_else(|| appbar_taskbar_rect(primary));
    restore_taskbar_window(primary, primary_rect)?;
    for hwnd in secondary_taskbars() {
        let rect = saved
            .secondary
            .get(&(hwnd.0 as isize))
            .copied()
            .or_else(|| appbar_taskbar_rect(hwnd));
        restore_taskbar_window(hwnd, rect)?;
    }

    if !taskbars_are_visible_and_placed() {
        return Err(io::Error::other("taskbar restore could not be verified"));
    }
    if let Some(work_area) = saved.work_area {
        if primary_work_area()? != work_area {
            apply_primary_work_area(work_area, true)?;
            if primary_work_area()? != work_area {
                return Err(io::Error::other(
                    "Windows did not restore the original work area",
                ));
            }
        }
    }
    fs::remove_file(marker)
}

fn restore_taskbar_window(hwnd: HWND, rect: Option<RECT>) -> io::Result<()> {
    let rect = rect.ok_or_else(|| io::Error::other("taskbar restore rectangle is unavailable"))?;
    if !is_placed_rect(&rect) {
        return Err(io::Error::other(
            "taskbar restore rectangle is not on-screen",
        ));
    }
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .map_err(|error| {
            io::Error::other(format!("could not restore taskbar position: {error}"))
        })?;
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    Ok(())
}

fn taskbars_are_visible_and_placed() -> bool {
    let Some(primary) = find_primary_taskbar() else {
        return false;
    };
    std::iter::once(primary)
        .chain(secondary_taskbars())
        .all(|hwnd| {
            if !unsafe { IsWindowVisible(hwnd).as_bool() } {
                return false;
            }
            placed_window_rect(hwnd).is_some_and(|rect| is_placed_rect(&rect))
        })
}

fn find_primary_taskbar() -> Option<HWND> {
    unsafe {
        FindWindowA(
            windows::core::PCSTR(PRIMARY_TASKBAR_CLASS.as_ptr()),
            windows::core::PCSTR::null(),
        )
        .ok()
    }
}

fn secondary_taskbars() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let output = &mut *(data.0 as *mut Vec<HWND>);
        let mut class = [0u8; 64];
        let length = windows::Win32::UI::WindowsAndMessaging::GetClassNameA(hwnd, &mut class);
        if length > 0 && &class[..length as usize] == SECONDARY_TASKBAR_CLASS {
            output.push(hwnd);
        }
        BOOL(1)
    }

    let mut result = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(collect),
            LPARAM(&mut result as *mut Vec<HWND> as isize),
        );
    }
    result
}

fn placed_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    is_placed_rect(&rect).then_some(rect)
}

fn appbar_taskbar_rect(hwnd: HWND) -> Option<RECT> {
    let mut data = appbar_data(hwnd);
    (unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut data) } != 0)
        .then_some(data.rc)
        .filter(is_placed_rect)
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        ..Default::default()
    }
}

fn is_placed_rect(rect: &RECT) -> bool {
    rect.right > rect.left && rect.bottom > rect.top && rect.left > -9_000 && rect.top > -9_000
}

fn serialize_marker(snapshot: &TaskbarSnapshot, owner_pid: u32) -> String {
    let mut result = format!(
        "abstate={}\npid={}\nprimary={},{},{},{}\n",
        snapshot.original_state,
        owner_pid,
        snapshot.primary.left,
        snapshot.primary.top,
        snapshot.primary.right,
        snapshot.primary.bottom,
    );
    if let Some(rect) = snapshot.work_area {
        result.push_str(&format!(
            "workarea={},{},{},{}\n",
            rect.left, rect.top, rect.right, rect.bottom
        ));
    }
    let mut secondary: Vec<_> = snapshot.secondary.iter().collect();
    secondary.sort_by_key(|(hwnd, _)| **hwnd);
    for (hwnd, rect) in secondary {
        result.push_str(&format!(
            "secondary={hwnd},{},{},{},{}\n",
            rect.left, rect.top, rect.right, rect.bottom,
        ));
    }
    result
}

fn parse_marker(contents: &str) -> Option<TaskbarMarker> {
    if contents.trim().is_empty() {
        return None;
    }
    let mut marker = TaskbarMarker {
        original_state: None,
        owner_pid: None,
        primary: None,
        work_area: None,
        secondary: HashMap::new(),
    };
    for line in contents.lines() {
        if let Some(value) = line.strip_prefix("abstate=") {
            marker.original_state = value.parse().ok();
        } else if let Some(value) = line.strip_prefix("pid=") {
            marker.owner_pid = value.parse().ok();
        } else if let Some(value) = line.strip_prefix("primary=") {
            marker.primary = parse_rect(value.split(','));
        } else if let Some(value) = line.strip_prefix("workarea=") {
            marker.work_area = parse_rect(value.split(','));
        } else if let Some(value) = line.strip_prefix("secondary=") {
            let mut parts = value.split(',');
            if let (Some(hwnd), Some(rect)) = (
                parts.next().and_then(|value| value.parse::<isize>().ok()),
                parse_rect(parts),
            ) {
                marker.secondary.insert(hwnd, rect);
            }
        }
    }
    Some(marker)
}

fn parse_rect<'a>(mut values: impl Iterator<Item = &'a str>) -> Option<RECT> {
    let mut next = || values.next()?.parse::<i32>().ok();
    let rect = RECT {
        left: next()?,
        top: next()?,
        right: next()?,
        bottom: next()?,
    };
    values.next().is_none().then_some(rect)
}

fn write_marker_atomic(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn process_is_running(pid: u32) -> io::Result<bool> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(process) => {
                let wait = WaitForSingleObject(process, 0);
                let _ = CloseHandle(process);
                if wait == WAIT_TIMEOUT {
                    Ok(true)
                } else if wait == WAIT_OBJECT_0 {
                    Ok(false)
                } else {
                    Err(io::Error::other("could not query taskbar owner process"))
                }
            }
            Err(_) if windows::Win32::Foundation::GetLastError().0 == 87 => Ok(false),
            Err(error) => Err(io::Error::other(format!(
                "could not open taskbar owner: {error}"
            ))),
        }
    }
}

fn wait_for_process_exit(pid: u32) -> io::Result<()> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    };

    unsafe {
        let process = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(process) => process,
            Err(_) if windows::Win32::Foundation::GetLastError().0 == 87 => return Ok(()),
            Err(error) => {
                return Err(io::Error::other(format!(
                    "could not open Dock process: {error}"
                )));
            }
        };
        let wait = WaitForSingleObject(process, INFINITE);
        let _ = CloseHandle(process);
        if wait == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(io::Error::other("could not wait for Dock process exit"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn taskbar_marker_roundtrips_state_primary_and_each_secondary() {
        let snapshot = TaskbarSnapshot {
            original_state: 1,
            primary: rect(0, 1040, 1920, 1080),
            work_area: None,
            secondary: HashMap::from([
                (0x2020, rect(-1920, 1040, 0, 1080)),
                (0x1010, rect(1920, 1040, 3840, 1080)),
            ]),
        };

        let parsed = parse_marker(&serialize_marker(&snapshot, 77)).unwrap();
        assert_eq!(parsed.original_state, Some(1));
        assert_eq!(parsed.owner_pid, Some(77));
        assert_eq!(parsed.primary, Some(snapshot.primary));
        assert_eq!(parsed.secondary, snapshot.secondary);
    }

    #[test]
    fn taskbar_marker_reads_legacy_state_only_and_older_minimal_markers() {
        let legacy_state = parse_marker("abstate=3\npid=8\n").unwrap();
        assert_eq!(legacy_state.original_state, Some(3));
        assert_eq!(legacy_state.owner_pid, Some(8));
        assert!(legacy_state.primary.is_none());

        let old = parse_marker("1").unwrap();
        assert_eq!(old.original_state, None);
        assert_eq!(old.owner_pid, None);
    }

    #[test]
    fn damaged_secondary_marker_lines_do_not_discard_valid_taskbars() {
        let parsed = parse_marker(
            "abstate=2\npid=9\nprimary=0,100,1920,140\nsecondary=16,1920,100,3840,140\nsecondary=x,1,2,3,4\n",
        )
        .unwrap();
        assert_eq!(
            parsed.secondary,
            HashMap::from([(16, rect(1920, 100, 3840, 140))])
        );
        assert_eq!(parsed.primary, Some(rect(0, 100, 1920, 140)));
    }

    #[test]
    fn taskbar_restore_rejects_parked_and_empty_rectangles() {
        assert!(is_placed_rect(&rect(-1920, -100, 0, -60)));
        assert!(!is_placed_rect(&rect(-10_000, -10_000, -9_500, -9_960)));
        assert!(!is_placed_rect(&rect(10, 10, 10, 50)));
    }
}
