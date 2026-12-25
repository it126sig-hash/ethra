use std::io::{self, Read};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub const FLAG: &str = "--managed";

/// The launcher owns the only writer. EOF also requests a clean exit if it crashes.
pub fn watch_launcher() -> io::Result<Option<Arc<AtomicBool>>> {
    if !std::env::args_os().any(|arg| arg == FLAG) {
        return Ok(None);
    }
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = stopping.clone();
    std::thread::Builder::new()
        .name("bloom-launcher-lifetime".into())
        .spawn(move || {
            let _ = io::stdin().lock().read(&mut [0]);
            signal.store(true, Ordering::Release);
        })?;
    Ok(Some(stopping))
}
