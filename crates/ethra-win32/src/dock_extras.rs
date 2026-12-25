use base64::Engine as _;
use ethra_core::dock_extras::{
    drive_display_name, parse_custom_folders, parse_enabled_folders, CustomFolder, DockExtra,
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};
use ethra_core::types::RgbaImageData;
use image::ImageEncoder as _;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos, Folder, FolderItem, IShellDispatch, SHGetFileInfoW, SHGetKnownFolderPath,
    SHGetStockIconInfo, SHQueryRecycleBinW, Shell, ShellExecuteW, KF_FLAG_DEFAULT, SHFILEINFOW,
    SHGFI_ICON, SHGFI_LARGEICON, SHGSI_ICON, SHGSI_LARGEICON, SHQUERYRBINFO, SHSTOCKICONINFO,
    SIID_RECYCLER, SIID_RECYCLERFULL,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, SW_SHOWNORMAL};

/// id, display name, known-folder GUID. Order defines the dock and settings order.
const KNOWN_FOLDERS: &[(&str, &str, GUID)] = &[
    ("desktop", "Desktop", FOLDERID_Desktop),
    ("downloads", "Downloads", FOLDERID_Downloads),
    ("documents", "Documents", FOLDERID_Documents),
    ("pictures", "Pictures", FOLDERID_Pictures),
    ("music", "Music", FOLDERID_Music),
    ("videos", "Videos", FOLDERID_Videos),
];

static DOCK_EXTRA_ICONS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static RECYCLE_BIN_STATE: OnceLock<Mutex<RecycleBinState>> = OnceLock::new();

struct RecycleBinState {
    full: bool,
    checked_ms: i64,
}

struct ComApartmentGuard(bool);

impl ComApartmentGuard {
    fn initialize_mta() -> Self {
        // Match the legacy caller: a failed init does not prevent enumeration,
        // and CoUninitialize is called only when this thread initialized COM.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Enumerate dock drives, selected known folders, custom folders and recycle bin.
/// The caller owns settings lookup and should run this blocking work off the UI thread.
pub fn list_dock_extras(
    drives_enabled: bool,
    enabled_folders_raw: &str,
    custom_folders_raw: &str,
    recycle_bin_enabled: bool,
) -> Vec<DockExtra> {
    let _com = ComApartmentGuard::initialize_mta();
    let drives = if drives_enabled {
        list_drives()
    } else {
        Vec::new()
    };
    let folders = list_known_folders(&parse_enabled_folders(enabled_folders_raw));
    let custom_folders = list_custom_folders(custom_folders_raw);
    let recycle_bin = recycle_bin_enabled.then(recycle_bin_extra);
    order_extras(drives, folders, custom_folders, recycle_bin)
}

/// Open a listed extra using the same Explorer routing as the legacy host.
pub fn open_dock_extra(kind: &str, path: &str) -> Result<(), String> {
    let (file, params) = open_target(kind, path);
    shell_execute(file, params, "open")
}

fn open_target<'a>(kind: &'a str, path: &'a str) -> (&'a str, Option<&'a str>) {
    if kind == "recycle-bin" {
        ("explorer.exe", Some("shell:RecycleBinFolder"))
    } else if path.starts_with("shell:") {
        ("explorer.exe", Some(path))
    } else {
        (path, None)
    }
}

/// Eject through Explorer's drive FolderItem on a fresh STA, then use the
/// existing ShellExecute fallback if the COM verb fails.
pub fn eject_dock_extra(path: &str) -> Result<(), String> {
    let path = path.to_string();
    eject_drive_on_sta_thread(path.clone()).or_else(|_| {
        shell_execute(&path, None, "eject").map_err(|_| format!("Could not eject {}", path))
    })
}

fn shell_execute(file: &str, params: Option<&str>, verb: &str) -> Result<(), String> {
    let file_wide = to_wide(file);
    let verb_wide = to_wide(verb);
    let params_wide = params.map(to_wide);
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb_wide.as_ptr()),
            PCWSTR(file_wide.as_ptr()),
            params_wide
                .as_ref()
                .map_or(PCWSTR::null(), |params| PCWSTR(params.as_ptr())),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as usize <= 32 {
        return Err(format!("Could not open {}", file));
    }
    Ok(())
}

fn drive_root_for_shell(path: &str) -> String {
    path.trim_end_matches('\\').to_string()
}

fn eject_drive_on_sta_thread(root: String) -> Result<(), String> {
    let failure = root.clone();
    std::thread::spawn(move || {
        use windows::core::BSTR;

        let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        let result = unsafe {
            (|| -> windows::core::Result<()> {
                let shell: IShellDispatch = CoCreateInstance(&Shell, None, CLSCTX_ALL)?;
                let drives: Folder = shell.NameSpace(&VARIANT::from(17i32))?;
                let item: FolderItem =
                    drives.ParseName(&BSTR::from(drive_root_for_shell(&root)))?;
                item.InvokeVerb(&VARIANT::from("Eject"))
            })()
        };
        if com_initialized {
            unsafe { CoUninitialize() };
        }
        result.map_err(|_| format!("Could not eject {}", root))
    })
    .join()
    .unwrap_or_else(|_| Err(format!("Could not eject {}", failure)))
}

