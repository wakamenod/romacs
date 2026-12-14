//! The pool's memory sampler (crates/romacs-vm/src/isolate.rs): a thread
//! that ends with the VM that started it. Its threads are counted across
//! the whole process, where every other test's pool starts its own, so the
//! test runs again in a process of its own (romacs#422).

// Linux's: worker VMs need `SOCK_SEQPACKET` and pidfds, and refuse to start elsewhere (src/host/isolate.rs).
#![cfg(target_os = "linux")]

#[path = "support/own_test.rs"]
mod own_test;
use romacs_vm::Vm;

const CHILD: &str = "ROMACS_ISOLATE_SAMPLER_CHILD";

fn samplers() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().flatten()
        .filter(|task| std::fs::read_to_string(task.path().join("comm")).is_ok_and(|name| name.trim() == "romacs-pool-mem"))
        .count()
}

fn settles(mut check: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if check() { return true; }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

#[test]
fn the_sampler_ends_with_its_vm() {
    if std::env::var_os(CHILD).is_none() {
        let own = own_test::name(module_path!(), "the_sampler_ends_with_its_vm");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &own, "--nocapture", "--test-threads", "1"]).env(CHILD, "1").output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(romacs--isolate-pool-memory)").unwrap();
    // The thread names itself as it starts.
    assert!(settles(|| samplers() == 1), "no sampler started");
    drop(vm);
    assert!(settles(|| samplers() == 0), "the sampler outlived its VM");
}
