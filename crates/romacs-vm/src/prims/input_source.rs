//! macOS's keyboard input sources, which emacs-plus's inline input-method
//! patch reads and selects from Lisp (`mac-get-current-input-source` and
//! kin, lisp/ui/romacs-macos-ime.el): one request to the display, which
//! asks `HIToolbox` on the main thread, or for the selected source answers
//! from the one the display last told (romacs-display-protocol
//! `input_source`).
use super::{Fault, Leaf, Value};
use romacs_display_protocol::input_source::{InputSourceAnswer, InputSourceRequest, RequestError};

// Ask the display about macOS's keyboard input sources.  REQUEST is one
// of `current' (the selected keyboard input source's ID),
// `ascii-capable-p' (whether it types ASCII), `list' (the enabled
// sources' IDs), `language' (the user's first preferred language, as
// "ja-JP"), `for-language' (the ID of the source macOS gives the language
// ARG), `select' (select the enabled source whose ID is ARG),
// `select-ascii-capable' (select the ASCII-capable keyboard source macOS
// last used) or `select-language' (select the source of the user's first
// preferred language when that starts with ARG, as "ja").  A request
// that takes no ARG ignores it.  `current' and `ascii-capable-p' read the
// source the display last told, as it changes, and wait for nothing.
// Return the answer: a string, a list of strings, or t for a yes and a
// selection that took.  Return nil for a no, and without a display that
// answers, which only macOS's does.
defsubr! { name = "romacs--input-source", gnu = "romacs:display", effect = Global,
fn input_source(cx, request: Value; optional arg: Value) {
    if !cx.is_symbol(request) {
        return Err(Fault::Wrong("symbolp", request));
    }
    let name = cx.symbol_name(request)?;
    let arg = if arg == Value::NIL || !InputSourceRequest::takes_argument(&name) { None } else { Some(cx.string_text(arg)?) };
    let request = InputSourceRequest::from_name(&name, arg.as_deref()).map_err(|error| match error {
        RequestError::UnknownRequest(name) => Fault::Error(format!("No input source request named {name}")),
        RequestError::MissingArgument(name) => Fault::Error(format!("Input source request {name} needs a string")),
    })?;
    let answer = cx.vm_mut().with_window_system_host(|host| host.input_source(request)).flatten();
    Ok(match answer {
        None | Some(InputSourceAnswer::Text(None) | InputSourceAnswer::Flag(false)) => Value::NIL,
        Some(InputSourceAnswer::Flag(true)) => Value::TRUE,
        Some(InputSourceAnswer::Text(Some(text))) => lisp_text(cx, &text),
        Some(InputSourceAnswer::List(ids)) => {
            let ids: Vec<Value> = ids.iter().map(|id| lisp_text(cx, id)).collect();
            ids.into_iter().rev().fold(Value::NIL, |tail, id| cx.cons(id, tail))
        }
    })
}}

/// TEXT as a Lisp string: multibyte unless it is all ASCII, as GNU's
/// `make_string` makes it.
fn lisp_text(cx: &mut Leaf<'_>, text: &str) -> Value {
    cx.make_string(text.as_bytes().to_vec(), !text.is_ascii())
}