fn order_extras(
    drives: Vec<DockExtra>,
    folders: Vec<DockExtra>,
    custom_folders: Vec<DockExtra>,
    recycle_bin: Option<DockExtra>,
) -> Vec<DockExtra> {
    let mut extras = drives;
    extras.extend(folders);
    extras.extend(custom_folders);
    extras.extend(recycle_bin);
    extras
}

fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn icon_cache() -> &'static Mutex<HashMap<String, String>> {
    DOCK_EXTRA_ICONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn encode_icon(image: &RgbaImageData) -> Option<String> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            &image.rgba,
            image.width,
            image.height,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

unsafe fn file_icon(path: &str) -> Option<String> {
    let wide = to_wide(path);
    let mut info = SHFILEINFOW::default();
    let result = SHGetFileInfoW(
        PCWSTR(wide.as_ptr()),
        Default::default(),
        Some(&mut info),
        std::mem::size_of::<SHFILEINFOW>() as u32,
        SHGFI_ICON | SHGFI_LARGEICON,
    );
    if result == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let icon = crate::icon::hicon_to_rgba(info.hIcon).and_then(|image| encode_icon(&image));
    let _ = DestroyIcon(info.hIcon);
    icon
}

/// Shell icons are cached by path because dock enumeration runs on every poll.
fn icon_for_path(path: &str) -> Option<String> {
    let cache = icon_cache();
    if let Ok(guard) = cache.lock() {
        if let Some(icon) = guard.get(path) {
            return Some(icon.clone());
        }
    }
    let icon = unsafe { file_icon(path) }?;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(path.to_string(), icon.clone());
    }
    Some(icon)
}

unsafe fn stock_icon(full: bool) -> Option<String> {
    let mut info = SHSTOCKICONINFO {
        cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    SHGetStockIconInfo(
        if full {
            SIID_RECYCLERFULL
        } else {
            SIID_RECYCLER
        },
        SHGSI_ICON | SHGSI_LARGEICON,
        &mut info,
    )
    .ok()?;
    let icon = crate::icon::hicon_to_rgba(info.hIcon).and_then(|image| encode_icon(&image));
    let _ = DestroyIcon(info.hIcon);
    icon
}

fn cached_icon(key: &str, extract: impl FnOnce() -> Option<String>) -> Option<String> {
    let cache = icon_cache();
    if let Ok(guard) = cache.lock() {
        if let Some(icon) = guard.get(key) {
            return Some(icon.clone());
        }
    }
    let icon = extract()?;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key.to_string(), icon.clone());
    }
    Some(icon)
}

fn recycle_bin_icon(full: bool) -> Option<String> {
    let key = if full {
        "recycle-bin:full"
    } else {
        "recycle-bin:empty"
    };
    cached_icon(key, || unsafe { stock_icon(full) })
}

/// Query the mapping without touching the network: disconnected drives are skipped
/// rather than blocking the dock's poll loop.
unsafe fn mapped_remote_name(root: &str) -> Option<String> {
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let wide = to_wide(root);
    let mut buffer = [0u16; 512];
    let mut len = buffer.len() as u32;
    let code = WNetGetConnectionW(
        PCWSTR(wide.as_ptr()),
        Some(PWSTR(buffer.as_mut_ptr())),
        &mut len,
    )
    .0;
    if code != 0 {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

unsafe fn drive_label(root: &str) -> Option<String> {
    let wide = to_wide(root);
    let mut buffer = [0u16; 261];
    GetVolumeInformationW(
        PCWSTR(wide.as_ptr()),
        Some(&mut buffer),
        None,
        None,
        None,
        None,
    )
    .ok()?;
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]).trim().to_string())
}

fn list_drives() -> Vec<DockExtra> {
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for slot in 0..26u32 {
        if mask & (1 << slot) == 0 {
            continue;
        }
        let letter = (b'A' + slot as u8) as char;
        let root = format!("{}:\\", letter);
        let wide = to_wide(&root);
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
        if drive_type != DRIVE_FIXED
            && drive_type != DRIVE_REMOVABLE
            && drive_type != DRIVE_REMOTE
            && drive_type != DRIVE_CDROM
            && drive_type != DRIVE_RAMDISK
        {
            continue;
        }

        let unc = if drive_type == DRIVE_REMOTE {
            match unsafe { mapped_remote_name(&root) } {
                Some(unc) => Some(unc),
                None => continue,
            }
        } else {
            None
        };

        // Fixed and RAM disks may be empty; other media must answer a volume query.
        let label = if drive_type == DRIVE_FIXED || drive_type == DRIVE_RAMDISK {
            unsafe { drive_label(&root) }
        } else {
            match unsafe { drive_label(&root) } {
                Some(label) => Some(label),
                None => continue,
            }
        };

        drives.push(DockExtra {
            id: format!("drive:{}", letter),
            kind: "drive".into(),
            name: drive_display_name(label.as_deref(), unc.as_deref(), drive_type, letter),
            path: root.clone(),
            icon: icon_for_path(&root),
            removable: drive_type == DRIVE_REMOVABLE || drive_type == DRIVE_CDROM,
        });
    }
    drives
}

