//! GNU `eval' (eval.c Feval) for Lisp callers: the datum's request runs as
//! a call of the caller's engine, not a nested one, so a wait under it
//! parks its turn (`park.rs`). Its entry is released after the call on
//! every exit. Rust callers evaluate in place (`Vm::eval_primitive`).
//! Compiling the datum runs Lisp (expanders, a macro's autoload, which
//! loads): a run nested in the caller's engine, as any leaf's Lisp is
//! (`Vm::leaf_lisp`), its registers set aside.
use super::*;
use crate::eval_form::Evaluation;

defsubr! { name = "eval", gnu = "eval.c:2398", effect = Global,
fn eval(cx, form: Value; optional lexical: Value) -> Step {
    evaluate(cx, form, lexical, None)
}}

// Evaluate FORM lexically. For an independent loop call DISPATCH with a
// complete frozen worker job instead. Only private work can repeat.
defsubr! { name = "romacs--eval-computation", gnu = "romacs:turns", effect = Global,
fn eval_computation(cx, form: Value, dispatch: Value) -> Step {
    evaluate(cx, form, Value::TRUE, Some(dispatch))
}}

fn evaluate(cx: &mut Leaf<'_>, form: Value, lexical: Value, dispatch: Option<Value>) -> Next {
    // REENTRY(leaf_lisp, held): the calling engine runs unsuspended, so no run nested in this one may collect (`Vm::may_collect`); FORM and LEXICAL are not used after
    // REENTRY(eval_prepare, held): as `leaf_lisp`'s: only the entry and captures it returns are used after
    let prepared = cx.vm_mut().leaf_lisp(|vm| vm.eval_prepare(&[form, lexical]));
    let (entry, captures) = match prepared {
        Ok(Evaluation::Value(value)) => return Ok(Step::Done(value)),
        Ok(Evaluation::Request(entry, captures)) => (entry, captures),
        Err(_) if cx.vm_mut().mutator.propagated_escape.is_some() => return Err(Fault::Escape),
        Err(text) => return Err(Fault::Error(text)),
    };
    // eval_sub's maybe_quit: a quit already due ends it before the form runs.
    if cx.vm_mut().poll_quit().is_err() {
        cx.vm_mut().request_code.released.push(entry);
        return Err(Fault::Escape);
    }
    let id = Value::integer(entry as i64).expect("a request entry");
    let saved = if let Some(f) = dispatch && captures.is_empty()
        && cx.vm_mut().mutator_rest.computation.is_none() && cx.vm_mut().independent_loop(entry)
    {
        // The extra register requests a trial once the engine admits this activation.
        cx.step_vec(&[id, f])
    } else {
        cx.step_vec(&[id])
    };
    let f = cx.vm_mut().request_closure(entry, captures);
    Ok(Step::Protected { f, args: Vec::new(), protect: &REQUEST, saved })
}

/// The request's call: its entry released on every exit, an escape going on.
const REQUEST: Protect = Protect { guard: Guard::NONE, then: returned, caught: returned, thrown: returned, unwound: Some(unwound), frame: crate::step_call::CallFrame::Eval };

fn release(cx: &mut Leaf<'_>, saved: &[Value]) -> Option<usize> {
    let entry = saved[0].integer_value().and_then(|entry| usize::try_from(entry).ok()).expect("a request entry");
    cx.vm_mut().request_code.released.push(entry);
    if saved.len() == 2 && cx.vm_mut().mutator_rest.computation.take() == Some((entry, 0)) {
        return Some(entry);
    }
    None
}

fn returned(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    if let Some(entry) = release(cx, saved) {
        let job = cx.vm_mut().computation_job(entry).map_err(Fault::Error)?;
        return Ok(Step::Call { f: saved[1], args: vec![job], then: |_, v, _| Ok(Step::Done(v)), saved: Vec::new() });
    }
    Ok(Step::Done(value))
}

fn unwound(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    release(cx, saved);
    Ok(Step::Done(Value::NIL))
}
