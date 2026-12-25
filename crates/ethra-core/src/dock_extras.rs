use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize)]
pub struct DockExtra {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub path: String,
    pub icon: Option<String>,
    pub removable: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct CustomFolder {
    pub name: String,
    pub path: String,
}

// Win32 GetDriveTypeW values. Kept here so the display-name helper is host-independent.
pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;
pub const DRIVE_RAMDISK: u32 = 6;

const DRIVE_DEFAULT_NAMES: &[(u32, &str)] = &[
    (DRIVE_REMOVABLE, "Removable Disk"),
    (DRIVE_FIXED, "Local Disk"),
    (DRIVE_REMOTE, "Network Drive"),
    (DRIVE_CDROM, "DVD Drive"),
    (DRIVE_RAMDISK, "RAM Disk"),
];

pub fn parse_custom_folders(raw: &str) -> Vec<CustomFolder> {
    serde_json::from_str::<Vec<serde_json::Value>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect()
}

pub fn folder_name_from_path(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

pub fn set_custom_folder(folders: &mut Vec<CustomFolder>, path: &str, enabled: bool) {
    let key = path.to_lowercase();
    let matches = |folder: &CustomFolder| folder.path.to_lowercase() == key;
    if !enabled {
        folders.retain(|folder| !matches(folder));
    } else if !path.is_empty() && !folders.iter().any(matches) {
        folders.push(CustomFolder {
            name: folder_name_from_path(path).into(),
            path: path.into(),
        });
    }
}

const KNOWN_FOLDERS: [&str; 6] = [
    "desktop",
    "downloads",
    "documents",
    "pictures",
    "music",
    "videos",
];

pub fn enabled_folders(raw: Option<&str>) -> Vec<String> {
    parse_enabled_folders(raw.unwrap_or("downloads"))
        .into_iter()
        .filter(|id| id != "none")
        .collect()
}

pub fn serialize_enabled_folders(ids: &[String]) -> String {
    KNOWN_FOLDERS
        .into_iter()
        .filter(|id| ids.iter().any(|item| item == id))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn toggle_enabled_folder(raw: Option<&str>, id: &str) -> String {
    let mut ids = enabled_folders(raw);
    if ids.iter().any(|item| item == id) {
        ids.retain(|item| item != id);
    } else {
        ids.push(id.into());
    }
    let saved = serialize_enabled_folders(&ids);
    if saved.is_empty() {
        "none".into()
    } else {
        saved
    }
}

pub fn parse_enabled_folders(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|id| id.trim().to_lowercase())
        .filter(|id| !id.is_empty())
        .collect()
}

pub fn drive_display_name(
    label: Option<&str>,
    remote: Option<&str>,
    drive_type: u32,
    letter: char,
) -> String {
    let base = label
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .or_else(|| {
            remote
                .and_then(|unc| unc.trim_end_matches('\\').rsplit('\\').next())
                .filter(|share| !share.is_empty())
                .map(|share| share.to_string())
        })
        .or_else(|| {
            DRIVE_DEFAULT_NAMES
                .iter()
                .find(|(t, _)| *t == drive_type)
                .map(|(_, name)| name.to_string())
        })
        .unwrap_or_else(|| "Drive".to_string());
    format!("{} ({}:)", base, letter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dock_extra_json_keeps_all_fields_and_null_icon() {
        let extra = DockExtra {
            id: "drive:C".into(),
            kind: "drive".into(),
            name: "Windows (C:)".into(),
            path: "C:\\".into(),
            icon: None,
            removable: false,
        };

        assert_eq!(
            serde_json::to_value(extra).unwrap(),
            json!({
                "id": "drive:C",
                "kind": "drive",
                "name": "Windows (C:)",
                "path": "C:\\",
                "icon": null,
                "removable": false
            })
        );
    }

    #[test]
    fn parses_custom_folders_and_rejects_junk() {
        let folders = parse_custom_folders(r#"[{"name":"Projects","path":"D:\\Projects"}]"#);
        assert_eq!(
            folders,
            vec![CustomFolder {
                name: "Projects".into(),
                path: "D:\\Projects".into()
            }]
        );
        assert!(parse_custom_folders("not json").is_empty());
        assert!(parse_custom_folders("[{\"name\":\"x\"}]").is_empty());
    }

    #[test]
    fn parses_enabled_folders_with_legacy_semantics() {
        assert_eq!(
            parse_enabled_folders("Downloads, documents ,pictures"),
            vec!["downloads", "documents", "pictures"]
        );
        assert_eq!(parse_enabled_folders("none"), vec!["none"]);
        assert!(parse_enabled_folders("").is_empty());
    }

    #[test]
    fn folder_preferences_round_trip_in_canonical_order() {
        assert_eq!(enabled_folders(None), ["downloads"]);
        for empty in ["", "none"] {
            assert!(enabled_folders(Some(empty)).is_empty());
            assert_eq!(toggle_enabled_folder(Some(empty), "music"), "music");
        }
        assert_eq!(
            serialize_enabled_folders(&enabled_folders(Some("videos,downloads,bogus"))),
            "downloads,videos"
        );
        let mut raw = "downloads".to_owned();
        for (id, expected) in [
            ("pictures", "downloads,pictures"),
            ("downloads", "pictures"),
            ("pictures", "none"),
        ] {
            raw = toggle_enabled_folder(Some(&raw), id);
            assert_eq!(raw, expected);
        }
    }

    #[test]
    fn custom_folder_edits_preserve_spelling_and_ignore_case() {
        let mut folders = parse_custom_folders("");
        for path in [r"D:\Projects", r"E:\Media\", r"d:\projects"] {
            set_custom_folder(&mut folders, path, true);
        }
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[0].path, r"D:\Projects");
        assert_eq!(folders[1].name, "Media");
        assert_eq!(
            folder_name_from_path("C:/Users/sehaj/Documents"),
            "Documents"
        );
        let raw = serde_json::to_string(&folders).unwrap();
        assert_eq!(parse_custom_folders(&raw), folders);
        set_custom_folder(&mut folders, r"d:\projects", false);
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, r"E:\Media\");
    }

    #[test]
    fn drive_names_keep_label_remote_and_fallback_precedence() {
        assert_eq!(
            drive_display_name(Some("Windows"), None, DRIVE_FIXED, 'C'),
            "Windows (C:)"
        );
        assert_eq!(
            drive_display_name(Some(""), None, DRIVE_REMOVABLE, 'E'),
            "Removable Disk (E:)"
        );
        assert_eq!(
            drive_display_name(None, Some("\\\\server\\projects"), DRIVE_REMOTE, 'Z'),
            "projects (Z:)"
        );
        assert_eq!(
            drive_display_name(
                Some("Games"),
                Some("\\\\server\\projects"),
                DRIVE_REMOTE,
                'Z'
            ),
            "Games (Z:)"
        );
        assert_eq!(
            drive_display_name(None, None, DRIVE_CDROM, 'D'),
            "DVD Drive (D:)"
        );
        assert_eq!(drive_display_name(None, None, 99, 'Q'), "Drive (Q:)");
    }
}
