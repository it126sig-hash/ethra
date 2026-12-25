//! Start Menu shortcuts. Enumerate on a worker, never in the keyboard hook.
mod applications;
pub mod index;
mod settings;
pub use applications::{applications, Application};
pub use settings::{settings, Setting};
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Programs, SHGetKnownFolderPath, ShellExecuteW,
    KF_FLAG_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Clone, Debug)]
pub struct SearchApp {
    pub name: String,
    pub path: PathBuf,
}

pub fn catalog() -> Vec<SearchApp> {
    let folders = [FOLDERID_Programs, FOLDERID_CommonPrograms]
        .into_iter()
        .filter_map(|id| unsafe {
            let path = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
            let folder = std::ffi::OsString::from_wide(path.as_wide());
            CoTaskMemFree(Some(path.0.cast()));
            Some(PathBuf::from(folder))
        });
    scan(folders)
}

fn scan(roots: impl IntoIterator<Item = PathBuf>) -> Vec<SearchApp> {
    let mut apps = BTreeMap::new();
    for root in roots {
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                // Junctions can loop or lead out of the Start Menu.
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                    continue;
                }
                let path = entry.path();
                if meta.is_dir() {
                    dirs.push(path);
                } else if meta.is_file() && is_shortcut(&path) {
                    let Some(name) = path.file_stem() else {
                        continue;
                    };
                    let name = name.to_string_lossy().into_owned();
                    // User shortcuts override the same menu entry in CommonPrograms.
                    // Keep identically named tools in different program groups.
                    let key = path
                        .strip_prefix(&root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .to_lowercase();
                    apps.entry(key).or_insert(SearchApp { name, path });
                }
            }
        }
    }
    let mut apps: Vec<_> = apps.into_values().collect();
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    apps
}

fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
}

/// Only pass the selected catalog entry. Never interpret the search text as a command.
pub fn launch(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || !is_shortcut(path) || !path.is_file() {
        return Err(format!("Invalid shortcut: {}", path.display()));
    }
    shell_open(path.as_os_str())
}

fn shell_open(target: &std::ffi::OsStr) -> Result<(), String> {
    let wide: Vec<_> = target.encode_wide().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::null(),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        return Err(format!("Shell launch failed ({})", result.0 as isize));
    }
    Ok(())
}

pub use ethra_core::search::score;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_matches_and_requires_every_term() {
        assert_eq!(score(" ", "any"), Some(0));
        assert_eq!(score(" ÉtÉ ", "été"), Some(0));
        assert_eq!(score("code", "Code editor"), Some(1));
        assert_eq!(score("cod", "VS Code"), Some(2));
        assert_eq!(score("ode", "VS Code"), Some(4));
        assert_eq!(score("code vs", "VS Code"), Some(5));
        assert_eq!(score("code pdf", "VS Code"), None);
    }

    #[test]
    fn merges_start_menus_without_losing_distinct_groups() {
        let root = std::env::temp_dir().join(format!(
            "ethra-menu-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let user = root.join("user");
        let common = root.join("common");
        fs::create_dir_all(&user).unwrap();
        assert!(scan([user.clone(), common.clone()]).is_empty());
        fs::create_dir_all(common.join("Tools")).unwrap();
        for path in [
            user.join("App.LNK"),
            common.join("app.lnk"),
            common.join("Tools/App.lnk"),
            user.join("other.txt"),
        ] {
            fs::write(path, []).unwrap();
        }
        let apps = scan([user.clone(), common.clone()]);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "App");
        assert_eq!(apps[0].path, user.join("App.LNK"));
        assert_eq!(apps[1].path, common.join("Tools/App.lnk"));
    }
}
