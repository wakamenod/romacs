//! macOS's keyboard input sources, read and selected through `HIToolbox`'s
//! Text Input Sources (TIS): the display's answers to Lisp's
//! `romacs--input-source` (romacs-display-protocol `input_source`), and
//! the selected source it tells the evaluator as it changes.
//!
//! TIS is called on the main thread, where the display's event loop runs:
//! each way in takes a `MainThreadMarker` (`answer`, `selected`), and
//! macOS's report of a change arrives on the main thread's run loop
//! (`watch`).
//!
//! No crate in `Cargo.lock` binds `HIToolbox`'s TIS functions, so they are
//! declared here, in one `unsafe extern` block, over an opaque
//! `TISInputSource` Core Foundation type made with objc2-core-foundation's
//! `cf_type!`. Taking ownership of a value TIS returns, and registering
//! for macOS's report of a change, are the only other unsafe steps, each
//! fenced in one function (`owned`, `property`, `observe`).

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::c_void;
use std::marker::{PhantomData, PhantomPinned};
use std::ptr::NonNull;

use crossbeam_channel::Sender;
use objc2::MainThreadMarker;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNotificationCenter, CFNotificationName, CFNotificationSuspensionBehavior,
    CFRetained, CFString, CFType,
};
use objc2_foundation::NSLocale;
use romacs_display_protocol::input_source::{InputSourceAnswer, InputSourceRequest, SelectedSource, position_of};

use crate::thread_comm::Fact;

/// TIS's `noErr`.
const NO_ERR: i32 = 0;

use tis_type::TISInputSource;

/// `HIToolbox`'s `TISInputSourceRef`, in a module of its own: what
/// `cf_type!` makes of it casts a reference to `CFType` by `transmute`.
#[expect(clippy::transmute_ptr_to_ptr, reason = "objc2-core-foundation's cf_type! casts to CFType so, as for its own types")]
mod tis_type {
    use super::{PhantomData, PhantomPinned, UnsafeCell};

    /// `HIToolbox`'s `TISInputSourceRef`: an opaque Core Foundation object.
    #[repr(C)]
    pub(super) struct TISInputSource {
        _inner: [u8; 0],
        _p: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
    }

    // SAFETY: `TISInputSource` is a zero-sized `#[repr(C)]` stand-in for
    // HIToolbox's `TISInputSourceRef`, which is a Core Foundation object
    // (TextInputSources.h: `typedef struct __TISInputSource* TISInputSourceRef`,
    // with a `TISInputSourceGetTypeID`): it is shaped as the crate's own CF
    // types are, and only ever reached through a reference TIS gave.
    // UNSAFE(objc2-core-foundation types a Core Foundation object only through this unsafe macro; no crate in Cargo.lock types TIS's)
    objc2_core_foundation::cf_type!(unsafe impl TISInputSource {});
}

// SAFETY: the declarations are HIToolbox's (TextInputSources.h), each
// argument and result typed as the header types it: a `TISInputSourceRef`
// as `TISInputSource`, a `CFStringRef` as `CFString`, the list a `CFArray`
// of sources, the filter a `CFDictionary` of property keys and values, and
// a `Boolean` as `u8`. A reference argument is live for the call; a result
// is null or a live object, typed `Option<NonNull<_>>`. The keys and the
// notification's name are constant CFStrings HIToolbox exports, never
// null. TIS expects the main thread: the functions are private to this
// module, whose every path to them holds a `MainThreadMarker`.
// UNSAFE(HIToolbox's Text Input Sources have no binding in any crate in Cargo.lock)
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    safe fn TISCopyCurrentKeyboardInputSource() -> Option<NonNull<TISInputSource>>;
    safe fn TISCopyCurrentASCIICapableKeyboardInputSource() -> Option<NonNull<TISInputSource>>;
    safe fn TISCopyInputSourceForLanguage(language: &CFString) -> Option<NonNull<TISInputSource>>;
    safe fn TISCreateInputSourceList(
        properties: Option<&CFDictionary<CFString, CFType>>,
        include_all_installed: u8,
    ) -> Option<NonNull<CFArray<TISInputSource>>>;
    safe fn TISGetInputSourceProperty(source: &TISInputSource, key: &CFString) -> Option<NonNull<CFType>>;
    safe fn TISSelectInputSource(source: &TISInputSource) -> i32;
    safe static kTISPropertyInputSourceID: &'static CFString;
    safe static kTISPropertyInputSourceIsASCIICapable: &'static CFString;
    safe static kTISNotifySelectedKeyboardInputSourceChanged: &'static CFString;
}

