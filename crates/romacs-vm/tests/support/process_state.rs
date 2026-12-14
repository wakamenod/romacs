//! A process's state as worker tests read it: /proc on Linux, the
//! kernel's record of it (`host::process_record`) on macOS.

/// PID's state letter (R, S, Z, T, ...), or None once no process has it.
#[cfg(target_os = "linux")]
pub fn state(pid: i64) -> Option<u8> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?.1.bytes().next()
}

/// PID's state letter (R, S, Z, T, ...), or None once no process has it.
#[cfg(target_os = "macos")]
pub fn state(pid: i64) -> Option<u8> {
    let record = romacs_vm::host::process_record(i32::try_from(pid).ok()?)?;
    Some(record.state.first().copied().unwrap_or(b'?'))
}
