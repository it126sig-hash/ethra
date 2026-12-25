//! Invoked off the UI thread from the launcher and managed Settings.
use ethra_core::{settings::load_default_raw_settings, updater::*};
use ethra_updater::{Channel, Release};
use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn opted_in() -> bool {
    load_default_raw_settings()
        .ok()
        .and_then(|s| s.get("bloom-auto-update").cloned())
        .as_deref()
        == Some("true")
}

fn directory() -> Result<PathBuf, String> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA")?)
        .join("Ethra")
        .join("updates");
    fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn due(state: &PersistedUpdateState, time: i64) -> bool {
    !state_is_current(state, VERSION)
        || state.last_check <= 0
        || time.saturating_sub(state.last_check) >= CHECK_INTERVAL_SECS
}

fn save(path: &Path, state: &PersistedUpdateState) -> Result<(), String> {
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut temp, state).map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn remove_stale(dir: &Path) {
    if let Ok(entries) = dir.read_dir() {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("ethra-stage-")
                && name.ends_with(".exe")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

pub(super) fn start_automatic() {
    let Ok(channel) = Channel::configured() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("ethra-update".into())
        .spawn(move || {
            if let Err(error) = run(channel, None, std::process::id()) {
                eprintln!("Automatic update: {error}");
            }
        });
}

// Settings supplies the release the user actually reviewed. Re-check it on install.
pub(super) fn check() -> Result<Option<Release>, String> {
    Channel::configured()?.check(VERSION)
}

pub(super) fn install(release: Release) -> Result<(), String> {
    let launcher = std::env::var("ETHRA_LAUNCHER_PID")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|pid| *pid != 0)
        .ok_or("Open Settings through the Ethra launcher to install updates.")?;
    run(Channel::configured()?, Some(release), launcher)
}

fn run(channel: Channel, requested: Option<Release>, launcher: u32) -> Result<(), String> {
    let dir = directory()?;
    let _lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(dir.join("update.lock"))
        .map_err(|_| "An Ethra update is already running or the directory is unavailable.")?;
    remove_stale(&dir);
    let path = dir.join("state.json");
    let mut state: PersistedUpdateState = fs::read(&path)
        .ok()
        .and_then(|v| serde_json::from_slice(&v).ok())
        .unwrap_or_default();
    let automatic = requested.is_none();
    if automatic && (!opted_in() || !due(&state, now())) {
        return Ok(());
    }
    let latest = channel.check(VERSION)?;
    state.app_version = VERSION.into();
    state.last_check = now();
    state.version = latest
        .as_ref()
        .map(|r| r.metadata().version.clone())
        .unwrap_or_default();
    state.date = latest
        .as_ref()
        .map(|r| r.metadata().date.clone())
        .unwrap_or_default();
    if let Some(reviewed) = requested {
        if reviewed.metadata().version != state.version
            || latest
                .as_ref()
                .is_none_or(|r| r.metadata().sha256 != reviewed.metadata().sha256)
        {
            return Err("The release changed. Check for updates again.".into());
        }
    }
    save(&path, &state)?;
    let Some(release) = latest else { return Ok(()) };
    if automatic
        && (!release_is_old_enough(&result_from_state(&state), now())
            || install_attempted_recently(&state, &state.version, now()))
    {
        return Ok(());
    }
    let mut temp = tempfile::Builder::new()
        .prefix("ethra-stage-")
        .suffix(".exe")
        .tempfile_in(&dir)
        .map_err(|e| e.to_string())?;
    channel.download(&release, temp.as_file_mut())?;
    let staged = temp.into_temp_path();
    // Re-verify after opening without FILE_SHARE_WRITE or FILE_SHARE_DELETE.
    // Keep this handle until Windows has mapped the image in CreateProcess.
    let locked = File::options()
        .read(true)
        .share_mode(1)
        .open(&staged)
        .map_err(|e| e.to_string())?;
    release.verify(&locked)?;
    if automatic && !opted_in() {
        return Ok(());
    }
    state.attempted_version = state.version.clone();
    state.attempted_at = now();
    save(&path, &state)?;
    let mut command = Command::new(&staged);
    command.arg("/S").arg(format!("/ETHRAWAIT={launcher}"));
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    if let Err(error) = super::launcher::request_quit() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error.to_string());
    }
    // Windows may keep the image locked until NSIS exits. Next startup sweeps it.
    drop(locked);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_once_per_day_unless_version_changed() {
        let mut state = PersistedUpdateState {
            last_check: 100,
            app_version: VERSION.into(),
            ..Default::default()
        };
        assert!(!due(&state, 100 + CHECK_INTERVAL_SECS - 1));
        assert!(due(&state, 100 + CHECK_INTERVAL_SECS));
        state.app_version = "old".into();
        assert!(due(&state, 101));
    }
    #[test]
    fn cleanup_leaves_unrelated_files_and_directories() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("ethra-stage-test.exe"), b"test").unwrap();
        fs::write(dir.join("other.exe"), b"test").unwrap();
        fs::create_dir(dir.join("ethra-stage-test2.exe")).unwrap();
        remove_stale(dir);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }
}
