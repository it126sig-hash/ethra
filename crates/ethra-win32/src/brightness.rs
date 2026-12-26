use ethra_core::audio::OverlayHudEvent;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use windows::core::BOOL;
use windows::Win32::Graphics::Gdi::HMONITOR;
use wmi::{COMLibrary, WMIConnection};

#[derive(Deserialize)]
#[serde(rename = "WmiMonitorBrightness", rename_all = "PascalCase")]
struct WmiMonitorBrightness {
    current_brightness: u8,
    instance_name: String,
}

#[derive(Deserialize)]
#[serde(rename = "WmiMonitorBrightnessMethods")]
struct WmiMonitorBrightnessMethods {
    #[serde(rename = "__Path")]
    path: String,
    #[serde(rename = "InstanceName")]
    instance_name: String,
}

// WMI represents CIM_UINT32 (Timeout) as VT_I4.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct BrightnessParams {
    timeout: i32,
    brightness: u8,
}

fn internal_brightness(write: Option<u32>, allow_external: bool) -> Option<u32> {
    let fallback = || if allow_external { primary_brightness(write) } else { None };
    let Ok(com) = COMLibrary::new() else { return fallback() };
    let Ok(connection) = WMIConnection::with_namespace_path(r"ROOT\WMI", com) else { return fallback() };
    let panels = || {
        connection.raw_query::<WmiMonitorBrightness>(
            "SELECT CurrentBrightness, InstanceName FROM WmiMonitorBrightness WHERE Active = TRUE",
        )
    };
    let Some(panel) = panels().ok().and_then(|panels| panels.into_iter().next()) else {
        return fallback();
    };
    let Some(level) = write else {
        return Some(panel.current_brightness.into());
    };
    let methods: Vec<WmiMonitorBrightnessMethods> = connection.query().ok()?;
    let target = methods
        .iter()
        .find(|m| m.instance_name == panel.instance_name)?;
    connection
        .exec_instance_method::<WmiMonitorBrightnessMethods, _, ()>(
            "WmiSetBrightness",
            &target.path,
            BrightnessParams {
                timeout: 0,
                brightness: level.min(100) as u8,
            },
        )
        .ok()?;
    panels()
        .ok()?
        .into_iter()
        .find(|p| p.instance_name == panel.instance_name)
        .map(|p| u32::from(p.current_brightness))
}

pub fn try_get_brightness() -> Option<u32> {
    internal_brightness(None, true)
}

pub fn try_set_brightness(brightness: u32) -> Option<u32> {
    internal_brightness(Some(brightness), true)
}

/// Query current internal display brightness (`0..=100`) via WMI, if supported.
pub fn get_brightness() -> Option<u32> {
    internal_brightness(None, false)
}

/// Set internal display brightness (`0..=100`) via WMI.
pub fn set_brightness(brightness: u32) {
    let _ = internal_brightness(Some(brightness), false);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PhysicalMonitor {
    handle: usize,
    description: [u16; 128],
}
#[link(name = "dxva2")]
unsafe extern "system" {
    fn GetNumberOfPhysicalMonitorsFromHMONITOR(monitor: HMONITOR, count: *mut u32) -> BOOL;
    fn GetPhysicalMonitorsFromHMONITOR(
        monitor: HMONITOR,
        array_size: u32,
        monitors: *mut PhysicalMonitor,
    ) -> BOOL;
    fn DestroyPhysicalMonitors(array_size: u32, monitors: *mut PhysicalMonitor) -> BOOL;
    fn GetMonitorBrightness(
        monitor: usize,
        min: *mut u32,
        current: *mut u32,
        max: *mut u32,
    ) -> BOOL;
    fn SetMonitorBrightness(monitor: usize, brightness: u32) -> BOOL;
}

fn with_physical_monitors<T>(
    monitor: HMONITOR,
    f: impl FnOnce(&[PhysicalMonitor]) -> T,
) -> Option<T> {
    unsafe {
        let mut count = 0;
        if !GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).as_bool() || count == 0 {
            return None;
        }
        let mut monitors = vec![std::mem::zeroed::<PhysicalMonitor>(); count as usize];
        if !GetPhysicalMonitorsFromHMONITOR(monitor, count, monitors.as_mut_ptr()).as_bool() {
            return None;
        }
        let result = f(&monitors);
        let _ = DestroyPhysicalMonitors(count, monitors.as_mut_ptr());
        Some(result)
    }
}

fn primary_brightness(write: Option<u32>) -> Option<u32> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};

    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    with_physical_monitors(monitor, |monitors| {
        let handle = monitors.first()?.handle;
        let read = || {
            let (mut min, mut current, mut max) = (0, 0, 0);
            let ok = unsafe { GetMonitorBrightness(handle, &mut min, &mut current, &mut max) };
            (ok.as_bool() && min < max && (min..=max).contains(&current))
                .then_some((min, current, max))
        };
        let (min, current, max) = read()?;
        let current = if let Some(percent) = write {
            let raw =
                min + ((u64::from(max - min) * u64::from(percent.min(100)) + 50) / 100) as u32;
            if !unsafe { SetMonitorBrightness(handle, raw) }.as_bool() {
                return None;
            }
            read()?.1
        } else {
            current
        };
        Some(((current.saturating_sub(min) as f64 / (max - min) as f64) * 100.0).round() as u32)
    })?
}

