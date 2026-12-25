//! Windows power schemes without localized command output parsing.

use std::mem::size_of;
use std::ptr::null_mut;
use windows::core::GUID;
use windows::Win32::Foundation::{
    LocalFree, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HLOCAL,
};
use windows::Win32::System::Power::{
    PowerEnumerate, PowerGetActiveScheme, PowerReadFriendlyName, PowerSetActiveScheme,
    ACCESS_SCHEME,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerPlan {
    pub id: String,
    pub name: String,
    pub active: bool,
}

pub fn list_power_plans() -> Result<Vec<PowerPlan>, String> {
    let active = active_scheme()?;
    let mut plans = Vec::new();
    for index in 0.. {
        let mut guid = GUID::zeroed();
        let mut size = size_of::<GUID>() as u32;
        let result = unsafe {
            PowerEnumerate(
                None,
                None,
                None,
                ACCESS_SCHEME,
                index,
                Some((&mut guid as *mut GUID).cast()),
                &mut size,
            )
        };
        if result == ERROR_NO_MORE_ITEMS {
            break;
        }
        result
            .ok()
            .map_err(|e| format!("Couldn't list power plans: {e}"))?;
        if size as usize != size_of::<GUID>() {
            return Err("Windows returned an invalid power plan identifier".into());
        }
        let id = format!("{guid:?}");
        let name = scheme_name(&guid).unwrap_or_else(|| id.clone());
        plans.push(PowerPlan {
            id,
            name,
            active: guid == active,
        });
    }
    Ok(plans)
}

pub fn set_active_power_plan(id: &str) -> Result<(), String> {
    let guid = GUID::try_from(id).map_err(|_| "Invalid power plan identifier".to_string())?;
    unsafe { PowerSetActiveScheme(None, Some(&guid)) }
        .ok()
        .map_err(|e| format!("Couldn't apply the power plan: {e}"))
}

fn active_scheme() -> Result<GUID, String> {
    let mut buffer = null_mut();
    unsafe { PowerGetActiveScheme(None, &mut buffer) }
        .ok()
        .map_err(|e| format!("Couldn't read the active power plan: {e}"))?;
    // Windows allocates the GUID with LocalAlloc and transfers it to the caller.
    let guid = unsafe { buffer.as_ref() }
        .copied()
        .ok_or("Windows returned no active power plan")?;
    unsafe {
        let _ = LocalFree(Some(HLOCAL(buffer.cast())));
    }
    Ok(guid)
}

fn scheme_name(guid: &GUID) -> Option<String> {
    let mut size = 0;
    let result = unsafe { PowerReadFriendlyName(None, Some(guid), None, None, None, &mut size) };
    if !matches!(result, ERROR_MORE_DATA | ERROR_SUCCESS) || size == 0 {
        return None;
    }
    let mut name = vec![0u16; (size as usize).div_ceil(2)];
    unsafe {
        PowerReadFriendlyName(
            None,
            Some(guid),
            None,
            None,
            Some(name.as_mut_ptr().cast()),
            &mut size,
        )
    }
    .ok()
    .ok()?;
    let length = name
        .iter()
        .position(|&word| word == 0)
        .unwrap_or(name.len());
    (length != 0).then(|| String::from_utf16_lossy(&name[..length]))
}
