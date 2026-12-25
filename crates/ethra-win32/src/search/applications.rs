use std::collections::HashSet;
use std::path::{Path, PathBuf};
use windows::core::{GUID, HSTRING};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{IShellDispatch, IShellItem2, SHCreateItemFromParsingName, Shell};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Application {
    pub name: String,
    target: Target,
    id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Shortcut(PathBuf),
    Shell(String),
}

impl Application {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn icon_path(&self) -> &str {
        match &self.target {
            Target::Shortcut(path) => path.to_str().unwrap_or_default(),
            Target::Shell(path) => path,
        }
    }
    pub fn launch(&self) -> Result<(), String> {
        match &self.target {
            Target::Shortcut(path) => super::launch(path),
            Target::Shell(path) => super::shell_open(path.as_ref()),
        }
    }
}

fn shortcut_id(path: &Path) -> Option<String> {
    // PKEY_AppUserModel_ID on the shortcut identifies the AppsFolder entry.
    const APP_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };
    unsafe {
        let item: IShellItem2 =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let value = item.GetString(&APP_ID).ok()?;
        let result = value.to_string().ok();
        CoTaskMemFree(Some(value.0.cast()));
        result.filter(|s| !s.is_empty())
    }
}

fn shell_apps() -> windows::core::Result<Vec<(String, String)>> {
    unsafe {
        let shell: IShellDispatch = CoCreateInstance(&Shell, None, CLSCTX_ALL)?;
        let items = shell
            .NameSpace(&VARIANT::from("shell:AppsFolder"))?
            .Items()?;
        let mut out = Vec::new();
        for i in 0..items.Count()? {
            let Ok(item) = items.Item(&VARIANT::from(i)) else {
                continue;
            };
            if let (Ok(name), Ok(id)) = (item.Name(), item.Path()) {
                out.push((name.to_string(), id.to_string()));
            }
        }
        Ok(out)
    }
}

fn merge(mut apps: Vec<Application>, entries: Vec<(String, String)>) -> Vec<Application> {
    let mut seen = HashSet::new();
    apps.retain(|a| seen.insert(a.id.to_lowercase()));
    for (name, id) in entries {
        if name.is_empty()
            || id.is_empty()
            || id.contains(['/', '\\', ':', '\0'])
            || !seen.insert(id.to_lowercase())
        {
            continue;
        }
        apps.push(Application {
            name,
            target: Target::Shell(format!(r"shell:AppsFolder\{id}")),
            id,
        });
    }
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    apps
}

/// Run on a background worker. If AppsFolder is unavailable, keep Start Menu shortcuts.
pub fn applications() -> Vec<Application> {
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let shortcuts = super::catalog()
        .into_iter()
        .map(|app| Application {
            id: shortcut_id(&app.path).unwrap_or_else(|| app.path.to_string_lossy().into_owned()),
            name: app.name,
            target: Target::Shortcut(app.path),
        })
        .collect();
    let entries = shell_apps().unwrap_or_default();
    if initialized {
        unsafe { CoUninitialize() };
    }
    merge(shortcuts, entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_verified_identities_merge() {
        let shortcut = Application {
            name: "Demo".into(),
            target: Target::Shortcut("demo.lnk".into()),
            id: "demo.id".into(),
        };
        assert_eq!(
            merge(vec![shortcut.clone()], vec![]),
            vec![shortcut.clone()]
        );
        let merged = merge(
            vec![shortcut.clone()],
            vec![
                ("Demo".into(), "DEMO.id".into()),
                ("Demo".into(), "Store!App".into()),
                ("Bad".into(), "file:bad".into()),
            ],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0], shortcut);
        assert_eq!(merged[1].icon_path(), r"shell:AppsFolder\Store!App");
    }

    #[test]
    #[ignore = "requires an interactive Windows AppsFolder"]
    fn desktop_catalog() {
        let apps = applications();
        let count = apps
            .iter()
            .filter(|a| matches!(a.target, Target::Shell(_)))
            .count();
        eprintln!("Total {} AppsFolder {}", apps.len(), count);
        assert!(count > 0);
    }
}
