//! Surfaces fed by other processes (`src/prims/surface.rs`): the
//! primitives connect a local socket and hand it to the display, bind a
//! stream's producer to a fresh surface, and unbind and free it, each as
//! the display host is told.
use romacs_vm::Vm;
use std::cell::RefCell;
use std::os::unix::net::{UnixListener, UnixStream};
use std::rc::Rc;

#[derive(Default)]
struct Log {
    attached: Vec<UnixStream>,
    detached: Vec<u64>,
    bound: Vec<(u64, u64, u32)>,
    unbound: Vec<(u64, u64)>,
    freed: Vec<u32>,
}

struct Display(Rc<RefCell<Log>>);

impl romacs_vm::DisplayHost for Display {
    fn window_system(&self) -> &'static str { "pgtk" }
    fn display_name(&self) -> String { String::new() }
    fn list_fonts(&mut self, _: &romacs_vm::FontQuery) -> Vec<romacs_vm::FontEntity> { vec![] }
    fn font_families(&mut self) -> Vec<String> { vec![] }
    fn open_font(&mut self, _: &romacs_vm::FontEntity, _: i64) -> Option<romacs_vm::OpenedFont> { None }
    fn char_font(&mut self, _: &romacs_vm::FaceFont, _: char) -> Option<(romacs_vm::OpenedFont, u32)> { None }
    fn free_surface(&mut self, id: u32) { self.0.borrow_mut().freed.push(id); }
    fn attach_surface_stream(&mut self, stream: UnixStream) -> Result<u64, String> {
        let mut log = self.0.borrow_mut();
        log.attached.push(stream);
        Ok(log.attached.len() as u64 + 6)
    }
    fn detach_surface_stream(&mut self, stream: u64) -> Result<bool, String> {
        let mut log = self.0.borrow_mut();
        if stream == 13 { return Err("the display's channel is full".into()) }
        let known = (7..7 + log.attached.len() as u64).contains(&stream) && !log.detached.contains(&stream);
        if known { log.detached.push(stream); }
        Ok(known)
    }
    fn bind_external_surface(&mut self, stream: u64, producer: u64, id: u32) -> Result<(), String> {
        self.0.borrow_mut().bound.push((stream, producer, id));
        Ok(())
    }
    fn unbind_external_surface(&mut self, stream: u64, producer: u64) { self.0.borrow_mut().unbound.push((stream, producer)); }
}

fn session() -> (Vm, Rc<RefCell<Log>>) {
    let log = Rc::new(RefCell::new(Log::default()));
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_display_host(Some(Box::new(Display(log.clone()))));
    assert!(vm.open_display());
    (vm, log)
}

fn eval(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source(source) {
        Ok(value) => value.display().unwrap(),
        Err(e) => format!("ERROR {e}"),
    }
}

/// A listening socket in a fresh directory: its path.
fn listener(test: &str) -> (std::path::PathBuf, UnixListener) {
    let dir = std::env::temp_dir().join(format!("romacs-surface-stream-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("peer.sock");
    let listener = UnixListener::bind(&path).unwrap();
    (path, listener)
}

#[test]
fn a_stream_is_connected_bound_unbound_and_detached() {
    let (mut vm, log) = session();
    let (path, listener) = listener("bound");
    assert_eq!(eval(&mut vm, &format!("(romacs-surface-connect-stream {:?})", path.to_str().unwrap())), "7");
    let (peer, _) = listener.accept().unwrap();
    assert_eq!(log.borrow().attached[0].peer_addr().unwrap().as_pathname(), peer.local_addr().unwrap().as_pathname());
    let surface = eval(&mut vm, "(romacs-surface-bind 7 1)");
    let id: u32 = surface.parse().unwrap_or_else(|_| panic!("a surface id: {surface}"));
    assert_eq!(log.borrow().bound, [(7, 1, id)]);
    assert_eq!(eval(&mut vm, "(romacs-surface-unbind 7 1)"), "nil");
    assert_eq!(log.borrow().unbound, [(7, 1)]);
    assert_eq!(eval(&mut vm, &format!("(list (romacs-surface-destroy {id}) (romacs-surface-destroy {id}))")), "(t nil)");
    assert_eq!(log.borrow().freed, [id]);
    assert_eq!(eval(&mut vm, "(list (romacs-surface-detach-stream 7) (romacs-surface-detach-stream 7) (romacs-surface-detach-stream 99))"), "(t nil nil)");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_failed_connection_or_bad_ids_signal() {
    let (mut vm, log) = session();
    let (path, listener) = listener("refused");
    drop(listener);
    let got = eval(&mut vm, &format!("(romacs-surface-connect-stream {:?})", path.to_str().unwrap()));
    assert!(got.starts_with("ERROR"), "{got}");
    assert!(eval(&mut vm, "(romacs-surface-bind -1 1)").contains("natnump"));
    assert!(eval(&mut vm, "(romacs-surface-unbind 1 'x)").contains("natnump"));
    assert!(log.borrow().attached.is_empty() && log.borrow().bound.is_empty());
    assert!(eval(&mut vm, "(romacs-surface-detach-stream 13)").contains("channel is full"), "a busy display signals");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn without_a_display_there_is_no_stream_and_no_surface() {
    let mut batch = Vm::new();
    batch.install_lisp_prelude().unwrap();
    let (path, _listener) = listener("batch");
    let got = eval(&mut batch, &format!("(romacs-surface-connect-stream {:?})", path.to_str().unwrap()));
    assert!(got.contains("no display"), "{got}");
    assert_eq!(eval(&mut batch, "(list (romacs-surface-bind 1 1) (romacs-surface-detach-stream 1) (romacs-surface-unbind 1 1))"), "(nil nil nil)");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A peer that never accepts, its listen queue full: connecting fails at
/// once instead of freezing the evaluator.
// Linux's: macOS's unix sockets took all 64 connects to a listen(0) socket, so no queue fills.
#[cfg(target_os = "linux")]
#[test]
fn a_full_listen_queue_refuses_at_once() {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, bind, listen, socket};
    let (mut vm, log) = session();
    let dir = std::env::temp_dir().join(format!("romacs-surface-stream-{}-full", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("peer.sock");
    let listener = socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
    bind(&listener, &SocketAddrUnix::new(&path).unwrap()).unwrap();
    listen(&listener, 0).unwrap();
    let started = std::time::Instant::now();
    let refused = (0..64).map(|_| eval(&mut vm, &format!("(romacs-surface-connect-stream {:?})", path.to_str().unwrap())))
        .find(|got| got.starts_with("ERROR"));
    assert!(refused.as_ref().is_some_and(|got| got.contains("unavailable")), "a full queue refuses: {refused:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "never waited: {:?}", started.elapsed());
    assert!(!log.borrow().attached.is_empty(), "the queue took some first");
    let _ = std::fs::remove_dir_all(&dir);
}
