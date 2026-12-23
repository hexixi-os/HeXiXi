# LA64 process_fork_abi final fixes (branch fix/la-process-fork-exec)

This finishes the LA64 lockdep process-fork investigation. Three separate
issues remained after the earlier reentrant-lock fixes:

1. **Stale `CPU_STATE` on exec-terminate trap entry** (`os/src/trap/mod.rs`):
   `trap_handler` checked `exec_terminate` before `arch::on_user_trap()`.
   A user sibling terminated by exec exited early without clearing the
   per-hart LA64 `IN_USER`/pending TLB state. A later fork's kernel-stack
   allocation called `flush_tlb()`, waited forever for that stale hart.
   Fix: call `arch::on_user_trap()` first.
2. **Concurrent exec had no winner arbitration** (`os/src/task/process.rs`):
   if two threads entered `ProcessControlBlock::exec` concurrently, each
   marked the other `exec_terminate` and both yielded forever in the
   convergence loop. Fix: one-shot `exec_in_progress` CAS; the winner
   converges and installs the image, a second caller exits as an exec loser.
   Cleared on successful return.
3. **Cold clock copyout used try-lock fault** (`os/src/syscall/user_abi.rs`,
   `sync.rs`): under address-space contention, `translated_byte_buffer`'s
   try-lock path returned EFAULT from `clock_gettime` (test
   `mm-concurrent-cold-copyout-ok`). Fix: clock_gettime/clock_getres use a
   blocking prepared copyout (`prepare_copyout` + `copyout_resident`) that
   waits for transient memory-lock contention and commits the whole record.

## Validation

- LA64 `SMP=1 LOCKDEP=1`, `test_process_fork.sh`: **PASS 4/4** (first pass
  plus three repeated runs), no lockdep order inversion or recursive report.
  All expected markers pass, including `exec-one-winner-abi-ok`,
  `exec-convergence-races-abi-ok`, `mm-concurrent-cold-copyout-ok`,
  `wait-*`, and `Idle process exit with exit_code 0`.
- LA64 normal `SMP=1` kernel, QEMU SMP2: **PASS 1/1**.
- RV64 `SMP=1 LOCKDEP=1`: **PASS 1/1** (shared exec/copyout fixes do not
  regress RISC-V).
- Builds: LA64 lockdep/normal and RV64 lockdep all pass.

Logs and hashes: `docs/evidence/raw/process-port/g37-exec-final/`.
Branch: `fix/la-process-fork-exec`.
