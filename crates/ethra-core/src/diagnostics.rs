use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 1024 * 1024;
const LOCK_ATTEMPTS: usize = 50;
const LOCK_RETRY_MS: u64 = 2;

/// Appends bounded diagnostic records to the supplied log path.
pub struct DiagnosticsLogger {
    path: PathBuf,
    write_lock: Mutex<()>,
}

impl DiagnosticsLogger {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            write_lock: Mutex::new(()),
        }
    }

    pub fn record(&self, event: &str, detail: &str) {
        let _guard = match self.write_lock.try_lock() {
            Ok(guard) => guard,
            // Keep the log usable if a panic poisoned the lock during a prior write.
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let mut acquired = None;
                for _ in 0..LOCK_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_millis(LOCK_RETRY_MS));
                    match self.write_lock.try_lock() {
                        Ok(guard) => {
                            acquired = Some(guard);
                            break;
                        }
                        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                            acquired = Some(poisoned.into_inner());
                            break;
                        }
                        Err(std::sync::TryLockError::WouldBlock) => {}
                    }
                }
                let Some(guard) = acquired else {
                    return;
                };
                guard
            }
        };

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let detail: String = detail
            .chars()
            .take(500)
            .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
            .collect();
        let line = format!(
            "{}.{:03} pid={} {} {}\n",
            now.as_secs(),
            now.subsec_millis(),
            std::process::id(),
            event,
            detail
        );
        let _ = append_line(&self.path, &line);
    }
}

fn append_line(path: &Path, line: &str) -> io::Result<()> {
    if fs::metadata(path)
        .map(|metadata| metadata.len() + line.len() as u64 > MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let previous = path.with_extension("log.old");
        let _ = fs::remove_file(&previous);
        fs::rename(path, previous)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{append_line, DiagnosticsLogger, MAX_LOG_BYTES};
    use std::path::PathBuf;

    fn temp_log_path() -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "bloom-log-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("diagnostics.log")
    }

    #[test]
    fn log_rotates_before_exceeding_limit() {
        let path = temp_log_path();
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        append_line(&path, "new event\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new event\n");
        assert_eq!(
            std::fs::metadata(path.with_extension("log.old"))
                .unwrap()
                .len(),
            MAX_LOG_BYTES
        );
        remove_temp_log(&path);
    }

    #[test]
    fn record_sanitizes_newlines_and_truncates_detail() {
        let path = temp_log_path();
        let logger = DiagnosticsLogger::new(&path);
        let detail = format!("A\r\nB{}", "x".repeat(600));
        logger.record("event", &detail);

        let line = std::fs::read_to_string(&path).unwrap();
        assert_eq!(line.lines().count(), 1);
        assert!(line.ends_with(&format!("event A  B{}\n", "x".repeat(496))));
        remove_temp_log(&path);
    }

    #[test]
    fn contended_record_lock_wait_is_bounded_and_drops_the_line() {
        let path = temp_log_path();
        let logger = DiagnosticsLogger::new(&path);
        let _guard = logger.write_lock.lock().unwrap();
        logger.record("event", "detail");
        assert!(!path.exists());
        remove_temp_log(&path);
    }

    fn remove_temp_log(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("log.old"));
        let _ = std::fs::remove_dir(path.parent().unwrap());
    }
}
