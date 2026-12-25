use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// The complete string-valued settings object persisted by Ethra.
///
/// This deliberately keeps keys the current UI does not know about so a
/// Slint host can update one setting without deleting newer `bloom-*` keys.
pub type RawSettings = HashMap<String, String>;

/// An arbitrary JSON-valued settings object. Unlike [`RawSettings`], this
/// document preserves unknown keys and nested/non-string values verbatim.
pub type SettingsDocument = HashMap<String, Value>;

#[derive(Debug)]
pub enum SettingsDocumentReadError {
    Read(io::Error),
    InvalidJson(serde_json::Error),
}

impl fmt::Display for SettingsDocumentReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => error.fmt(f),
            Self::InvalidJson(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SettingsDocumentReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::InvalidJson(error) => Some(error),
        }
    }
}

impl SettingsDocumentReadError {
    fn into_io_error(self) -> io::Error {
        match self {
            Self::Read(error) => error,
            Self::InvalidJson(error) => io::Error::new(io::ErrorKind::InvalidData, error),
        }
    }
}

static RAW_SETTINGS_LOCK: Mutex<()> = Mutex::new(());
static NEXT_SETTINGS_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

/// An exclusive lock on the persistent sibling `<settings-file>.lock` file.
/// The lock file is intentionally left in place so every process coordinates
/// through the same filesystem object; dropping this guard releases the lock.
pub struct SettingsFileLock {
    _file: File,
}

/// Acquire an exclusive cross-process lock associated with a settings path.
/// Callers that also use an in-process mutex must acquire that mutex first.
pub fn lock_settings_file(path: &Path) -> io::Result<SettingsFileLock> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings path has no file name",
        )
    })?;
    let lock_path = parent.join(format!("{}.lock", file_name.to_string_lossy()));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    file.lock()?;
    Ok(SettingsFileLock { _file: file })
}

/// Read a generic settings document without filtering, coercing, or normalizing
/// any key or value. A missing file is an empty document; malformed JSON and
/// filesystem errors remain distinguishable to host wrappers.
pub fn read_settings_document(path: &Path) -> Result<SettingsDocument, SettingsDocumentReadError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(SettingsDocument::new());
        }
        Err(error) => return Err(SettingsDocumentReadError::Read(error)),
    };
    serde_json::from_str(content.trim_start_matches('\u{feff}'))
        .map_err(SettingsDocumentReadError::InvalidJson)
}

/// Replace a generic settings document through a same-directory atomic rename.
/// Existing malformed documents are refused so callers cannot silently erase
/// data after an earlier read/parse problem. Callers coordinate transactions
/// with [`lock_settings_file`] and must not nest that lock inside this API.
pub fn write_settings_document(path: &Path, settings: &SettingsDocument) -> io::Result<()> {
    let _existing =
        read_settings_document(path).map_err(SettingsDocumentReadError::into_io_error)?;
    let content = serde_json::to_vec(settings)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    atomic_write_settings_bytes(path, &content)
}

#[derive(Debug, Clone, PartialEq)]
pub struct EthraSettings {
    pub dark_mode: bool,
    pub scale: f32,
    pub overlay_display: String,
    pub alttab_enabled: bool,
    pub alttab_confirm_on_release: bool,
    pub alttab_edge_trigger: bool,
    pub alttab_position: String,
    pub alttab_shadow_enabled: bool,
    pub alttab_shadow_intensity: f32,
    pub alttab_shadow_spread: i32,
    pub volume_overlay_enabled: bool,
    pub brightness_overlay_enabled: bool,
    pub overlay_shadow_enabled: bool,
    pub overlay_shadow_intensity: f32,
    pub overlay_shadow_spread: i32,
    pub corners_enabled: bool,
    pub corner_size: i32,
}

impl Default for EthraSettings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            scale: 1.0,
            overlay_display: "primary".to_string(),
            alttab_enabled: true,
            alttab_confirm_on_release: true,
            alttab_edge_trigger: false,
            alttab_position: "right".to_string(),
            alttab_shadow_enabled: true,
            alttab_shadow_intensity: 0.5,
            alttab_shadow_spread: 0,
            volume_overlay_enabled: true,
            brightness_overlay_enabled: true,
            overlay_shadow_enabled: true,
            overlay_shadow_intensity: 0.5,
            overlay_shadow_spread: 0,
            corners_enabled: true,
            corner_size: 26,
        }
    }
}

