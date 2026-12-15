//! A timeline of one hand over, for measuring. Off unless the environment names a file in
//! `CONFLUO_HAND_TIMELINE`; then every mark is one line: microseconds since 1970 and a label.
//! It writes no names, no addresses and nothing a stranger sent.

use std::io::Write;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn sink() -> Option<&'static std::sync::Mutex<std::fs::File>> {
    static SINK: OnceLock<Option<std::sync::Mutex<std::fs::File>>> = OnceLock::new();
    SINK.get_or_init(|| {
        let path = std::env::var_os("CONFLUO_HAND_TIMELINE")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(std::sync::Mutex::new)
    })
    .as_ref()
}

/// Whether marks are being kept (so that callers can skip building a label).
pub fn on() -> bool {
    sink().is_some()
}

/// Writes one line of the timeline, if there is one.
pub fn mark(label: &str) {
    let Some(f) = sink() else { return };
    let us = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros());
    if let Ok(mut f) = f.lock() {
        let _ = writeln!(f, "{us} {label}");
    }
}
