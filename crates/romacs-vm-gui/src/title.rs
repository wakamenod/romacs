//! The window title, as xdisp.c gui_consider_frame_title sets it at each
//! redisplay: `frame-title-format' in the selected window's buffer, sent when
//! it changes.  A format whose dependencies are known is expanded only when
//! `Vm::frame_title_key' moves; any other at each redisplay, as GNU's.
use romacs_vm::Vm;

const STATIC: &str = "(romacs--title-format-static-p frame-title-format)";

#[derive(Default)]
pub struct Title {
    /// The format last read, and whether its dependencies are known.
    format: Option<(u64, bool)>,
    key: Option<u64>,
    text: Option<String>,
}

/// At a redisplay, painted or not.  A server without a window keeps the
/// title for its next.
pub fn consider(vm: &mut Vm, sender: &romacs_display_runtime::paint_host::PaintSender, host: &std::cell::RefCell<crate::prompt::Shared>) {
    let Ok((format, key)) = vm.frame_title_key() else { return };
    let cached = format.and_then(|f| host.borrow().title.format.filter(|(seen, _)| *seen == f).map(|(_, known)| known));
    let known = match (format, cached) {
        (None, _) => false,
        (_, Some(known)) => known,
        (Some(format), None) => {
            let known = vm.eval_source(STATIC).is_ok_and(|value| value != romacs_vm::Fixed::NIL);
            host.borrow_mut().title.format = Some((format, known));
            known
        }
    };
    if known && host.borrow().title.key == Some(key) { return; }
    host.borrow_mut().title.key = known.then_some(key);
    let id = vm.selected_root_id();
    let Ok(Some(title)) = vm.frame_title_for(id) else { return };
    if host.borrow().title.text.as_ref() == Some(&title) { return; }
    host.borrow_mut().title.text = Some(title.clone());
    let shown = host.borrow().window_shown();
    if let Some(server) = host.borrow_mut().server.as_mut() { server.title = title.clone(); }
    if shown {
        host.borrow_mut().roots.update_title(id, &title);
        publish(sender, id, title);
    }
}

/// A peer whose snapshot changed also needs its own formatted title.
pub fn peer(vm: &mut Vm, sender: &romacs_display_runtime::paint_host::PaintSender,
            host: &std::cell::RefCell<crate::prompt::Shared>, id: u64) {
    let Ok(Some(title)) = vm.frame_title_for(id) else { return };
    if host.borrow_mut().roots.update_title(id, &title) { publish(sender, id, title); }
}

pub(super) fn publish(sender: &romacs_display_runtime::paint_host::PaintSender, id: u64, title: String) {
    if crate::diagnostics() { crate::diagnostic_line(&serde_json::json!({"frame": id, "window_title": title})); }
    let _ = sender.set_title(id, title);
}
