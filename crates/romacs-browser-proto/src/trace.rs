//! Timestamped lines for measuring a page's latency by hand, from both
//! ends: the helper's keys and paints, the display's imports and presents,
//! appended to the file `ROMACS_FRAME_TRACE` names; nothing when it is
//! unset. Each line is "SECONDS TAG", SECONDS by the wall clock, which the
//! two processes share.

use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

/// Append "SECONDS TAG" to the trace.
pub fn note(tag: &str) {
    static TRACE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let trace = TRACE.get_or_init(|| {
        // HOST(std::env::var_os, std::fs::OpenOptions::open, escape): the file the person named to trace into, opened once and only appended to.
        let path = std::env::var_os("ROMACS_FRAME_TRACE")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(Mutex::new)
    });
    let Some(file) = trace else { return };
    // CLOCK: the lines are compared with the other process's, by the wall clock.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    if let Ok(mut file) = file.lock() {
        let _ = file.write_all(format!("{now:.6} {tag}\n").as_bytes());
    }
}
