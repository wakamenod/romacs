//! `process-attributes` and `list-system-processes` on macOS, from the
//! kernel's process records (prims/system_process.rs `darwin`): the keys
//! of sysdep.c's Darwin branch in its order (`ttname` only with a
//! controlling terminal, which a test may lack), this VM's own record, and a
//! child's, which a live session's checkpoint relies on to tell it alive
//! (lisp/session/romacs-checkpoint.el `romacs-checkpoint--proc-info`).
#![cfg(target_os = "macos")]
use romacs_vm::Vm;

#[test]
fn the_vm_and_its_child_have_gnus_darwin_attributes() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let got = vm.eval_source(r#"(let* ((exec-suffixes '("")) (p (make-process :name "attrs" :command '("/bin/sleep" "30") :connection-type 'pipe :noquery t))
           (a (process-attributes (emacs-pid)))
           (c (process-attributes (process-id p))))
      (prog1 (list (delq nil (mapcar (lambda (x) (unless (eq (car x) 'ttname) (car x))) a))
                   (equal (cdr (assq 'euid a)) (user-uid))
                   (equal (cdr (assq 'user a)) (user-login-name))
                   (cdr (assq 'state a))
                   (and (memq (emacs-pid) (list-system-processes)) t)
                   (equal (cdr (assq 'ppid c)) (emacs-pid))
                   (cdr (assq 'comm c))
                   (cdr (assq 'args c))
                   (> (cdr (assq 'thcount a)) 0)
                   (time-less-p (cdr (assq 'start a)) nil)
                   (process-attributes -1))
        (delete-process p)))"#)
        .and_then(|v| v.display()).unwrap();
    assert_eq!(got, r#"((args pmem thcount rss vsize pcpu etime start nice majflt time stime utime tpgid pgrp ppid state comm group egid user euid) t t "R" t t "sleep" "/bin/sleep 30" t t nil)"#);
}
