//! Top-level requests on the calling engine.
use super::{
    Continue, Engine, EngineKey, Gc, K_F, K_PRIM, K_RES, K_SAVED, K_SAVED_N,
    Mx, Orch, Pc, Primitive, Result, RootFrame, Value, Vm, depth_room, fail,
    k_count, loader_error, over_vm, prim, release_requests, take_step,
};
use romacs_core::ClaimKey;
use crate::loader::forms::Admission;

/// Keep the request on the turn's engine. The read and expansion between
/// requests are lends because a macro can itself load and collect.
pub(in crate::threaded) fn start_load<'x, 'b>(m: &mut Orch<'_, 'b, '_>, gc: Gc<'_, 'b>, pc: Pc<'x>, p: Primitive, start: usize, argc: usize) -> Continue<'x> {
    let e = m.raw(&EngineKey);
    if !pc.is_k(1) && !depth_room(e) { return Continue::Stop; }
    if p == Primitive::Require && argc > 0
        && let Some(slot) = e.vm.feature_slot(e.vm.mutator.stack[start]) {
        match e.vm.wait_for_feature(slot) {
            Ok(false) => {}
            Ok(true) => {
                let target = Value::reference(p as usize, 6);
                let step = crate::turn_claims::park_for_load(ClaimKey::Feature(slot), e.vm.mutator.stack[start..start + argc].to_vec());
                return take_step(e, pc, target, Ok(step));
            }
            Err(fault) => {
                let signal = e.vm.fault(fault);
                return take_step(e, pc, Value::reference(p as usize, 6), Err(Some(signal)));
            }
        }
    }
    load_step(e, gc, pc, p, start, argc, None)
}

#[inline(never)]
pub(in crate::threaded) fn resume_load<'b>(mut m: Orch<'_, 'b, '_>, gc: Gc<'_, 'b>, unwinding: Option<bool>) -> Continue<'static> {
    let e = m.raw(&EngineKey);
    let pc = Pc::k_resume(e);
    e.set_reg(K_F, Value::NIL);
    let start = e.frame_base() + K_SAVED;
    let argc = k_count(e.reg(K_SAVED_N));
    let Some(p) = prim::legacy(e.reg(K_PRIM)) else {
        fail(e, "invalid loader continuation");
        return Continue::Stop;
    };
    if unwinding.is_some() {
        return load_step(e, gc, pc, p, start, argc, unwinding);
    }
    let argc = argc - 1;
    let marker = e.reg(K_SAVED + argc);
    if marker == Value::NIL { return start_load(&mut m, gc, pc, p, start, argc); }
    let file = k_count(marker);
    if p == Primitive::AutoloadDoLoad && argc >= 2 {
        let name = e.vm.mutator.stack[start + 1];
        if name.tag_is(7) {
            match e.vm.autoload_indirect(name) {
                Ok(current) => e.vm.mutator.stack[start] = current,
                Err(error) => {
                    crate::loader::forms::release_file(e.vm, file);
                    loader_error(e, p, start, argc, error);
                    return Continue::Stop;
                }
            }
        }
    }
    let next = start_load(&mut m, gc, pc, p, start, argc);
    crate::loader::forms::release_file(m.raw(&EngineKey).vm, file);
    next
}

fn load_step<'x>(e: &mut Engine<'_>, mut gc: Gc<'_, '_>, pc: Pc<'x>, p: Primitive, start: usize, argc: usize, resume: Option<bool>) -> Continue<'x> {
    let inputs = e.vm.mutator.stack[start..start + argc].to_vec();
    let frame = e.vm.root_frame(&inputs);
    let value = if resume == Some(false) { e.reg(K_RES) } else { Value::NIL };
    let out = e.vm.root_frame(&[value, Value::NIL, Value::NIL]);
    let outer = e.vm.mutator.dynamic.len();
    let original = if resume.is_some() {
        e.vm.mutator_rest.walks.last().map_or(argc, |walk| walk.argc)
    } else { argc };
    let target = Value::reference(p as usize, 6);
    let next = match prepare(e, gc.by_ref(), pc, p, &frame, &out, resume) {
        Ok(Admission::Busy(file)) => {
            let step = match e.vm.wait_for_file(file) {
                Ok(()) => Ok(crate::turn_claims::park_for_load(ClaimKey::File(file), e.vm.rooted_values(&frame).to_vec())),
                Err(fault) => Err(Some(e.vm.fault(fault))),
            };
            take_step(e, pc, target, step)
        }
        Ok(Admission::Ready(Some((entry, saved)))) => {
            if !pc.is_k(1) { e.vm.mutator.step_bound = e.vm.mutator.dynamic.len() - outer; }
            let step = prim::Step::Protected {
                f: e.vm.request_closure(entry, Vec::new()), args: Vec::new(), protect: &LOAD,
                saved: e.vm.rooted_values(&saved).to_vec(),
            };
            let next = take_step(e, pc, target, Ok(step));
            if matches!(next, Continue::Stop) {
                e.vm.request_code.released.push(entry);
                let _ = prepare(e, gc, pc, p, &saved, &out, Some(true));
                release_requests(e);
            }
            e.vm.drop_frame(saved);
            next
        }
        Ok(Admission::Ready(None)) => {
            let value = e.vm.rooted(&out, 0);
            take_step(e, pc, target, Ok(prim::Step::Done(value)))
        }
        Err(error) => {
            loader_error(e, p, start, original, error);
            Continue::Stop
        }
    };
    e.vm.drop_frame(out);
    e.vm.drop_frame(frame);
    next
}