/// The answer to REQUEST, read from or done to macOS's input sources now.
pub(crate) fn answer(_on_main: MainThreadMarker, request: &InputSourceRequest) -> InputSourceAnswer {
    match request {
        InputSourceRequest::Current => InputSourceAnswer::Text(current().as_deref().and_then(id)),
        InputSourceRequest::CurrentIsAsciiCapable => InputSourceAnswer::Flag(current().as_deref().is_some_and(ascii_capable)),
        InputSourceRequest::List => InputSourceAnswer::List(enabled().iter().filter_map(|source| id(source)).collect()),
        InputSourceRequest::Language => InputSourceAnswer::Text(language()),
        InputSourceRequest::ForLanguage(language) => InputSourceAnswer::Text(for_language(language).as_deref().and_then(id)),
        InputSourceRequest::Select(target) => InputSourceAnswer::Flag(select_id(target)),
        InputSourceRequest::SelectAsciiCapable => {
            InputSourceAnswer::Flag(owned(TISCopyCurrentASCIICapableKeyboardInputSource()).is_some_and(|source| select(&source)))
        }
        InputSourceRequest::SelectLanguage(prefix) => InputSourceAnswer::Flag(select_language(prefix)),
    }
}

/// The selected keyboard input source, as the evaluator keeps it.
pub(crate) fn selected(_on_main: MainThreadMarker) -> SelectedSource {
    let source = current();
    SelectedSource { id: source.as_deref().and_then(id), ascii_capable: source.as_deref().is_some_and(ascii_capable) }
}

thread_local! {
    /// Where macOS's report of a change is told, while a display watches:
    /// the main thread's, as the report arrives there.
    static WATCHER: RefCell<Option<Sender<Fact>>> = const { RefCell::new(None) };
    /// Whether the main thread has registered for macOS's report.
    static OBSERVING: Cell<bool> = const { Cell::new(false) };
}

/// A display's watch on the selected source: told to FACTS as it changes,
/// until it is dropped.
pub(crate) struct Watch(PhantomData<*const ()>);

impl Drop for Watch {
    fn drop(&mut self) {
        WATCHER.with_borrow_mut(|watcher| *watcher = None);
    }
}

/// Tell FACTS the selected source now and on each change macOS reports,
/// while the returned watch lives.
pub(crate) fn watch(on_main: MainThreadMarker, facts: Sender<Fact>) -> Watch {
    let _ = facts.send(Fact::InputSource(selected(on_main)));
    WATCHER.with_borrow_mut(|watcher| *watcher = Some(facts));
    if !OBSERVING.replace(true) {
        observe();
    }
    Watch(PhantomData)
}

/// Register `changed` for macOS's report that the selected keyboard input
/// source changed, for as long as the process runs.
fn observe() {
    let Some(center) = CFNotificationCenter::distributed_center() else { return };
    // SAFETY: the observer is the address of a static, valid for the
    // process; `changed` has `CFNotificationCallback`'s signature and
    // touches none of its pointers; the name is HIToolbox's constant
    // CFString, and the object null, for any sender. The registration is
    // never removed, so nothing it names may go first.
    // UNSAFE(objc2-core-foundation registers a Core Foundation observer only through this unsafe method; no crate in Cargo.lock does so safely)
    unsafe {
        center.add_observer(
            std::ptr::from_ref(&OBSERVER).cast(),
            Some(changed),
            Some(kTISNotifySelectedKeyboardInputSourceChanged),
            std::ptr::null(),
            CFNotificationSuspensionBehavior::DeliverImmediately,
        );
    }
}

