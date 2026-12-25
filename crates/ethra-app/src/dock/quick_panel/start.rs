use ethra_core::dock_extras::{enabled_folders, parse_custom_folders, CustomFolder};
use ethra_core::settings::{default_settings_path, read_settings_document};
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use windows::core::GUID;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::UpdateAgent::{ISystemInformation, SystemInformation};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

const KNOWN: &[(&str, &str, GUID)] = &[
    ("downloads", "Downloads", FOLDERID_Downloads),
    ("documents", "Documents", FOLDERID_Documents),
    ("profile", "User folder", FOLDERID_Profile),
    ("desktop", "Desktop", FOLDERID_Desktop),
    ("pictures", "Pictures", FOLDERID_Pictures),
    ("music", "Music", FOLDERID_Music),
    ("videos", "Videos", FOLDERID_Videos),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FolderLink {
    pub name: String,
    pub path: String,
    pub custom: bool,
}

fn known_path(id: &GUID) -> Option<String> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let result = path.to_string().ok();
        CoTaskMemFree(Some(path.0.cast()));
        result
    }
}

fn collect_folders(
    enabled: &[String],
    custom: Vec<CustomFolder>,
    resolve: impl Fn(&GUID) -> Option<String>,
    is_directory: impl Fn(&str) -> bool,
) -> Vec<FolderLink> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |name: String, path: String, custom: bool| {
        let key = path.trim_end_matches(['/', '\\']).replace('/', "\\").to_lowercase();
        if !key.is_empty() && Path::new(&path).is_absolute() && !seen.contains(&key)
            && is_directory(&path)
        {
            seen.insert(key);
            rows.push(FolderLink { name, path, custom });
        }
    };
    for (index, (id, name, folder)) in KNOWN.iter().enumerate() {
        if index < 3 || enabled.iter().any(|entry| entry == id) {
            if let Some(path) = resolve(folder) { add((*name).into(), path, false); }
        }
    }
    for entry in custom { add(entry.name, entry.path, true); }
    rows
}

// Read-only Windows Update Agent property; no scan, download, installation or reboot.
fn reboot_required() -> Option<bool> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let result = (|| {
            let info: ISystemInformation =
                CoCreateInstance(&SystemInformation, None, CLSCTX_INPROC_SERVER).ok()?;
            Some(info.RebootRequired().ok()?.0 != 0)
        })();
        CoUninitialize();
        result
    }
}

pub(super) enum StartEvent {
    Folders(Vec<FolderLink>),
    RebootRequired(bool),
}

pub(super) fn load_async() -> Receiver<StartEvent> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let settings = default_settings_path().and_then(|path| read_settings_document(&path).ok()).unwrap_or_default();
        let enabled = enabled_folders(settings.get("bloom-dock-extras-folders").and_then(serde_json::Value::as_str));
        let custom = match settings.get(CUSTOM_FOLDER_KEY) {
            Some(serde_json::Value::String(raw)) => parse_custom_folders(raw),
            Some(value @ serde_json::Value::Array(_)) => parse_custom_folders(&value.to_string()),
            _ => Vec::new(),
        };
        let folders = collect_folders(&enabled, custom, known_path, |p| Path::new(p).is_dir());
        let _ = send.send(StartEvent::Folders(folders));
        let _ = send.send(StartEvent::RebootRequired(reboot_required().unwrap_or(false)));
    });
    receive
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PowerAction { Shutdown, Restart }

impl PowerAction {
    pub fn from_request(value: &str) -> Option<Self> {
        match value { "shutdown" => Some(Self::Shutdown), "restart" => Some(Self::Restart), _ => None }
    }
    pub fn label(self) -> &'static str {
        match self { Self::Shutdown => "Shut down", Self::Restart => "Restart" }
    }
    pub fn arguments(self) -> [&'static str; 3] {
        // A nonzero timeout implies /f on Windows; never force-close applications.
        [match self { Self::Shutdown => "/s", Self::Restart => "/r" }, "/t", "0"]
    }
}

#[derive(Default)]
pub(super) struct Confirmation(Option<PowerAction>);

impl Confirmation {
    pub fn request(&mut self, action: PowerAction) { self.0 = Some(action); }
    pub fn cancel(&mut self) { self.0 = None; }
    pub fn take(&mut self) -> Option<PowerAction> { self.0.take() }
    pub fn label(&self) -> &'static str { self.0.map(PowerAction::label).unwrap_or("") }
}