fn parse_bool(map: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match map.get(key).map(|s| s.trim().to_ascii_lowercase()) {
        Some(ref v) if v == "true" => true,
        Some(ref v) if v == "false" => false,
        _ => default,
    }
}

fn parse_f32(map: &HashMap<String, String>, key: &str, default: f32) -> f32 {
    map.get(key)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn parse_i32(map: &HashMap<String, String>, key: &str, default: i32) -> i32 {
    map.get(key)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(default)
}

impl EthraSettings {
    pub fn from_map(map: &HashMap<String, String>) -> Self {
        let mut s = Self::default();
        if let Some(theme) = map.get("bloom-theme") {
            s.dark_mode = !theme.eq_ignore_ascii_case("light");
        }
        s.scale = parse_f32(map, "bloom-scale", s.scale).clamp(0.5, 2.5);
        if let Some(disp) = map.get("bloom-overlay-display") {
            if !disp.trim().is_empty() {
                s.overlay_display = disp.trim().to_string();
            }
        }
        s.alttab_enabled = parse_bool(map, "bloom-alttab-enabled", s.alttab_enabled);
        s.alttab_confirm_on_release = parse_bool(
            map,
            "bloom-alttab-confirm-on-release",
            s.alttab_confirm_on_release,
        );
        s.alttab_edge_trigger = parse_bool(map, "bloom-alttab-edge-trigger", s.alttab_edge_trigger);
        if let Some(pos) = map.get("bloom-alttab-position") {
            s.alttab_position = if pos.trim().eq_ignore_ascii_case("left") {
                "left".to_string()
            } else {
                "right".to_string()
            };
        }
        s.alttab_shadow_enabled =
            parse_bool(map, "bloom-alttab-shadow-enabled", s.alttab_shadow_enabled);
        s.alttab_shadow_intensity = parse_f32(
            map,
            "bloom-alttab-shadow-intensity",
            s.alttab_shadow_intensity,
        );
        s.alttab_shadow_spread =
            parse_i32(map, "bloom-alttab-shadow-spread", s.alttab_shadow_spread);
        s.volume_overlay_enabled = parse_bool(
            map,
            "bloom-volume-overlay-enabled",
            s.volume_overlay_enabled,
        );
        s.brightness_overlay_enabled = parse_bool(
            map,
            "bloom-brightness-overlay-enabled",
            s.brightness_overlay_enabled,
        );
        s.overlay_shadow_enabled = parse_bool(
            map,
            "bloom-overlay-shadow-enabled",
            s.overlay_shadow_enabled,
        );
        s.overlay_shadow_intensity = parse_f32(
            map,
            "bloom-overlay-shadow-intensity",
            s.overlay_shadow_intensity,
        );
        s.overlay_shadow_spread =
            parse_i32(map, "bloom-overlay-shadow-spread", s.overlay_shadow_spread);
        s.corners_enabled = parse_bool(map, "bloom-corners-enabled", s.corners_enabled);
        s.corner_size = parse_i32(map, "bloom-corner-size", s.corner_size).clamp(0, 80);
        s
    }

    pub fn from_json_str(json: &str) -> Self {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(json) else {
            return Self::default();
        };
        let mut map = HashMap::with_capacity(obj.len());
        for (k, v) in obj {
            let val_str = match v {
                Value::String(s) => s,
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            map.insert(k, val_str);
        }
        Self::from_map(&map)
    }
}

/// Compatibility settings path retained across upgrades (`%APPDATA%/bloom/settings.json`).
pub fn default_settings_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("bloom").join("settings.json"))
}

fn default_settings_path_or_error() -> io::Result<PathBuf> {
    default_settings_path()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
}

