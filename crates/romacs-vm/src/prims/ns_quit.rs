//! The platform's request to quit, which GNU's NS port hands Lisp as the
//! event `ns-power-off` (src/nsterm.m): Lisp's answer when it stays.
#![expect(clippy::unnecessary_wraps, reason = "a leaf primitive's body returns Out; telling the display cannot fail")]
use super::Value;

// Tell the display that the platform's request to quit, which Lisp got as
// `ns-power-off', ended without ending the session: on macOS the request
// is refused, so a logout waiting on Romacs stops.  Return t when the
// display, which asks Lisp whether to quit, took it, nil otherwise or
// without a display.
defsubr! { name = "romacs--decline-quit", gnu = "romacs:display", effect = Global,
fn decline_quit(cx) {
    let taken = cx.vm_mut().with_window_system_host(crate::display_host::DisplayHost::decline_quit).unwrap_or(false);
    Ok(if taken { Value::TRUE } else { Value::NIL })
}}