pub(super) fn execute_power(action: PowerAction) -> Result<(), String> {
    let mut path = vec![0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    if len == 0 || len >= path.len() { return Err("Windows system directory unavailable".into()); }
    let executable = PathBuf::from(String::from_utf16_lossy(&path[..len])).join("shutdown.exe");
    let result = std::process::Command::new(executable)
        .args(action.arguments()).creation_flags(0x08000000).output()
        .map_err(|e| e.to_string())?;
    if result.status.success() { Ok(()) } else {
        Err(format!("Windows refused the power request ({})", result.status))
    }
}

pub(super) fn open_folder(link: FolderLink) -> Result<(), String> {
    if !Path::new(&link.path).is_dir() {
        return Err("Folder is no longer available".into());
    }
    ethra_win32::dock_extras::open_dock_extra("folder", &link.path)
}

const CUSTOM_FOLDER_KEY: &str = "bloom-dock-extras-custom-folders";

fn update_pin_at(settings_path: &Path, folder: &str, add: bool) -> Result<(), String> {
    use ethra_core::settings::{lock_settings_file, read_settings_document, write_settings_document};
    use ethra_core::dock_extras::{set_custom_folder, folder_name_from_path};
    let _guard = lock_settings_file(settings_path).map_err(|e| e.to_string())?;
    let mut document = read_settings_document(settings_path).map_err(|e| e.to_string())?;
    let mut folders: Vec<CustomFolder> = match document.get(CUSTOM_FOLDER_KEY) {
        Some(serde_json::Value::String(raw)) => serde_json::from_str(raw).map_err(|_| "Invalid pinned folder data")?,
        Some(value @ serde_json::Value::Array(_)) => serde_json::from_value(value.clone()).map_err(|_| "Invalid pinned folder data")?,
        None => Vec::new(),
        _ => return Err("Invalid pinned folder data".into()),
    };
    let normalized = |path: &str| path.trim_end_matches(['/', '\\']).replace('/', "\\").to_lowercase();
    let key = normalized(folder);
    if add {
        if !folders.iter().any(|entry| normalized(&entry.path) == key) {
            set_custom_folder(&mut folders, folder, true);
            if let Some(entry) = folders.last_mut() { entry.name = folder_name_from_path(folder).into(); }
        }
    } else {
        folders.retain(|entry| normalized(&entry.path) != key);
    }
    document.insert(CUSTOM_FOLDER_KEY.into(), serde_json::Value::String(
        serde_json::to_string(&folders).map_err(|e| e.to_string())?));
    write_settings_document(settings_path, &document).map_err(|e| e.to_string())
}

pub(super) fn pick_folder() -> Result<(), String> {
    let Some(folder) = rfd::FileDialog::new().set_title("Pin folder to Ethra Start").pick_folder()
        else { return Ok(()); };
    if !folder.is_dir() { return Err("Choose an existing directory".into()); }
    let path = ethra_core::settings::default_settings_path().ok_or("Settings path unavailable")?;
    let folder = folder.to_str().ok_or("Folder path not supported")?;
    update_pin_at(&path, folder, true)
}

pub(super) fn unpin_folder(link: FolderLink) -> Result<(), String> {
    if !link.custom { return Err("Only custom folder pins can be removed".into()); }
    let path = ethra_core::settings::default_settings_path().ok_or("Settings path unavailable")?;
    update_pin_at(&path, &link.path, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mandatory_redirected_and_pinned_folders_are_deduplicated() {
        let custom = vec![
            CustomFolder { name: "Work".into(), path: r"D:\Work".into() },
            CustomFolder { name: "Dup".into(), path: r"d:\work\".into() },
            CustomFolder { name: "Executable".into(), path: r"D:\app.exe".into() },
            CustomFolder { name: "Relative".into(), path: "relative".into() },
        ];
        let rows = collect_folders(&["desktop".into()], custom,
            |id| KNOWN.iter().find(|(_, _, guid)| guid == id)
                .map(|(id, _, _)| format!(r"D:\Redirected\{id}")),
            |path| !path.ends_with(".exe"));
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Downloads", "Documents", "User folder", "Desktop", "Work"]);
        assert_eq!(rows[0].path, r"D:\Redirected\downloads");
    }

    #[test]
    fn pins_round_trip_without_overwriting_unrelated_document_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"bloom-example":true,"unrelated":{"n":1}}"#).unwrap();
        update_pin_at(&path, r"D:\Work", true).unwrap();
        update_pin_at(&path, r"d:\work\", true).unwrap();
        let doc = ethra_core::settings::read_settings_document(&path).unwrap();
        assert_eq!(doc["bloom-example"], serde_json::json!(true));
        assert_eq!(doc["unrelated"], serde_json::json!({"n":1}));
        let pins = parse_custom_folders(doc[CUSTOM_FOLDER_KEY].as_str().unwrap());
        assert_eq!(pins.len(), 1);
        update_pin_at(&path, r"D:\Work", false).unwrap();
        let doc = ethra_core::settings::read_settings_document(&path).unwrap();
        assert!(parse_custom_folders(doc[CUSTOM_FOLDER_KEY].as_str().unwrap()).is_empty());
    }

    #[test]
    fn confirmation_requires_second_action_and_is_one_shot() {
        let mut state = Confirmation::default();
        assert_eq!(state.take(), None);
        state.request(PowerAction::Shutdown);
        assert_eq!(state.label(), "Shut down");
        state.cancel();
        assert_eq!(state.take(), None);
        state.request(PowerAction::Restart);
        let fake_dispatch = |action: PowerAction| action.arguments();
        assert_eq!(state.take().map(fake_dispatch), Some(["/r", "/t", "0"]));
        assert_eq!(state.take(), None);
        assert_eq!(PowerAction::Shutdown.arguments(), ["/s", "/t", "0"]);
        assert_eq!(PowerAction::from_request("arbitrary"), None);
    }
}