fn prepare(e: &mut Engine<'_>, gc: Gc<'_, '_>, pc: Pc<'_>, p: Primitive, frame: &RootFrame, out: &RootFrame, resume: Option<bool>) -> Result<Admission<Option<(usize, RootFrame)>>> {
    // Expansion sees the caller's depth. A refusal on the first request
    // also unwinds, but hasn't yet installed a continuation.
    let caller = e.depth() - usize::from(pc.is_k(1));
    let depth = std::mem::replace(&mut e.vm.mutator.eval_depth, caller);
    e.vm.mutator.execution_fatal = false;
    e.vm.mutator.propagated_escape = None;
    e.vm.mutator.propagated_eval_depth = None;
    e.vm.loader.propagate += 1;
    // Only Plain data crosses the brand. Encode a busy path as its
    // report index so the caller can queue after the lend ends.
    let result = e.suspended(|vm| over_vm(vm, gc, (frame, out, p, resume), |mut m, gc, (frame, out, p, resume)| {
        if p == Primitive::EvalToplevel {
            crate::loader::toplevel::prepare(&mut m, gc, frame, (out, 0), resume).map(Ok)
        } else {
            crate::loader::forms::prepare(&mut m, gc, frame, (out, 0), p, resume).map(|admission| match admission {
                Admission::Ready(request) => Ok(request),
                Admission::Busy(file) => Err(file),
            })
        }
    }));
    e.vm.loader.propagate -= 1;
    e.vm.mutator.eval_depth = depth;
    e.fatal_image_failure |= e.vm.mutator.execution_fatal;
    result.map(|admission| match admission {
        Ok(request) => Admission::Ready(request),
        Err(file) => Admission::Busy(file),
    })
}

const LOAD: prim::Protect = prim::Protect {
    guard: prim::Guard::NONE, then: loaded, caught: loaded, thrown: loaded,
    unwound: Some(load_unwound), frame: crate::step_call::CallFrame::Internal,
};

fn loaded(cx: &mut prim::Leaf<'_>, _: Value, _: &[Value]) -> prim::Next {
    continue_load(cx.vm_mut(), false)
}

fn load_unwound(cx: &mut prim::Leaf<'_>, _: Value, _: &[Value]) -> prim::Next {
    continue_load(cx.vm_mut(), true)
}

fn continue_load(vm: &mut Vm, unwinding: bool) -> prim::Next {
    let walk = vm.mutator_rest.walks.last().ok_or_else(|| prim::Fault::Error("missing top-level walk".into()))?;
    vm.request_code.released.push(walk.entry);
    Ok(prim::Step::ResumeLoad { unwinding })
}

/// The open file contains only paths, offsets and immutable input. Move
/// it here, at the engine boundary, without granting the loader the key.
/// Its Lisp state stays in the traced bindings and continuation registers.
impl crate::loader::forms::Pending {
    pub(crate) fn suspend_file(self, m: &mut Mx<'_, '_, Vm>) {
        let walks = &mut m.raw(&EngineKey).mutator_rest.walks;
        let index = walks.len() - 1;
        let walk = &mut walks[index];
        walk.file = Some(Box::new(self));
    }

    pub(crate) fn resume_file(m: &mut Mx<'_, '_, Vm>) -> Result<Self> {
        m.raw(&EngineKey).mutator_rest.walks.last_mut()
            .and_then(|walk| walk.file.take()).map(|file| *file)
            .ok_or_else(|| "missing file walk".into())
    }
}

/// Spread arguments occupy the next activation's window. Save them with
/// the original function before the autoload uses that window.
#[expect(clippy::boxed_local, reason = "the retry is the existing one-word handoff from the dispatcher")]
pub(in crate::threaded) fn autoload_step<'x>(e: &mut Engine<'_>, retry: Box<(Pc<'x>, RootFrame, (usize, usize), bool)>) -> Continue<'x> {
    let (pc, frame, (start, argc), _) = *retry;
    let [function, definition] = e.vm.release_frame(frame);
    let mut saved = Vec::with_capacity(argc + 1);
    saved.push(function);
    saved.extend_from_slice(e.regs_slice(start, argc));
    let loader = Value::reference(Primitive::AutoloadDoLoad as usize, 6);
    let step = prim::Step::Protected { f: loader, args: vec![definition, function], protect: &AUTOLOAD, saved };
    take_step(e, pc, loader, Ok(step))
}

const RETURN: prim::Then = prim::prims::returned;
const RETRY: prim::Protect = prim::Protect {
    guard: prim::Guard::NONE, then: RETURN, caught: RETURN, thrown: RETURN,
    unwound: Some(RETURN), frame: crate::step_call::CallFrame::Retry,
};
const AUTOLOAD: prim::Protect = prim::Protect { then: retry_loaded, frame: crate::step_call::CallFrame::Internal, ..RETRY };

#[expect(clippy::unnecessary_wraps, reason = "a protected call's continuation returns Next")]
fn retry_loaded(cx: &mut prim::Leaf<'_>, _: Value, saved: &[Value]) -> prim::Next {
    let function = saved[0];
    cx.vm_mut().refresh_macro_captures(function);
    Ok(prim::Step::Protected { f: function, args: saved[1..].to_vec(), protect: &RETRY, saved: Vec::new() })
}