/// The observer's identity in the distributed notification center.
static OBSERVER: u8 = 0;

/// macOS reported a change of the selected keyboard input source: tell
/// the watching display's evaluator the source now.
extern "C-unwind" fn changed(
    _center: *mut CFNotificationCenter,
    _observer: *mut c_void,
    _name: *const CFNotificationName,
    _object: *const c_void,
    _info: *const CFDictionary,
) {
    let Some(on_main) = MainThreadMarker::new() else { return };
    WATCHER.with_borrow(|watcher| {
        if let Some(facts) = watcher {
            let _ = facts.send(Fact::InputSource(selected(on_main)));
        }
    });
}

/// The selected keyboard input source.
fn current() -> Option<CFRetained<TISInputSource>> {
    owned(TISCopyCurrentKeyboardInputSource())
}

/// The input source macOS gives LANGUAGE.
fn for_language(language: &str) -> Option<CFRetained<TISInputSource>> {
    owned(TISCopyInputSourceForLanguage(&CFString::from_str(language)))
}

/// The enabled input sources, keyboards and input methods alike.
fn enabled() -> Vec<CFRetained<TISInputSource>> {
    owned(TISCreateInputSourceList(None, 0))
        .map(|list| list.iter().collect())
        .unwrap_or_default()
}

/// SOURCE's ID, as `com.apple.keylayout.ABC`.
fn id(source: &TISInputSource) -> Option<String> {
    let value = property(source, kTISPropertyInputSourceID)?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

/// Whether SOURCE types ASCII.
fn ascii_capable(source: &TISInputSource) -> bool {
    property(source, kTISPropertyInputSourceIsASCIICapable)
        .is_some_and(|value| value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool))
}

/// The user's first preferred language, as `ja-JP`.
fn language() -> Option<String> {
    NSLocale::preferredLanguages().firstObject().map(|first| first.to_string())
}

/// Select the enabled source whose ID is TARGET: whether one is and took.
fn select_id(target: &str) -> bool {
    let sources = enabled();
    let ids: Vec<Option<String>> = sources.iter().map(|source| id(source)).collect();
    position_of(&ids, target).is_some_and(|at| select(&sources[at]))
}

/// Select the source of the user's first preferred language when that
/// starts with PREFIX: whether it does, has one, and took.
fn select_language(prefix: &str) -> bool {
    language()
        .filter(|language| language.starts_with(prefix))
        .and_then(|language| for_language(&language))
        .is_some_and(|source| select(&source))
}

/// Select SOURCE: whether TIS took it.
fn select(source: &TISInputSource) -> bool {
    TISSelectInputSource(source) == NO_ERR
}

/// The value a TIS Copy or Create function returned, which the caller owns.
fn owned<T: objc2_core_foundation::Type>(returned: Option<NonNull<T>>) -> Option<CFRetained<T>> {
    // SAFETY: TIS's Copy and Create functions return a +1 reference the
    // caller releases, or null; `CFRetained` releases it once, on drop.
    // UNSAFE(objc2-core-foundation adopts a returned reference only through this unsafe constructor; no crate in Cargo.lock does so safely)
    returned.map(|value| unsafe { CFRetained::from_raw(value) })
}

/// SOURCE's property KEY, retained: TIS gives it unretained, as SOURCE's.
fn property(source: &TISInputSource, key: &CFString) -> Option<CFRetained<CFType>> {
    let value = TISGetInputSourceProperty(source, key)?;
    // SAFETY: the property is a live object SOURCE holds, which SOURCE,
    // borrowed for this call, keeps alive; retaining it makes the caller
    // an owner of its own.
    // UNSAFE(objc2-core-foundation retains a borrowed reference only through this unsafe constructor; no crate in Cargo.lock does so safely)
    Some(unsafe { CFRetained::retain(value) })
}
