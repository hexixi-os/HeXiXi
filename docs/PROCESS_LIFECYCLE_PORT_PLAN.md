# Stage 3–18 ProcessMemory port plan

Source branch: `feat/process-lifecycle` at `aad4270d` (already an ancestor of
`feat/fs-io-class`, but the integration merge `6cc0d88d` resolved kernel
conflicts in favour of the newer `ProcessMemory`/VFS code and left these
modules unported). Reference tests `process_fork_abi` / `process_probe` pass on
that branch; they do not yet pass on current `feat/fs-io-class`.

## Already ported on current branch (merge doc)

Stage 1/2 (FD), 7A (FS context), 7B (Sighand), 8 (wait4/waitid), 9 (CPU usage)
are present through `feat/vfs-process-port-1216`.

## Reference commits for the missing stages

| Stage | Reference commit | Current gap |
|---|---|---|
| 3 | `33afaaf5` Fork from calling thread with fresh user context | `ProcessControlBlock::fork` copies the sole task and does not snapshot caller-specific TLS/trap context |
| 4 | `dcfb2e09` Share address spaces independently of thread groups | current `ProcessMemory` is owned `IrqSpinLock`; shared-VM fork/clone returns EINVAL |
| 5 | `202e63fc` Wait for vfork child to release address-space binding | old vfork fallback only; no address-space release wait |
| 6A/B/C | `d4aac85c`, `503c8889`, `c3fa8431`, `43b2c2a4` | `prepare_image_stack`/ImageStack demand stack and off-task exec convergence were superseded during merge |
| 10 | `2d12e633` SIGCHLD auto-reap / adoption | current wait/reap path does not implement old parent/child event semantics |
| 11 | `aec8bb65` clone exit signals; fork sends SIGCHLD | signal frame/exit wiring differs |
| 12 | `d25e2bff` reset clone exit at exec / wake waiters | missing in current exec |
| 13 | `77393ba5` release locks at final description drop / contended faults | current has new `fs/description.rs` reference not wired; `ExecFiles` planning now restored in task/files.rs |
| 14 | `fb3342f6` diagnostic rollback probes | `task/probe.rs` reference not compiled; 5 failpoints/syscall1099 missing |
| 15 | `78723066` per-task credential snapshots / signal reads | current credential fields are on ProcessControlBlock and not snapshot-protected |
| 16 | `3c818aa5`, `88951713` RV64D and deferred FP context | current trap/fork/exec FP path differs |
| 17 | `37c72e14` dup3/close/trap overhead fixes | verify current equivalents |
| 18 | `8411f625`, `5f63ff4c`, `7c074580`, `aad4270d` | process spawn/teardown/wait optimization + final dual-arch acceptance |

## Suggested order (each gate: build RV64/LA64, host tests, then process test)

1. **G1 base restore / Stage 6** — ImageStack demand-zero VMA and `exec` stack
   preparation on current `MemorySet`; verify `process_fork_abi` first marker
   `image-stack-demand-cow-ok` and `fork_cow`/`mmap_vma` regressions.
2. **G2 Stage 3–5** — caller-context fork, shared address-space binding
   (Arc-backed ProcessMemory with lifetime/COW rules), vfork completion wait.
3. **G3 Stage 10–12** — child event/reap + clone exit signal + exec reset.
4. **G4 Stage 13/17** — final-description lock release and FD/pipe rollback.
5. **G5 Stage 14** — `PROCESS_PROBE=1` field/wiring/counters/5 failpoints;
   run `test_process_probe.sh`.
6. **G6 Stage 15–16,18** — credentials/FP/perf cleanup and final strict tests.

## Guardrails

- Keep Ext4 transaction worker code and J0–J4 validation intact; do not revert
  `323e16ae`/`bd9190e0`/`fc8d71c3` changes.
- Old branch code uses `Mm`/`current_mm`/old `Files` APIs; never copy it
  blindly. Port semantics onto `ProcessMemory` + current `Files` reservation.
- Every stage needs a clean commit and logs; `process_fork_abi` failure marker
  is the driver (first missing marker is `image-stack-demand-cow-ok`).
- Acceptance (not yet met): both `process_fork` and `PROCESS_PROBE=1`
  `process_probe` PASS on current `feat/fs-io-class`, plus no regressions in
  `fork_cow`, `mmap_vma`, `vfs_abi`, `wait_events_host`, `process_fork` and
  Ext4/QoS suites.
