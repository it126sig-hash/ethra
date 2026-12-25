//! Blocking helpers for Windows Runtime radio state.

use windows::Devices::Radios::{Radio, RadioKind, RadioState};

/// Reads whether the requested radio is enabled.
///
/// COM MTA initialization is best-effort, preserving best-effort initialization behavior.
/// If Windows exposes no matching radio, this returns `false`.
pub fn get_radio_state_sync(kind: RadioKind) -> Result<bool, String> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
    let radios = Radio::GetRadiosAsync()
        .and_then(|operation| operation.join())
        .map_err(|error| error.to_string())?;
    for index in 0..radios.Size().unwrap_or(0) {
        if let Ok(radio) = radios.GetAt(index) {
            if radio.Kind().ok() == Some(kind) {
                return Ok(radio.State().ok() == Some(RadioState::On));
            }
        }
    }
    Ok(false)
}

/// Changes the requested radio state.
///
/// A failed access request is ignored. Get/set errors are returned as strings,
/// and a missing radio is treated as a successful no-op, preserving the host
/// command contract.
pub fn set_radio_state_sync(kind: RadioKind, enabled: bool) -> Result<(), String> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
    let _ = Radio::RequestAccessAsync().and_then(|operation| operation.join());
    let radios = Radio::GetRadiosAsync()
        .and_then(|operation| operation.join())
        .map_err(|error| error.to_string())?;
    for index in 0..radios.Size().unwrap_or(0) {
        if let Ok(radio) = radios.GetAt(index) {
            if radio.Kind().ok() == Some(kind) {
                let target = if enabled {
                    RadioState::On
                } else {
                    RadioState::Off
                };
                let status = radio
                    .SetStateAsync(target)
                    .and_then(|operation| operation.join())
                    .map_err(|error| error.to_string())?;
                if status == windows::Devices::Radios::RadioAccessStatus::Allowed {
                    return Ok(());
                }
                return Err(format!("Radio state change status: {:?}", status));
            }
        }
    }
    Ok(())
}
