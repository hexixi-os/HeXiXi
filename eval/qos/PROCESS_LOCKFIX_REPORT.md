# Process credential / trap-slot lock fixes

These changes fix the three repository issues reported after `e4f788e2` plus one
follow-on recursive address-space lock exposed by rerunning LoongArch lockdep.

1. `os/src/syscall/process.rs` `set_sched`: the unprivileged permission check
   no longer calls `process.inner_exclusive_access()` twice in one condition,
   and no longer takes process/task locks in the inverse order. It snapshots
   the target leader's uid/euid before taking the target task lock.
2. `os/src/syscall/process.rs` `PR_CAPBSET_READ/DROP`: removed the legacy
   `proc.inner_exclusive_access()` guard that was left behind after the
   single-credential conversion. `current_credentials()` and
   `update_credentials()` now run without the caller holding that process lock.
3. `os/src/task/process.rs` / `os/src/task/id.rs` LoongArch shared trap slot:
   the fork path acquires `ProcessMemory` (level 3) before `TaskInner`
   (level 6), passes `&mut MemorySet` into `assign_shared_trap_slot`, and
   resolves the trap context PPN against that already-held memory lock instead
   of recursively locking `Process address space`.
4. Follow-on recursive lock found by the LA lockdep rerun: added
   `TaskUserRes::trap_cx_ppn_in(&mut MemorySet)` so no second
   `process.memory_exclusive_access()` is taken while mapping the shared trap
   context.

## Verification

- RV64 `test_sched_policy.sh` with the final `kernel-g1`: PASS
  (`sched-policy-ok`, including unprivileged sched attr paths).
- RV64 and LoongArch lockdep builds with `SMP=1 LOCKDEP=1`: build PASS.
- LoongArch lockdep `test_process_fork.sh`: **no lockdep order-inversion or
  recursive-acquisition panic**, and it now reaches the later exec cases
  (`exec-shared-files-abi-ok`) before the pre-existing timeout. The remaining
  non-lock hang in exec/process_fork_abi is not fixed by these lock changes.
- Test logs: `eval/qos/raw/process-port/g32-lockfix/`.

This does not claim `process_fork_abi` now passes; it only removes the cited
locking faults and the newly exposed recursive memory lock.
