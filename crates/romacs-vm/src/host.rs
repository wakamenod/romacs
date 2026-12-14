//! The host boundary: the VM's and its embedders' host queries and effects
//! (files, processes, sockets) go through this module, so a world builder can
//! record and classify each one. `tests/host_boundary_lint.rs` keeps other
//! sources from calling the host APIs it names directly and checks the
//! `// HOST(CLASS): reason` classification of every function exported by this
//! module and its submodules under `host/`.
//!
//! No read descriptor leaves this module (`Input`). Output files, pipes,
//! ptys, sockets and children are made only here, so a note at these entry
//! points also covers the descriptor calls made on them elsewhere.
//!
//! In `Mode::Off`, the default, each function is a direct passthrough: it
//! returns exactly what the host call returns. In `Mode::Build` each query is
//! also recorded with its site and classified (`class`): a keyed (K) fact is
//! recorded in full, a per-process (P) fact read outside startup is not
//! captured, and an effect (F) is not performed in a build: it fails there with
//! `EPERM`. What a build cannot capture is noted, not raised: the trace names
//! every one, and a builder declines to publish a world that has any.
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

mod blocking;
pub mod call_deadline;
mod clock;
mod env;
mod fs;
mod inspect;
mod isolate;
mod process;
#[cfg(target_os = "macos")]
mod proc_table;
#[cfg(target_os = "macos")]
mod darwin;
mod notify;
#[cfg(target_os = "macos")]
mod packet_stream;
mod platform;
mod quit_wake;
mod record;
pub(crate) mod runtime_epoch;
mod store;
mod sys;

pub use std::fs::OpenOptions;
pub use sys::Passwd;

pub use blocking::{Blocking, Since, Tally, blocked, blocking, blocking_now, set_span, take_blocked_by};
#[cfg(test)]
pub(crate) use blocking::tests::as_evaluator;

pub use clock::{
    boot_clock, clock, clock_ticks_per_second, collection_clock, collection_time, cpu_sampler, instruction_count, load_average, memory_info,
    monotonic, page_size, random_seed, run_time, stat_clock, thread_cpu_time, thread_major_faults, thread_run_delay, zone_file,
};
pub(crate) use clock::{live_run_time, note_collection_time, thread_instructions};

pub use env::{
    BUILD_TREES, EnvList, LAUNCH_MARKERS, RUNTIME_RECORD, SOURCE_LINK, env_snapshot, getenv, has_marker, inherited_env, lisp_env,
    in_app_bundle, launch_services_argument, one_test_process, own_arguments, per_process_env, runtime_lisp, runtime_root, source_directory, take_marker,
};
pub(crate) use env::RUNTIME_EPOCH;

pub use fs::{
    DirEntry, FsUsage, Ids, Input, Probe, ReadDir, absolute, access, canonicalize, chmod, clone_file, close_file, create_dir, create_dir_all,
    entry_type, fchown, file_metadata, hard_link, metadata, names_working_directory, open_child_input, open_input, open_output, posix_acl, probe, random_source, read_dir,
    read_file, read_link, read_to_string, remove_dir, remove_file, rename, rename_noreplace, set_posix_acl, set_times, statvfs, symlink,
    symlink_metadata, sync_all, sync_dir, temp_file, truncate, write,
};
#[cfg(target_os = "macos")]
pub use fs::case_sensitive;
#[cfg(target_os = "linux")]
pub use fs::{directory_flags, filesystem_type};

pub use notify::{inotify_add_watch, inotify_init, inotify_possible, inotify_read, inotify_rm_watch};

pub use inspect::{
    InspectAnswer, inspect_answer_since, inspect_enabled, inspect_generation, inspect_listen, inspect_pending, inspect_publish, inspect_raise,
    inspect_stop, inspect_watch, note_ongoing_stall, note_stall, on_stall_take, stall_sample_cpu, stall_sample_state, stall_sample_unwatch,
    stall_sample_watch, take_stalls,
};
#[cfg(test)]
pub use inspect::{inspect_answer, inspect_enable, inspect_request, inspect_target};

#[cfg(any(test, feature = "test-hooks"))]
pub use isolate::test_block;
pub(crate) use isolate::{SPAWNER_LOOK, end_if_orphaned, end_with_spawner, fork_threaded};
pub use isolate::{
    USER_SIGNAL_NAMES, await_gate, catch_isolate_signals, catch_user_signals, clear_user_signal_arrival, drain_isolate_wake, exit_at_once,
    fork_isolate, forked_child, forked_child_reset, interrupt_pending, isolate_wake_fd, limit_termination, open_gate, other_threads, parent_pid,
    pidfd_passable, pidfd_received, pidfd_send_signal, process_pss, release_inherited_pidfd, recv_packet, safepoint_pending, send_packet,
    set_nonblocking, set_parent_death_signal, socketpair, spawn_isolate, take_interrupt, take_terminate_quit, take_user_signal,
    take_user_signals, terminate_pending, thread_affinity, thread_id, user_signal_waiting,
};

pub use quit_wake::{QuitWake, forget_quit_wake, made_quit_wake, quit_wake};

pub(crate) use process::LOCAL_SOCKET_PATH_MAX;
pub use process::{
    Priority, Processors, accept, account_names, allocate_pty, catch_termination_signals, child, close_standard_stream, command,
    command_line_max, connect, connect_local, connect_local_nonblocking, connect_nonblocking, current_dir, current_exe, daemon, die_with_parent,
    egid, error_text, euid, event_line, eventfd, foreign, gid, group_by_gid, group_by_name, keeper_attach, keeper_exec, keeper_heal, keeper_reconnect, kill,
    listen, listen_local, lookup_addresses, lower_priority, messages_to_stderr, open_tty, os_release, pid, pidfd_open, pipe, processors, resolve,
    set_daemon, set_messages_to_stderr, set_process_name, set_thread_name, set_umask, signal_text, spawn_child, sqlite_open, system_name,
    termination_signal, uid, umask, user_by_name, user_by_uid, with_signals_blocked,
};

#[cfg(target_os = "macos")]
pub use proc_table::{ProcessRecord, Task, Usage, process_ids, process_record, process_state};

pub use record::{
    Fact, FactClass, Mode, P_ENV, Pinned, Site, SiteGuard, begin_recipe, class, encoded, end_at_dump_point, enter_build, enter_record, form_site,
    keyed, leave_build, leave_record, mode, replay, same_fact, unrecorded,
};
pub(crate) use record::{
    at_baked_host, dumping, enter_site, in_recipe, in_startup, note_uncaptured, record, reseed_output, reseed_reads, startups, switch_startup,
};

pub use store::{
    Flock, StoreOpen, agent_log_gate, close_on_exec, lock, make_store_private, open_store_dir, open_store_file, open_store_file_at,
    open_own_executable, open_world_file, read_sealed, read_store_file, sealed_memfd, store_dir_is_empty, world_images_possible,
    write_store_file,
};

/// rustix's error, as std's.
fn os(error: rustix::io::Errno) -> io::Error {
    error.into()
}

/// PATH as display text, for messages.
fn bytes(path: &Path) -> String {
    String::from_utf8_lossy(path.as_os_str().as_bytes()).into_owned()
}