/// Load all raw Bloom setting keys from `%APPDATA%/bloom/settings.json`.
/// Missing files are treated as a fresh install; malformed files return an
/// error so a subsequent save cannot silently replace the user's data.
pub fn load_default_raw_settings() -> io::Result<RawSettings> {
    load_raw_settings(&default_settings_path_or_error()?)
}

/// Load a complete raw settings map. Unknown `bloom-*` keys are preserved.
/// JSON booleans and numbers from older files are normalized to strings.
pub fn load_raw_settings(path: &Path) -> io::Result<RawSettings> {
    read_raw_settings_unlocked(path)
}

/// Replace the settings map atomically after validating the current file.
/// If an existing file is malformed, it is left untouched and an error is
/// returned instead of overwriting it.
pub fn write_raw_settings(path: &Path, settings: &RawSettings) -> io::Result<()> {
    let _guard = RAW_SETTINGS_LOCK
        .lock()
        .map_err(|_| io::Error::other("settings file lock is poisoned"))?;
    let _file_guard = lock_settings_file(path)?;
    let _existing = read_raw_settings_unlocked(path)?;
    validate_raw_settings(settings)?;
    atomic_write_raw_settings(path, settings)
}

/// Read, modify, and atomically write settings under one process-wide lock.
/// Use this API for setting updates so concurrent callers cannot lose writes.
pub fn update_raw_settings<F>(path: &Path, update: F) -> io::Result<RawSettings>
where
    F: FnOnce(&mut RawSettings),
{
    let _guard = RAW_SETTINGS_LOCK
        .lock()
        .map_err(|_| io::Error::other("settings file lock is poisoned"))?;
    let _file_guard = lock_settings_file(path)?;
    let mut settings = read_raw_settings_unlocked(path)?;
    update(&mut settings);
    validate_raw_settings(&settings)?;
    atomic_write_raw_settings(path, &settings)?;
    Ok(settings)
}

/// Atomically replace `%APPDATA%/bloom/settings.json` after validating it.
pub fn write_default_raw_settings(settings: &RawSettings) -> io::Result<()> {
    write_raw_settings(&default_settings_path_or_error()?, settings)
}

/// Perform a serialized read-modify-write on `%APPDATA%/bloom/settings.json`.
pub fn update_default_raw_settings<F>(update: F) -> io::Result<RawSettings>
where
    F: FnOnce(&mut RawSettings),
{
    update_raw_settings(&default_settings_path_or_error()?, update)
}

fn read_raw_settings_unlocked(path: &Path) -> io::Result<RawSettings> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RawSettings::new());
        }
        Err(error) => return Err(error),
    };
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let value: Value = serde_json::from_str(content)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let Value::Object(object) = value else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "settings file must contain a JSON object",
        ));
    };

    let mut settings = RawSettings::with_capacity(object.len());
    for (key, value) in object {
        if !key.starts_with("bloom-") {
            continue;
        }
        let value = match value {
            Value::String(value) => value,
            Value::Bool(value) => value.to_string(),
            Value::Number(value) => value.to_string(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("setting {key} must have a scalar string-compatible value"),
                ));
            }
        };
        settings.insert(key, value);
    }
    Ok(settings)
}

fn validate_raw_settings(settings: &RawSettings) -> io::Result<()> {
    if let Some(key) = settings
        .keys()
        .find(|key| !key.starts_with("bloom-") || key.len() == "bloom-".len())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid Bloom setting key: {key}"),
        ));
    }
    Ok(())
}

fn atomic_write_raw_settings(path: &Path, settings: &RawSettings) -> io::Result<()> {
    let content = serde_json::to_vec_pretty(settings)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    atomic_write_settings_bytes(path, &content)
}

