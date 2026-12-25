//! About panel. Only the verified release is retained across the confirmation.
use crate::{updates, SettingsWindow};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};

pub(super) fn bind(window: &SettingsWindow, managed: bool) {
    window.set_app_version(env!("CARGO_PKG_VERSION").into());
    if let Err(reason) = ethra_updater::Channel::configured() {
        window.set_update_status(reason.into());
        return;
    }
    let pending = Arc::new(Mutex::new(None::<ethra_updater::Release>));
    window.set_update_enabled(true);
    let weak = window.as_weak();
    window.on_update_requested(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if !window.get_update_enabled() {
            return;
        }
        window.set_update_enabled(false);
        let release = pending.lock().unwrap().take();
        if let Some(reviewed) = &release {
            let answer = MessageDialog::new()
                .set_title("Update Ethra")
                .set_description(format!(
                    "Install Ethra {} and quit? Reopen from Start after installation.",
                    reviewed.metadata().version
                ))
                .set_buttons(MessageButtons::OkCancel)
                .show();
            if answer != MessageDialogResult::Ok {
                *pending.lock().unwrap() = release;
                window.set_update_enabled(true);
                return;
            }
        }
        window.set_update_version("".into());
        window.set_update_status(
            if release.is_some() {
                "Downloading and verifying installer…"
            } else {
                "Checking for updates…"
            }
            .into(),
        );
        let weak = weak.clone();
        let pending = pending.clone();
        let job = std::thread::Builder::new()
            .name("ethra-settings-update".into())
            .spawn(move || {
                let installing = release.is_some();
                let result = match release {
                    Some(release) => updates::install(release).map(|_| None),
                    None => updates::check(),
                };
                let _ = weak.upgrade_in_event_loop(move |window| {
                    let status = match result {
                        Ok(Some(release)) => {
                            let version = release.metadata().version.clone();
                            if managed {
                                window.set_update_version(version.clone().into());
                                *pending.lock().unwrap() = Some(release);
                                format!("Ethra {version} is available.")
                            } else {
                                format!("Ethra {version} available. Install via tray Settings.")
                            }
                        }
                        Ok(None) if installing => {
                            window.set_update_status("Verified. Closing Ethra to install…".into());
                            return;
                        }
                        Ok(None) => "Ethra is up to date.".into(),
                        Err(error) => format!("Update failed: {error}"),
                    };
                    window.set_update_status(status.into());
                    window.set_update_enabled(true);
                });
            });
        if let Err(error) = job {
            window.set_update_status(format!("Could not start update worker: {error}").into());
            window.set_update_enabled(true);
        }
    });
}
