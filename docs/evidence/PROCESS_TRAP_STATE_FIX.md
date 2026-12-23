# LA64 exec-terminate trap-entry state fix (partial)

Branch: `fix/la-process-fork-exec` (not merged to main while the later exec race timeout remains).

## Root cause found

LA64 SMP remote TLB shootdown keeps a per-hart `CPU_STATE`. `arch::on_user_trap()`
clears it on kernel entry. In `os/src/trap/mod.rs::trap_handler`, the
`exec_terminate` early-exit check ran **before** `arch::on_user_trap()`.

An exec sibling spinning in user mode takes the termination trap, enters the
early exit branch directly, and never clears `CPU_STATE`. Its hart then shows
`IN_USER | FLUSH_ALL (state=0x3)` while idle. A later fork allocates a kernel
stack and calls `flush_tlb()`; the other hart never acknowledges the stale
pending request, so the parent spins forever in `flush_remote`.

Diagnostic evidence (temporary instrumentation, since removed):
`TLB wait stuck cpu=1 targets=0x2 online=0x3 state=0x3` at
`crates/hx-arch/src/loongarch64/smp.rs`; the wait was reached from
`TaskControlBlock::fork -> try_kstack_alloc -> flush_tlb`, while the new image
was in `clone3(set_tid=old_tid)`.

## Change

Call `arch::on_user_trap()` at the very start of `trap_handler`, before the
exec-terminate early exit. `install_kernel_trap` remains after the early check.

## Result

LA64 `SMP=1 LOCKDEP=1` process-fork test now gets past the previously stuck
`exec-adopt-tgid` / `exec-tgid-handoff` / `exec-blocked-siblings` /
`exec-vfork-sibling` / `exec-shared-files` markers without lockdep reports.
It still times out later in the `exec-contended/exec-race` portion (no PANIC,
no lockdep report). This is a real root-cause fix and a substantial advance,
but **not a complete process_fork_abi pass**; this branch is intentionally
not merged into main yet. Evidence: `docs/evidence/raw/process-port/g36-trap-state/`.


## Update: remaining issues fixed

The later timeout in the `exec-contended/exec-race` portion was a second
separate bug: simultaneous `exec` had no winner arbitration, so both threads
marked each other to terminate and spun forever. Added one-shot
`exec_in_progress` CAS in `ProcessControlBlock::exec`, with the loser exiting
and the winner clearing the flag on success. After that, the test reached
`mm-concurrent-cold-copyout-ok` and failed because clock_gettime copyout used
the try-lock user-page resolver and returned EFAULT under address-space lock
contention; clock_gettime/getres now use blocking prepared copyout. With all
three fixes, LA64 lockdep process_fork_abi passes 4/4, LA64 normal SMP2 1/1,
RV64 lockdep 1/1. See `PROCESS_EXEC_FINAL_FIX.md` and g37 logs.
