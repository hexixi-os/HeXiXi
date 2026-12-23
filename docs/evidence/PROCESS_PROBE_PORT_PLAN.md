# process_probe port checklist (current `feat/fs-io-class`)

Status: **not ported**; `test_process_probe.sh` passes only on the separate
`feat/process-lifecycle` reference worktree (`aad4270d`, see
`docs/evidence/raw/process-lifecycle-branch/old-process-probe.log`).  This file records
the concrete API gaps found while trying to enable the diagnostic build on the
current `ProcessMemory` branch; it is not a claim that the test passes here.

## Current compile/wiring gaps

1. `os/src/task/probe.rs` is not declared in `task/mod.rs`; `TaskControlBlock`
   has no `probe: TaskProbe` field (constructors `new`, `new_kernel_thread`,
   `try_thread`, `with_resources` all need initialization and the old
   task-cookie invariant).
2. `probe::control` calls removed/new-architecture APIs:
   - `current_mm().lock().memory_set.context_count()` -> needs a
     `ProcessMemory`/`MemorySet` context counter;
   - `id::live_ids()` / `id::live_stacks()` -> need live-allocation counters
     (or manager derivation) matching old semantics;
   - `Files::occupied()` -> not present on current `Files`;
   - `manager::PID2PCB` still exists and `children` is in
     `ProcessControlBlockInner`.
3. `syscall/mod.rs` has no feature-gated syscall 1099 dispatch to
   `probe::control`.
4. `probe::fail(site)` must be wired atomically at the old failpoints (ENOMEM
   rollback, no leaks, init-group only):
   - STACK(1): kernel-stack allocation in fork/clone paths;
   - CONTEXT(2): trap-frame/context allocation (`TaskUserRes::try_for_thread`
     and fork's `frame_alloc`) for process/VM/thread clones;
   - PUBLISH(3): immediately before process publication for non-thread forks;
   - PAIR(4) / INSTALL(5): pipe descriptor reservation and pair installation
     in current `sys_pipe` (`reserve_pair` / `install`).

## Acceptance evidence required before marking this port done

`KERNEL=<ProcessMemory kernel built with PROCESS_PROBE=1> bash
tools/oscomp/test_process_probe.sh riscv64 <log>` must report
`process-probe-rollback-ok`, idle exit 0, 128 `[process] cpu=` records and
all `op=install/cancel/wait/spawn/exit/fail id=1..5` events, with no panic/kfault.
The same file is currently a **blocked downstream item** of the
`PROCESS_PROBE` port; it is not needed to validate the Ext4 worker changes.
