//! Search providers are independent of the Alt+Tab worker and the UI thread.
use super::{launcher, OverlayWindow, UI_STATE};
use ethra_core::search::UsageHistory;
use ethra_win32::search::{self, index, Application};
use slint::Weak;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Providers {
    apps: Option<Sender<u64>>,
    history: Option<Sender<String>>,
    writer: Option<std::thread::JoinHandle<()>>,
    files: Option<Sender<(u64, u64, String)>>,
}

impl Providers {
    pub fn start(weak: Weak<OverlayWindow>) -> Self {
        let (tx, rx) = mpsc::channel::<String>();
        let writer = std::thread::Builder::new()
            .name("ethra-search-history".into())
            .spawn(move || {
                let mut history = UsageHistory::load();
                for id in rx {
                    history.record(&id);
                    if let Err(err) = history.save() {
                        eprintln!("Saving search usage: {err}");
                    }
                }
            })
            .ok();
        let (sender, requests) = mpsc::channel::<u64>();
        let ui = weak.clone();
        let apps = std::thread::Builder::new()
            .name("ethra-search-apps".into())
            .spawn(move || {
                // Shell enumeration is expensive. Warm it once, refresh on demand.
                let mut cache = search::applications();
                let mut stamp = std::time::Instant::now();
                while let Ok(mut generation) = requests.recv() {
                    for newer in requests.try_iter() {
                        generation = newer;
                    }
                    publish(
                        &ui,
                        generation,
                        Response::Apps(cache.clone(), UsageHistory::load()),
                    );
                    if stamp.elapsed() >= Duration::from_secs(60) {
                        cache = search::applications();
                        stamp = std::time::Instant::now();
                        publish(
                            &ui,
                            generation,
                            Response::Apps(cache.clone(), UsageHistory::load()),
                        );
                    }
                }
            })
            .ok()
            .map(|_| sender);
        let (sender, rx) = mpsc::channel::<(u64, u64, String)>();
        let files = std::thread::Builder::new()
            .name("ethra-search-index".into())
            .spawn(move || {
                while let Ok(mut next) = rx.recv() {
                    // Coalesce edits, including edits received during a slow provider call.
                    loop {
                        match rx.recv_timeout(Duration::from_millis(160)) {
                            Ok(newer) => next = newer,
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    let (generation, revision, query) = next;
                    if query.chars().count() >= 2 {
                        publish(
                            &weak,
                            generation,
                            Response::Files(revision, index::query(&query)),
                        );
                    }
                }
            })
            .ok()
            .map(|_| sender);
        Self {
            apps,
            files,
            writer,
            history: Some(tx),
        }
    }

    pub fn shutdown(&mut self) {
        // Slow shell providers are disposable. Only wait for pending local history writes.
        self.apps.take();
        self.files.take();
        self.history.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }

    pub fn catalog(&self, generation: u64) -> bool {
        self.apps
            .as_ref()
            .is_some_and(|tx| tx.send(generation).is_ok())
    }

    pub fn record(&self, id: String) {
        if let Some(tx) = &self.history {
            let _ = tx.send(id);
        }
    }

    pub fn query(&self, generation: u64, revision: u64, query: &str) -> bool {
        let query = query.trim();
        self.files
            .as_ref()
            .is_some_and(|tx| tx.send((generation, revision, query.to_owned())).is_ok())
            && query.chars().count() >= 2
    }
}

enum Response {
    Apps(Vec<Application>, UsageHistory),
    Files(u64, Vec<index::IndexedItem>),
}

fn publish(weak: &Weak<OverlayWindow>, generation: u64, response: Response) {
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(state) = UI_STATE.with(|cell| cell.borrow().clone()) else {
            return;
        };
        {
            let mut st = state.borrow_mut();
            let current = st.generation;
            let Some(search) = &mut st.launcher else {
                return;
            };
            if !response.accepts(current, generation, search.revision) {
                return;
            }
            match response {
                Response::Apps(apps, history) => {
                    search.apps = apps;
                    search.history = history;
                    search.loading_apps = false;
                }
                Response::Files(_, files) => {
                    search.files = files;
                    search.loading_files = false;
                }
            }
            if st.loading {
                return;
            }
            launcher::filter(&ui, &mut st, ui.get_alttab_search_query().as_str());
        }
    });
}

impl Response {
    fn accepts(&self, current: u64, generation: u64, revision: u64) -> bool {
        generation == current && !matches!(self, Self::Files(value, _) if *value != revision)
    }
}

#[cfg(test)]
#[test]
fn rejects_results_after_reopen_or_edit_even_if_text_repeats() {
    let result = Response::Files(2, vec![]);
    assert!(result.accepts(1, 1, 2));
    assert!(!result.accepts(1, 1, 4));
    assert!(!result.accepts(3, 1, 2));
}