unsafe fn known_folder_path(folder: &GUID) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    let path = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None).ok()?;
    let result = path.to_string().ok();
    CoTaskMemFree(Some(path.0 as *const core::ffi::c_void));
    result.filter(|path| !path.is_empty())
}

fn list_known_folders(enabled: &[String]) -> Vec<DockExtra> {
    KNOWN_FOLDERS
        .iter()
        .filter(|(id, _, _)| enabled.iter().any(|enabled_id| enabled_id == id))
        .filter_map(|(id, name, folder)| {
            let path = unsafe { known_folder_path(folder) }?;
            Some(DockExtra {
                id: format!("folder:{}", id),
                kind: "folder".into(),
                name: name.to_string(),
                icon: icon_for_path(&path),
                path,
                removable: false,
            })
        })
        .collect()
}

fn list_custom_folders(raw: &str) -> Vec<DockExtra> {
    parse_custom_folders(raw)
        .into_iter()
        // A dead UNC path can stall `is_dir`; only local paths are checked.
        .filter(|folder| {
            folder.path.starts_with("\\\\") || std::path::Path::new(&folder.path).is_dir()
        })
        .map(custom_folder_extra)
        .collect()
}

fn custom_folder_extra(folder: CustomFolder) -> DockExtra {
    DockExtra {
        id: format!("custom:{}", folder.path.to_lowercase()),
        kind: "custom".into(),
        name: folder.name,
        icon: icon_for_path(&folder.path),
        path: folder.path,
        removable: false,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Whether the bin holds anything, refreshed at most once a minute.
fn recycle_bin_full() -> bool {
    let state = RECYCLE_BIN_STATE.get_or_init(|| {
        Mutex::new(RecycleBinState {
            full: false,
            checked_ms: 0,
        })
    });
    if let Ok(guard) = state.lock() {
        if now_ms() - guard.checked_ms < 60_000 {
            return guard.full;
        }
    }
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    let full =
        unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.is_ok() && info.i64NumItems > 0;
    if let Ok(mut guard) = state.lock() {
        guard.full = full;
        guard.checked_ms = now_ms();
    }
    full
}

fn recycle_bin_extra() -> DockExtra {
    let full = recycle_bin_full();
    DockExtra {
        id: "recycle-bin".into(),
        kind: "recycle-bin".into(),
        name: "Recycle Bin".into(),
        path: "shell:RecycleBinFolder".into(),
        icon: recycle_bin_icon(full),
        removable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_encoder_keeps_png_data_uri_contract() {
        let image = RgbaImageData {
            width: 1,
            height: 1,
            rgba: vec![10, 20, 30, 255],
        };
        let encoded = encode_icon(&image).expect("valid RGBA encodes");
        let (mime, data) = encoded.split_once(',').expect("data URI separator");
        assert_eq!(mime, "data:image/png;base64");
        let png = base64::engine::general_purpose::STANDARD
            .decode(data)
            .expect("base64 PNG");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn custom_folder_extra_keeps_legacy_id_and_fields() {
        let extra = custom_folder_extra(CustomFolder {
            name: "Projects".into(),
            path: "C:\\Projects".into(),
        });
        assert_eq!(extra.id, "custom:c:\\projects");
        assert_eq!(extra.kind, "custom");
        assert_eq!(extra.name, "Projects");
        assert_eq!(extra.path, "C:\\Projects");
        assert!(!extra.removable);
    }

    #[test]
    fn extra_groups_keep_legacy_output_order() {
        let make = |id: &str| DockExtra {
            id: id.into(),
            kind: id.into(),
            name: id.into(),
            path: id.into(),
            icon: None,
            removable: false,
        };
        let result = order_extras(
            vec![make("drive")],
            vec![make("folder")],
            vec![make("custom")],
            Some(make("recycle-bin")),
        );
        assert_eq!(
            result.into_iter().map(|extra| extra.id).collect::<Vec<_>>(),
            ["drive", "folder", "custom", "recycle-bin"]
        );
    }

    #[test]
    fn open_routing_preserves_recycle_bin_shell_and_path_targets() {
        assert_eq!(
            open_target("recycle-bin", "ignored"),
            ("explorer.exe", Some("shell:RecycleBinFolder"))
        );
        assert_eq!(
            open_target("folder", "shell:Downloads"),
            ("explorer.exe", Some("shell:Downloads"))
        );
        assert_eq!(open_target("drive", "D:\\"), ("D:\\", None));
    }

    #[test]
    fn eject_drive_root_trims_only_trailing_backslashes() {
        assert_eq!(drive_root_for_shell("E:\\\\"), "E:");
        assert_eq!(drive_root_for_shell("E:/"), "E:/");
    }
}