pub(crate) fn atomic_write_settings_bytes(path: &Path, content: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings path has no file name",
        )
    })?;
    let (temporary_path, mut temporary_file) = loop {
        let suffix = NEXT_SETTINGS_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
        let temporary_name = format!(
            "{}.tmp-{}-{suffix}",
            file_name.to_string_lossy(),
            std::process::id()
        );
        let temporary_path = parent.join(temporary_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_path)
        {
            Ok(file) => break (temporary_path, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    let write_result = temporary_file
        .write_all(content)
        .and_then(|()| temporary_file.sync_all());
    drop(temporary_file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary_path, path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    Ok(())
}

pub fn load_settings(path: &Path) -> EthraSettings {
    match std::fs::read_to_string(path) {
        Ok(content) => EthraSettings::from_json_str(&content),
        Err(_) => EthraSettings::default(),
    }
}

/// Poll `settings.json` mtime in a background thread and emit updates when changed.
pub fn watch_settings_file(path: PathBuf, on_change: Arc<dyn Fn(EthraSettings) + Send + Sync>) {
    std::thread::Builder::new()
        .name("ethra-settings-watcher".to_string())
        .spawn(move || {
            let mut last_mtime: Option<SystemTime> =
                std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                if mtime != last_mtime && mtime.is_some() {
                    last_mtime = mtime;
                    let settings = load_settings(&path);
                    on_change(settings);
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    struct TempSettingsFile {
        directory: PathBuf,
        path: PathBuf,
    }

    impl TempSettingsFile {
        fn new() -> Self {
            let suffix = NEXT_SETTINGS_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
            let directory = std::env::temp_dir().join(format!(
                "ethra-core-settings-{}-{suffix}",
                std::process::id()
            ));
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join("settings.json");
            Self { directory, path }
        }
    }

    impl Drop for TempSettingsFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    fn generic_settings_document_roundtrips_nested_unknown_values() {
        let file = TempSettingsFile::new();
        let settings = SettingsDocument::from([
            (
                "bloom-future-setting".into(),
                serde_json::json!({"nested":[1,true,null,{"mode":"future"}]}),
            ),
            ("custom-extension".into(), serde_json::json!(false)),
        ]);

        write_settings_document(&file.path, &settings).unwrap();
        assert_eq!(read_settings_document(&file.path).unwrap(), settings);

        let replacement = SettingsDocument::from([("unrelated".into(), serde_json::json!([2, 3]))]);
        write_settings_document(&file.path, &replacement).unwrap();
        assert_eq!(read_settings_document(&file.path).unwrap(), replacement);
    }

    #[test]
    fn generic_settings_document_accepts_bom_and_missing_files() {
        let file = TempSettingsFile::new();
        assert!(read_settings_document(&file.path).unwrap().is_empty());

        fs::write(
            &file.path,
            b"\xEF\xBB\xBF{\"bloom-future\":{\"enabled\":true}}",
        )
        .unwrap();
        assert_eq!(
            read_settings_document(&file.path).unwrap()["bloom-future"],
            serde_json::json!({"enabled": true})
        );
    }

    #[test]
    fn generic_settings_document_refuses_malformed_replacement() {
        let file = TempSettingsFile::new();
        let malformed = br#"{"bloom-nested":["incomplete"}"#;
        fs::write(&file.path, malformed).unwrap();
        let replacement = SettingsDocument::from([("bloom-new".into(), serde_json::json!(true))]);

        assert!(write_settings_document(&file.path, &replacement).is_err());
        assert_eq!(fs::read(&file.path).unwrap(), malformed);
    }

    #[test]
    fn atomic_settings_document_write_cleans_temp_after_replace_error() {
        let file = TempSettingsFile::new();
        fs::create_dir(&file.path).unwrap();

        assert!(atomic_write_settings_bytes(&file.path, b"{}").is_err());
        let entries: Vec<_> = fs::read_dir(&file.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("settings.json")]);
    }

    #[test]
    fn parses_bloom_settings_json() {
        let raw = r#"{
            "bloom-theme": "light",
            "bloom-scale": "1.25",
            "bloom-alttab-position": "left",
            "bloom-alttab-edge-trigger": "true",
            "bloom-alttab-confirm-on-release": "false",
            "bloom-corner-size": "32"
        }"#;
        let s = EthraSettings::from_json_str(raw);
        assert!(!s.dark_mode);
        assert!((s.scale - 1.25).abs() < f32::EPSILON);
        assert_eq!(s.alttab_position, "left");
        assert!(s.alttab_edge_trigger);
        assert!(!s.alttab_confirm_on_release);
        assert_eq!(s.corner_size, 32);
    }

    #[test]
    fn raw_settings_roundtrip_preserves_unknown_bloom_keys() {
        let file = TempSettingsFile::new();
        let settings = HashMap::from([
            ("bloom-theme".to_string(), "light".to_string()),
            (
                "bloom-future-setting".to_string(),
                "preserve me".to_string(),
            ),
        ]);

        write_raw_settings(&file.path, &settings).unwrap();

        assert_eq!(load_raw_settings(&file.path).unwrap(), settings);
    }

    #[test]
    fn raw_settings_load_accepts_utf8_bom() {
        let file = TempSettingsFile::new();
        fs::write(
            &file.path,
            b"\xEF\xBB\xBF{\"bloom-theme\":\"light\",\"bloom-scale\":\"1.25\"}",
        )
        .unwrap();

        let settings = load_raw_settings(&file.path).unwrap();
        assert_eq!(
            settings.get("bloom-theme").map(String::as_str),
            Some("light")
        );
        assert_eq!(
            settings.get("bloom-scale").map(String::as_str),
            Some("1.25")
        );
    }

    #[test]
    fn missing_raw_settings_file_is_empty() {
        let file = TempSettingsFile::new();

        assert!(load_raw_settings(&file.path).unwrap().is_empty());
    }

    #[test]
    fn malformed_raw_settings_refuse_to_overwrite_existing_file() {
        let file = TempSettingsFile::new();
        let malformed = br#"{"bloom-theme":"light""#;
        fs::write(&file.path, malformed).unwrap();
        let replacement = HashMap::from([("bloom-theme".to_string(), "dark".to_string())]);

        assert!(write_raw_settings(&file.path, &replacement).is_err());
        assert!(update_raw_settings(&file.path, |settings| {
            settings.insert("bloom-theme".to_string(), "dark".to_string());
        })
        .is_err());
        assert_eq!(fs::read(&file.path).unwrap(), malformed);
    }

    #[test]
    fn raw_settings_serialize_values_as_json_strings() {
        let file = TempSettingsFile::new();
        let settings = HashMap::from([
            ("bloom-scale".to_string(), "1.25".to_string()),
            ("bloom-alttab-enabled".to_string(), "true".to_string()),
        ]);

        write_raw_settings(&file.path, &settings).unwrap();

        let json: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
        let object = json.as_object().unwrap();
        assert!(object.values().all(Value::is_string));
        assert_eq!(load_raw_settings(&file.path).unwrap(), settings);
    }

    #[test]
    fn concurrent_raw_setting_updates_do_not_drop_keys() {
        let file = TempSettingsFile::new();
        let path = file.path.clone();
        let workers = 8;
        let threads: Vec<_> = (0..workers)
            .map(|index| {
                let path = path.clone();
                std::thread::spawn(move || {
                    update_raw_settings(&path, |settings| {
                        settings.insert(format!("bloom-concurrent-{index}"), index.to_string());
                    })
                    .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }

        let settings = load_raw_settings(&file.path).unwrap();
        assert_eq!(settings.len(), workers);
        for index in 0..workers {
            assert_eq!(
                settings.get(&format!("bloom-concurrent-{index}")),
                Some(&index.to_string())
            );
        }
    }

    #[test]
    fn path_lock_child_process_entrypoint() {
        let Some(path) = std::env::var_os("ETHRA_SETTINGS_LOCK_CHILD_PATH") else {
            return;
        };
        let marker = std::env::var_os("ETHRA_SETTINGS_LOCK_CHILD_MARKER").unwrap();
        let _guard = lock_settings_file(Path::new(&path)).unwrap();
        fs::write(marker, b"acquired").unwrap();
    }

    #[test]
    fn path_update_child_process_entrypoint() {
        let Some(path) = std::env::var_os("ETHRA_SETTINGS_UPDATE_CHILD_PATH") else {
            return;
        };
        let key = std::env::var("ETHRA_SETTINGS_UPDATE_CHILD_KEY").unwrap();
        let value = std::env::var("ETHRA_SETTINGS_UPDATE_CHILD_VALUE").unwrap();
        let ready = std::env::var_os("ETHRA_SETTINGS_UPDATE_CHILD_READY").unwrap();
        let start = std::env::var_os("ETHRA_SETTINGS_UPDATE_CHILD_START").unwrap();
        fs::write(ready, b"ready").unwrap();
        while !Path::new(&start).exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        update_raw_settings(Path::new(&path), |settings| {
            settings.insert(key, value);
        })
        .unwrap();
    }

    #[test]
    fn path_lock_blocks_another_process_until_guard_drops() {
        let file = TempSettingsFile::new();
        let marker = file.directory.join("child-acquired");
        let _ = fs::remove_file(&marker);
        let guard = lock_settings_file(&file.path).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("settings::tests::path_lock_child_process_entrypoint")
            .env("ETHRA_SETTINGS_LOCK_CHILD_PATH", &file.path)
            .env("ETHRA_SETTINGS_LOCK_CHILD_MARKER", &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!marker.exists(), "child acquired a held path lock");

        drop(guard);
        let status = child.wait().unwrap();
        assert!(status.success(), "child process failed: {status}");
        assert_eq!(fs::read(&marker).unwrap(), b"acquired");

        // The persistent lock file remains available and can be locked again.
        drop(lock_settings_file(&file.path).unwrap());
    }

    #[test]
    fn separate_process_updates_keep_disjoint_keys() {
        let file = TempSettingsFile::new();
        let start = file.directory.join("start-updates");
        let children: Vec<_> = (0..2)
            .map(|index| {
                let ready = file.directory.join(format!("ready-{index}"));
                let child = Command::new(std::env::current_exe().unwrap())
                    .arg("--exact")
                    .arg("settings::tests::path_update_child_process_entrypoint")
                    .env("ETHRA_SETTINGS_UPDATE_CHILD_PATH", &file.path)
                    .env(
                        "ETHRA_SETTINGS_UPDATE_CHILD_KEY",
                        format!("bloom-process-{index}"),
                    )
                    .env(
                        "ETHRA_SETTINGS_UPDATE_CHILD_VALUE",
                        format!("value-{index}"),
                    )
                    .env("ETHRA_SETTINGS_UPDATE_CHILD_READY", &ready)
                    .env("ETHRA_SETTINGS_UPDATE_CHILD_START", &start)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                (child, ready)
            })
            .collect();

        let deadline = Instant::now() + Duration::from_secs(5);
        while children.iter().any(|(_, ready)| !ready.exists()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(children.iter().all(|(_, ready)| ready.exists()));
        fs::write(&start, b"go").unwrap();

        for (mut child, _) in children {
            let status = child.wait().unwrap();
            assert!(status.success(), "child process failed: {status}");
        }
        let settings = load_raw_settings(&file.path).unwrap();
        assert_eq!(settings.len(), 2);
        assert_eq!(settings.get("bloom-process-0").map(String::as_str), Some("value-0"));
        assert_eq!(settings.get("bloom-process-1").map(String::as_str), Some("value-1"));
    }

    #[test]
    fn replace_and_update_are_serialized() {
        let file = TempSettingsFile::new();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let update_path = file.path.clone();
        let updater = std::thread::spawn(move || {
            update_raw_settings(&update_path, |settings| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                settings.insert("bloom-update".into(), "kept-until-replace".into());
            })
            .unwrap();
        });
        entered_rx.recv().unwrap();

        let replace_path = file.path.clone();
        let (replace_started_tx, replace_started_rx) = std::sync::mpsc::channel();
        let replacement = RawSettings::from([("bloom-replaced".into(), "true".into())]);
        let replacer = std::thread::spawn(move || {
            replace_started_tx.send(()).unwrap();
            write_raw_settings(&replace_path, &replacement).unwrap();
        });
        replace_started_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        release_tx.send(()).unwrap();

        updater.join().unwrap();
        replacer.join().unwrap();
        assert_eq!(
            load_raw_settings(&file.path).unwrap(),
            RawSettings::from([("bloom-replaced".into(), "true".into())])
        );
    }
}
