//! GNU editfns.c subst-char-in-region: modify_text's bracket from the
//! first character to change to END, then the rewrite after its hooks,
//! rescanned as GNU restarts, and one after-change over what changed.
use super::*;
use super::insdel::fixnum;

// Registers between the steps:
//   [START, END, FROMCHAR, TOCHAR, NOUNDO, POS, STOP, INHIBITED]
// POS..STOP is the region modify_text prepared, as positions before its
// hooks; the overlay hooks are those `romacs--before-change' returns.
defsubr! { name = "subst-char-in-region", gnu = "editfns.c:2294", effect = Global,
fn subst_char_in_region(cx, start: Value, end: Value, fromchar: Value, tochar: Value; optional noundo: Value) -> Step {
    // Quittable before the change starts, as the rescan after the hooks is.
    let (hits, stop) = cx.quittable(|cx| cx.subst_char_hits(start, end, fromchar, tochar))?;
    let Some(&pos) = hits.first() else { return Ok(Step::Done(Value::NIL)) };
    let prepared = cx.prepare_change(pos, stop)?;
    if (prepared.before || cx.after_change_runs(false, false)?) && super::insdel::half_missing(cx)? {
        return super::insdel::install_half(cx, restart, vec![start, end, fromchar, tochar, noundo]);
    }
    let saved = vec![start, end, fromchar, tochar, noundo, fixnum(pos), fixnum(stop), Value::from_bool(prepared.inhibited)];
    if !prepared.before { return substitute(cx, Value::NIL, &saved); }
    let buffer = cx.current_buffer()?;
    let hooks = prepared.modification_hooks.iter().rev().fold(Value::NIL, |tail, &h| cx.cons(h, tail));
    // NOUNDO turns undo off around the change: no undo-auto call.
    let undoable = Value::from_bool(prepared.undoable && noundo == Value::NIL);
    let args = vec![buffer, fixnum(pos), fixnum(stop), hooks, undoable];
    Ok(Step::Call { f: cx.intern("romacs--before-change"), args, then: substitute, saved })
}}

fn restart(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    subst_char_in_region(cx, saved[0], saved[1], saved[2], saved[3], saved[4])
}

fn substitute(cx: &mut Leaf<'_>, before: Value, saved: &[Value]) -> Next {
    let overlays = super::insdel::found_overlays(cx, before);
    let noundo = saved[4] != Value::NIL;
    let (pos, stop) = (saved[5].integer_value().expect("pos"), saved[6].integer_value().expect("stop"));
    // Rescanned, as GNU restarts, before the change is counted: a quit in
    // the scan leaves the buffer, and `deactivate-mark', as they were.
    let (hits, _) = cx.quittable(|cx| cx.subst_char_hits(saved[0], saved[1], saved[2], saved[3]))?;
    cx.change_deactivates_mark(saved[7] != Value::NIL)?;
    cx.modify_text_tail(pos, stop, noundo)?;
    let (Some(&changed), Some(&last)) = (hits.first(), hits.last()) else { return Ok(Step::Done(Value::NIL)) };
    cx.subst_char_write(&hits, saved[3], noundo)?;
    let last = last + 1;
    if !cx.after_change_runs(overlays != Value::NIL, false)? { return Ok(Step::Done(Value::NIL)); }
    let buffer = cx.current_buffer()?;
    let args = vec![buffer, fixnum(changed), fixnum(last), fixnum(last - changed), Value::NIL, Value::NIL, overlays];
    Ok(Step::Call { f: cx.intern("romacs--after-change"), args, then: substituted, saved: vec![] })
}

fn substituted(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(Step::Done(Value::NIL))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quit in the rescan after the hooks, where a press can land, leaves
    /// the buffer and `deactivate-mark` as they were.
    #[test]
    fn a_quit_in_the_rescan_keeps_the_mark() {
        let mut vm = crate::Vm::new();
        vm.install_lisp_prelude().unwrap();
        let signal = std::sync::Arc::new(crate::quit::QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        let end = vm.eval_source_raw("(progn (insert (make-string 50000 ?a)) (set-buffer-modified-p nil) (setq buffer-undo-list t deactivate-mark nil) (point-max))").unwrap();
        let character = |c: char| Value::integer(c as i64).unwrap();
        let saved = [fixnum(1), end, character('a'), character('b'), Value::NIL, fixnum(1), end, Value::NIL];
        assert!(signal.interrupt(), "a busy evaluator takes the press");
        assert!(substitute(&mut Leaf::new(&mut vm), Value::NIL, &saved).is_err(), "no quit in the rescan");
        vm.mutator.propagated_escape = None;
        vm.mutator.quit_unwinding = false;
        let state = vm.eval_source_raw("(and (string= (buffer-string) (make-string 50000 ?a)) (not deactivate-mark) (not (buffer-modified-p)))");
        assert_eq!(state.unwrap(), Value::TRUE);
    }
}
