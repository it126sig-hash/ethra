//! The selected target always refers to a displayed row, never raw input.
use super::{AltTabRow, AltTabUiState, AltTabWindowInfo, OverlayWindow};
use ethra_core::search::{score, UsageHistory};
use ethra_win32::search::{self, index::IndexedItem, Application, Setting};
use slint::{ModelRc, VecModel};
use std::{cmp::Reverse, collections::HashMap, path::PathBuf, rc::Rc};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Window(isize),
    App(Application),
    Settings(Setting),
    File(IndexedItem),
}

impl Target {
    fn icon(&self) -> Option<PathBuf> {
        match self {
            Self::App(app) if !app.icon_path().is_empty() => Some(app.icon_path().into()),

            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Launcher {
    pub apps: Vec<Application>,
    pub history: UsageHistory,
    pub files: Vec<IndexedItem>,
    pub results: Vec<Target>,
    pub selected: Option<Target>,
    pub icons: HashMap<PathBuf, Option<slint::Image>>,
    pub revision: u64,
    pub loading_apps: bool,
    pub loading_files: bool,
}

impl Launcher {
    pub fn confirmed(&self, clicked: Option<usize>, selected: usize) -> Option<Target> {
        let target = self.results.get(clicked.unwrap_or(selected))?;
        // While the app catalog is cold, a file may only be first temporarily.
        if clicked.is_none()
            && self.selected.is_none()
            && self.loading_apps
            && matches!(target, Target::File(_))
        {
            return None;
        }
        Some(target.clone())
    }

    pub fn select(&mut self, index: usize) {
        self.selected = self.results.get(index).cloned();
    }

    pub fn edit(&mut self) {
        self.revision += 1;
        self.selected = None;
        self.files.clear();
    }

    fn rerank(&mut self, query: &str, windows: &[AltTabWindowInfo]) -> usize {
        self.results = matches(query, windows, self);
        let selected = self
            .selected
            .as_ref()
            .and_then(|item| self.results.iter().position(|t| t == item));
        if selected.is_none() {
            self.selected = None;
        }
        selected.unwrap_or(0)
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum TieBreak {
    Window,
    App(Reverse<(u32, u64)>),
    Settings,
    File,
}

fn matches(query: &str, windows: &[AltTabWindowInfo], search: &Launcher) -> Vec<Target> {
    if query.trim().is_empty() {
        return windows.iter().map(|w| Target::Window(w.hwnd)).collect();
    }
    let mut results = Vec::new();
    for window in windows {
        if let Some(rank) = score(query, &window.app_name)
            .into_iter()
            .chain(score(query, &window.title))
            .min()
        {
            results.push((rank, TieBreak::Window, Target::Window(window.hwnd)));
        }
    }
    for app in &search.apps {
        if let Some(rank) = score(query, &app.name) {
            results.push((
                rank,
                TieBreak::App(Reverse(search.history.rank(app.id()))),
                Target::App(app.clone()),
            ));
        }
    }
    for page in search::settings() {
        if let Some(rank) = std::iter::once(page.name)
            .chain(page.aliases.split(','))
            .filter_map(|alias| score(query, alias.trim()))
            .min()
        {
            results.push((rank, TieBreak::Settings, Target::Settings(*page)));
        }
    }
    for item in &search.files {
        let name = item.path.file_name().unwrap_or_default().to_string_lossy();
        let rank = score(query, &name).unwrap_or(7);
        results.push((rank, TieBreak::File, Target::File(item.clone())));
    }
    results.sort_by(|(rank, kind, _), (other, next, _)| rank.cmp(other).then(kind.cmp(next)));
    results.into_iter().map(|(_, _, target)| target).collect()
}

pub(super) fn filter(ui: &OverlayWindow, st: &mut AltTabUiState, query: &str) {
    let Some(launcher) = st.launcher.as_mut() else {
        return;
    };
    st.selected_index = launcher.rerank(query, &st.all_windows);
    ui.set_alttab_empty_message(
        if !query.trim().is_empty() && (launcher.loading_apps || launcher.loading_files) {
            "Searching…"
        } else {
            "No matching results"
        }
        .into(),
    );
    if let Some(loader) = &st.loader {
        let paths = launcher
            .results
            .iter()
            .filter_map(Target::icon)
            .filter(|path| !launcher.icons.contains_key(path))
            .take(32)
            .collect();
        loader.request_icons(st.generation, paths);
    }
    render(ui, st);
    ui.set_alttab_selected_index(st.selected_index as i32);
}

pub(super) fn render(ui: &OverlayWindow, st: &AltTabUiState) {
    let Some(launcher) = st.launcher.as_ref() else {
        return;
    };
    let rows: Vec<_> = launcher
        .results
        .iter()
        .map(|target| {
            let (name, subtitle): (String, String) = match target {
                Target::Window(hwnd) => {
                    let mut row = st.rows[hwnd].clone();
                    row.app_name = format!("Window · {}", row.app_name).into();
                    return row;
                }
                Target::App(app) => (app.name.clone(), "Application".into()),
                Target::Settings(page) => (page.name.to_string(), "Windows Settings".into()),
                Target::File(item) => {
                    let kind = if item.is_dir { "Folder" } else { "File" };
                    let parent = item.path.parent().unwrap_or(&item.path).display();
                    (
                        item.path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        format!("{kind} · {parent}"),
                    )
                }
            };
            let icon = target
                .icon()
                .and_then(|p| launcher.icons.get(&p).cloned().flatten());
            AltTabRow {
                title: name.as_str().into(),
                app_name: subtitle.into(),
                initial: match target {
                    Target::Settings(_) => "\u{1F527}".into(),
                    Target::File(item) if item.is_dir => "\u{1F4C1}".into(),
                    Target::File(_) => "\u{1F4C4}".into(),
                    _ => name
                        .chars()
                        .take(1)
                        .collect::<String>()
                        .to_uppercase()
                        .into(),
                },
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                count: 1,
            }
        })
        .collect();
    ui.set_alttab_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
}

pub(super) fn active_display(hwnd: isize) -> Option<String> {
    if hwnd == 0 {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    unsafe {
        let monitor = MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
    }
    let len = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    Some(String::from_utf16_lossy(&info.szDevice[..len]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_equal_quality_windows_precede_frequent_then_unused_apps() {
        let mut history = UsageHistory::default();
        history.record("editor");
        let used = TieBreak::App(Reverse(history.rank("editor")));
        let unused = TieBreak::App(Reverse(history.rank("terminal")));
        assert!(TieBreak::Window < used);
        assert!(used < unused);
    }

    #[test]
    fn cold_catalog_requires_explicit_file_choice() {
        let file = Target::File(IndexedItem {
            path: "demo.exe".into(),
            is_dir: false,
        });
        let mut search = Launcher {
            loading_apps: true,
            results: vec![file.clone()],
            ..Default::default()
        };
        assert!(search.confirmed(None, 0).is_none());
        assert_eq!(search.confirmed(Some(0), 0), Some(file.clone()));
        search.select(0);
        assert_eq!(search.confirmed(None, 0), Some(file));
    }

    #[test]
    fn explicit_selection_survives_late_higher_ranked_matches_until_edit() {
        let mut search = Launcher::default();
        let windows = [AltTabWindowInfo {
            hwnd: 7,
            title: "Latest project012".into(),
            app_name: "Editor".into(),
            path: String::new(),
            count: 1,
        }];
        assert_eq!(matches(" ", &windows, &search), vec![Target::Window(7)]);
        search.rerank("project012", &windows);
        search.select(0);
        search.files.push(IndexedItem {
            path: "project012".into(),
            is_dir: true,
        });
        let selected = search.rerank("project012", &windows);
        assert_eq!(selected, 1);
        assert_eq!(search.results[selected], Target::Window(7));
        search.edit();
        assert!(search.selected.is_none() && search.files.is_empty());
    }

    #[test]
    fn indonesian_alias_resolves_to_registered_page() {
        let hits = matches("layar", &[], &Launcher::default());
        assert!(matches!(hits.first(), Some(Target::Settings(page)) if page.name=="Display"));
    }

    #[test]
    fn window_beats_equal_index_hit() {
        let mut search = Launcher::default();
        search.files.push(IndexedItem {
            path: "Project012".into(),
            is_dir: true,
        });
        let windows = [AltTabWindowInfo {
            hwnd: 3,
            title: "Project012".into(),
            app_name: "Editor".into(),
            path: String::new(),
            count: 1,
        }];
        assert_eq!(
            matches("project012", &windows, &search)[0],
            Target::Window(3)
        );
    }
}
