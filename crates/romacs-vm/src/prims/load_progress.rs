//! The loads under way, for a caller that reports where an error came
//! from (lisp/session/romacs-init-load.el, the user's init).
use super::*;

// Each load under way, in entry order across turns: (FILE LINE ORDINAL BYTE), the
// top-level form of FILE being evaluated now, its line, its ordinal among
// the file's forms and its byte.  Includes parked turns and compiled
// units.  Restoring a world runs no file forms.
defsubr! { name = "romacs--loads-in-progress", gnu = "romacs:load", effect = Reads,
fn loads_in_progress(cx) { cx.loads_in_progress() }}
