## Observable by a package: isolates and frozen values

| # | Scope | GNU | VM2 | Reason / evidence |
|---|---|---|---|---|
| VM2-ISOLATE-MACOS-FOOTPRINT | The worker pool's memory on macOS (`isolate-pool-memory-limit`) | GNU has no worker VMs. | On Linux a worker's memory is its proportional set size (`/proc/PID/smaps_rollup`): a page its zygote's children share counts once across the pool. macOS has no proportional set size, so a worker's memory is its physical footprint (`proc_pid_rusage`, `ri_phys_footprint`), and a page shared between workers counts whole in each. The pool's sum is larger than the memory it holds, and `isolate-pool-memory-limit` admits fewer jobs than the same limit does on Linux. | `crates/romacs-vm/src/host/isolate.rs` (`process_pss`); the footprint is the figure Activity Monitor shows as a process's memory. | <!-- symbols: isolate-pool-memory-limit -->