fn set_physical_monitors_brightness(brightness: u32) {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC};

    unsafe extern "system" fn monitor_enum_proc(
        hmonitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        with_physical_monitors(hmonitor, |monitors| {
            for monitor in monitors {
                if monitor.handle != 0 {
                    let _ = unsafe { SetMonitorBrightness(monitor.handle, lparam.0 as u32) };
                }
            }
        });
        true.into()
    }

    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(monitor_enum_proc),
            LPARAM(brightness as isize),
        )
    };
}

/// Run coalesced brightness writes for internal WMI panels and external DXVA2 monitors.
pub fn start_brightness_set_worker(rx: std::sync::mpsc::Receiver<u32>) {
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_ALL,
            COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
        };
        use windows::Win32::System::Variant::{VariantClear, VARENUM, VARIANT};
        use windows::Win32::System::Wmi::{
            IWbemClassObject, IWbemLocator, WbemLocator, WBEM_GENERIC_FLAG_TYPE,
        };

        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let locator: IWbemLocator = match CoCreateInstance(&WbemLocator, None, CLSCTX_ALL) {
            Ok(locator) => locator,
            Err(_) => {
                CoUninitialize();
                return;
            }
        };
        let namespace = windows::core::BSTR::from("root\\WMI");
        let empty_bstr = windows::core::BSTR::new();
        let services = match locator.ConnectServer(
            &namespace,
            &empty_bstr,
            &empty_bstr,
            &empty_bstr,
            0,
            &empty_bstr,
            None,
        ) {
            Ok(services) => services,
            Err(_) => {
                CoUninitialize();
                return;
            }
        };

        // Without proxy impersonation, WMI may reject writes when process-wide
        // COM security has not been initialized.
        let _ = CoSetProxyBlanket(
            &services,
            10,
            0,
            windows::core::PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        );

        let set_brightness_params = {
            let mut class_def: Option<IWbemClassObject> = None;
            let mut in_cls: Option<IWbemClassObject> = None;
            if services
                .GetObject(
                    &windows::core::BSTR::from("WmiMonitorBrightnessMethods"),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None,
                    Some(&mut class_def),
                    None,
                )
                .is_ok()
            {
                if let Some(ref class_def) = class_def {
                    let _ = class_def.GetMethod(
                        windows::core::w!("WmiSetBrightness"),
                        0i32,
                        &mut in_cls,
                        std::ptr::null_mut(),
                    );
                }
            }
            in_cls
        };

        while let Ok(mut brightness) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                brightness = newer;
            }
            let brightness = brightness.min(100);
            let wql = windows::core::BSTR::from("WQL");
            let query = windows::core::BSTR::from("SELECT * FROM WmiMonitorBrightnessMethods");
            if let Ok(enum_obj) = services.ExecQuery(&wql, &query, WBEM_GENERIC_FLAG_TYPE(0), None)
            {
                let mut row = [None::<IWbemClassObject>; 1];
                let mut returned = 0u32;
                while enum_obj.Next(-1i32, &mut row, &mut returned).is_ok() && returned > 0 {
                    if let Some(obj) = row[0].take() {
                        let mut var = VARIANT::default();
                        if obj
                            .Get(windows::core::w!("__RELPATH"), 0i32, &mut var, None, None)
                            .is_ok()
                        {
                            let relpath = var.Anonymous.Anonymous.Anonymous.bstrVal.to_string();
                            let _ = VariantClear(&mut var);
                            if !relpath.is_empty() {
                                let object_path = windows::core::BSTR::from(relpath.as_str());
                                let method_name = windows::core::BSTR::from("WmiSetBrightness");
                                if let Some(ref in_cls) = set_brightness_params {
                                    if let Ok(in_params) = in_cls.SpawnInstance(0i32) {
                                        let mut brightness_var = VARIANT::default();
                                        let brightness_anon =
                                            &mut brightness_var.Anonymous.Anonymous;
                                        brightness_anon.vt = VARENUM(17); // VT_UI1
                                        brightness_anon.Anonymous.bVal = brightness as u8;
                                        let _ = in_params.Put(
                                            windows::core::w!("Brightness"),
                                            0i32,
                                            &brightness_var,
                                            0,
                                        );

                                        let mut timeout_var = VARIANT::default();
                                        let timeout_anon = &mut timeout_var.Anonymous.Anonymous;
                                        timeout_anon.vt = VARENUM(3); // VT_I4
                                        timeout_anon.Anonymous.lVal = 0i32;
                                        let _ = in_params.Put(
                                            windows::core::w!("Timeout"),
                                            0i32,
                                            &timeout_var,
                                            0,
                                        );

                                        let _ = services.ExecMethod(
                                            &object_path,
                                            &method_name,
                                            WBEM_GENERIC_FLAG_TYPE(0),
                                            None,
                                            Some(&in_params),
                                            None,
                                            None,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            set_physical_monitors_brightness(brightness);
        }
        CoUninitialize();
    });
}

/// Poll WMI brightness in a background thread and emit `OverlayHudEvent::BrightnessChanged` on changes.
pub fn start_brightness_poll_worker(on_event: Arc<dyn Fn(OverlayHudEvent) + Send + Sync>) {
    std::thread::Builder::new()
        .name("ethra-brightness-poll".to_string())
        .spawn(move || {
            let mut last = get_brightness();
            if last.is_none() {
                // Desktop monitor without WMI brightness support; no need to poll aggressively.
                return;
            }
            loop {
                std::thread::sleep(Duration::from_millis(120));
                let cur = get_brightness();
                if let (Some(c), Some(l)) = (cur, last) {
                    if c != l {
                        last = Some(c);
                        on_event(OverlayHudEvent::BrightnessChanged { brightness: c });
                    }
                }
            }
        })
        .ok();
}
