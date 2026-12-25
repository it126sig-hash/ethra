use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{HRESULT, PCWSTR, w};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const STARTUP_APPROVED_RUN_KEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const ETHRA_VALUE: PCWSTR = w!("Ethra");
const MAX_REGISTRY_COMMAND_BYTES: u32 = 64 * 1024;

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn is_missing_registry_error(error: &windows::core::Error) -> bool {
    error.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
        || error.code() == HRESULT::from_win32(ERROR_PATH_NOT_FOUND.0)
}

fn is_debug_path(path: &Path) -> bool {
    let lower = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    lower.contains("\\target\\debug\\") || lower.ends_with("\\debug\\ethra-app.exe")
}

pub fn ethra_is_enabled() -> Result<bool, String> {
    startup_is_enabled(ETHRA_VALUE, is_ethra_release_executable)
}

fn is_ethra_release_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("ethra-app.exe"))
        && !is_debug_path(path)
}

fn is_ethra_release_executable(path: &Path) -> bool {
    is_ethra_release_path(path) && path.is_file()
}

fn startup_is_enabled(value: PCWSTR, matches: fn(&Path) -> bool) -> Result<bool, String> {
    let key = unsafe {
        let mut key = HKEY::default();
        match RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_READ, &mut key).ok() {
            Ok(()) => RegistryKey(key),
            Err(error) if is_missing_registry_error(&error) => return Ok(false),
            Err(error) => return Err(format!("Failed to open Windows Run registry key: {error}")),
        }
    };

    let mut kind = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    unsafe {
        match RegQueryValueExW(
            key.0,
            value,
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
        .ok()
        {
            Ok(()) => {}
            Err(error) if is_missing_registry_error(&error) => return Ok(false),
            Err(error) => return Err(format!("Failed to query Ethra autostart: {error}")),
        }
    }
    if kind != REG_SZ || size == 0 || size > MAX_REGISTRY_COMMAND_BYTES {
        return Ok(false);
    }

    let mut bytes = vec![0u8; size as usize];
    unsafe {
        RegQueryValueExW(
            key.0,
            value,
            None,
            Some(&mut kind),
            Some(bytes.as_mut_ptr()),
            Some(&mut size),
        )
        .ok()
        .map_err(|error| format!("Failed to read Ethra autostart: {error}"))?;
    }
    if kind != REG_SZ || size > MAX_REGISTRY_COMMAND_BYTES {
        return Ok(false);
    }
    bytes.truncate(size as usize);
    let wide: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|character| *character != 0)
        .collect();
    let command = String::from_utf16(&wide)
        .map_err(|error| format!("Ethra autostart registry value is not valid UTF-16: {error}"))?;
    let Some(executable) = executable_from_command(&command) else {
        return Ok(false);
    };
    Ok(matches(&executable))
}

/// Enable or disable Ethra's per-user startup value.
pub fn set_ethra_enabled(enabled: bool) -> Result<(), String> {
    set_startup(ETHRA_VALUE, enabled, || {
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        if cfg!(debug_assertions) || !is_ethra_release_executable(&executable) {
            return Err("Install Ethra or run its release build to enable startup.".into());
        }
        Ok(executable)
    })
}

fn set_startup(
    value: PCWSTR,
    enabled: bool,
    resolve: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<(), String> {
    if !enabled {
        let key = unsafe {
            let mut key = HKEY::default();
            match RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_SET_VALUE, &mut key).ok() {
                Ok(()) => RegistryKey(key),
                Err(error) if is_missing_registry_error(&error) => return Ok(()),
                Err(error) => {
                    return Err(format!("Failed to open Windows Run registry key: {error}"));
                }
            }
        };
        return unsafe {
            match RegDeleteValueW(key.0, value).ok() {
                Ok(()) => Ok(()),
                Err(error) if is_missing_registry_error(&error) => Ok(()),
                Err(error) => Err(format!("Failed to remove Ethra autostart value: {error}")),
            }
        };
    }

    let executable = resolve()?;
    let command = format!("\"{}\"", executable.display());
    let wide: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };

    let key = unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_SET_VALUE, &mut key)
            .ok()
            .map_err(|error| format!("Failed to open Windows Run registry key: {error}"))?;
        RegistryKey(key)
    };
    unsafe {
        RegSetValueExW(key.0, value, None, REG_SZ, Some(bytes))
            .ok()
            .map_err(|error| format!("Failed to write Ethra autostart value: {error}"))?;
    }

    // StartupApproved is advisory. Preserve the established enabled marker,
    // but keep it best-effort so a registry failure does not undo Run.
    let startup_approved_key = unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_RUN_KEY,
            Some(0),
            KEY_SET_VALUE,
            &mut key,
        )
        .ok()
        .is_err()
        {
            None
        } else {
            Some(RegistryKey(key))
        }
    };
    if let Some(key) = startup_approved_key {
        let enabled_marker = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        unsafe {
            let _ = RegSetValueExW(key.0, value, None, REG_BINARY, Some(&enabled_marker));
        }
    }
    Ok(())
}

fn executable_from_command(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    if let Some(quoted) = command.strip_prefix('"') {
        let (path, _) = quoted.split_once('"')?;
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
        return None;
    }
    command
        .split_whitespace()
        .next()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::{executable_from_command, is_ethra_release_path, is_debug_path};
    use std::path::Path;

    #[test]
    fn rejects_debug_and_non_ethra_executables() {
        assert!(is_debug_path(Path::new(r"C:\repo\target\debug\ethra-app.exe")));
        assert!(is_debug_path(Path::new(r"C:\repo\debug\ethra-app.exe")));
        assert!(!is_ethra_release_path(Path::new(r"C:\repo\target\debug\ethra-app.exe")));
        assert!(!is_ethra_release_path(Path::new(r"C:\repo\target\release\bloom.exe")));
        assert!(is_ethra_release_path(Path::new(r"C:\repo\target\release\ethra-app.exe")));
    }

    #[test]
    fn parses_quoted_run_commands_with_spaces() {
        assert_eq!(
            executable_from_command(r#""C:\Program Files\Ethra\ethra-app.exe" --silent"#),
            Some(Path::new(r"C:\Program Files\Ethra\ethra-app.exe").to_path_buf())
        );
    }
}
