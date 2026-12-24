# Process lifecycle Stage 3–18 port to ProcessMemory

Final status: RV64 and LA64 `process_fork_abi` pass; RV64 `PROCESS_PROBE=1
process_probe` passes; `fork_cow` and `mmap_vma` pass on RV64.

## Commits

- `e8bd096f` Stage 6 ImageStack demand stack
- `2d2cbdd9` Stage 11/12 clone exit signals and reset
- `7ffb7079` Stage 3 fork from calling thread
- `ca6b4356` Stage 4 Arc-backed shared address space
- `7064d87c` shared-MM exit does not recycle parent address space
- `13041e26` Stage 6A reversible exec validation
- `90986252` Stage 6B/C exec convergence and address-space detach
- `7cdbeb0f` Stage 5 vfork completion wait
- `bf316a5e`, `3c204474` Stage 15 per-task credentials and permission compatibility
- `d12ab3e6`, `91be097e`, `fbfcf9ba` Stage 6C blocked-sibling retirement
- `61881e46` Stage 10 SIGCHLD auto-reap/adoption
- `8c67c72f` Stage 14 process_probe diagnostic failpoints
- `8bcf96e2` final RV64 logs
- `94450666`, `fdb6f210`, `a1162101` LA64 trap-slot support and lazy trap page mapping

## Evidence

- `docs/evidence/raw/process-port/g16-autoreap/`: RV64 complete process_fork pass
- `docs/evidence/raw/process-port/g17-probe/`: RV64 PROCESS_PROBE=1 pass
- `docs/evidence/raw/process-port/g18-final-rv/`: RV64 fork/mmap/process_fork pass
- `docs/evidence/raw/process-port/g20-la-shared-trap/` and `g21-la-final/`: LA64
  shared trap-slot progress and complete process_fork pass

## Follow-up hardening

- LA64 fork_cow, mmap_vma, PROCESS_PROBE=1 process_probe and process_fork_abi
  all pass (logs in `g22-la-full/` and `g24-final/`).
- LA64 shared trap slots now come from a recyclable pool; exec launch-TID trap
  pages are kept out of that pool.
- Parked exec siblings are re-enqueued through a kernel retire trampoline that
  executes the normal exit path (groups/files/TID cleanup + PostSwitch recycle)
  instead of dropping the TCB from another CPU.
- Per-task Credentials is now the single credential source: legacy
  ProcessControlBlockInner uid/gid/caps/groups fields and leader update mirror
  were removed; permission checks read current_credentials() or leader_cred.
- At the g22–g27 port/hardening stage, the broad LA64 filesystem/QoS matrix
  beyond the process-focused suites had not yet been rerun. The later g28 run
  below adds a three-round LA64 QoS ablation pilot; it does not replace the
  earlier process-only scope.

## Representative cross-subsystem regressions (current HEAD)

- VFS ABI: RV64 PASS, LA64 PASS
- Network ABI: RV64 **SMP2 10/10 PASS** including host VirtIO TCP echo 10/10;
  LA64 **SMP2 10/10 PASS** (loopback socket ABI; host `qemu-system-loongarch64`
  lacks `-netdev user` so no host echo); SMP2 LOCKDEP 3/3 PASS on both
  architectures, no lockdep reports. Logs: `docs/evidence/raw/process-port/g33-net-smp/`.
- Ext4 host probe (queue bounds, priority, barrier, wakeup, extent/sparse): PASS
- fs-latency RV64 (fsync/page-cache/dirty throttle probe): PASS
- Page-cache reclaim RV64: PASS
- Logs: docs/evidence/raw/process-port/g27-vfs-net-ext4-rep/
- At the g27 stage these were representative current-HEAD regressions; the full
  QoS pressure/ablation matrix was rerun later on the same code snapshot and
  is recorded below (g28). Strong fault-injection durability certification on
  the final snapshot is still pending and remains bound to the earlier J3/J4
  dedicated kernel.

## Full QoS matrices rerun (current HEAD)

- RV64 current kernel vs wp3 baseline: 5 interleaved rounds x A0/A4/A1 = 30 QEMU runs, all successful after one A1 timer-retry. Results: `docs/evidence/results/port-rv-final/`, `port-rv-base/`.
- LA64 current kernel: 3 interleaved rounds x A0/A4/A1 = 9 QEMU runs, all rc=0. Results: `docs/evidence/results/port-la64-final/`.
- RV64 final A1 Critical fsync p50=11487.1us, p99=17983.4us, background throughput 4.61 MiB/s; final A0 p99=24229.4us, A4 p99=25229.6us. Baseline A1 p50=11599.8us, p99=51691.3us (with outliers), throughput 9.18 MiB/s.
- LA64 final A1 p50=5940.6us, p99=8433.9us, throughput 4.96 MiB/s; A0/A4 p99=24617.2/30501.6us.
- Raw logs, run logs and parsed summaries: `docs/evidence/raw/process-port/g28-full-matrix/`.
- Note: the first RV64 `port-rv-final-a1-r1` attempt hit QOS_TIMEOUT=110s under a transient slow run and was rerun with timeout 180s; the successful rerun was used for the parsed matrix.

## G29 QoS tradeoff follow-up (supersedes g28 performance numbers)

To recover the g28 A1 background throughput loss without giving up its tail-latency
advantage, the follow-up kernel raises the Background dirty allowance to the full
non-critical budget (56 MiB, preserving the 8 MiB Critical reserve), reduces the
active Ext4 eviction job from 4 to 2 pages, and skips the inode-table read/rewrite
when an in-place data overwrite leaves inode metadata unchanged.  A new
`ext4_flush_job_wait` latency counter exposes the remaining Ext4 owner-queue wait.

- RV64 5 interleaved rounds x A0/A4/A1 = 15 QEMU runs, all rc=0 and no timeouts:
  A0 p50/p99 = 9370.2/20318.2 us, throughput 13.51 MiB/s;
  A4 p50/p99 = 9019.5/20767.2 us, throughput 13.52 MiB/s;
  A1 p50/p99 = **8510.7/14860.5 us**, throughput **12.12 MiB/s**.
- Versus g28 A1: p50 11487.1 -> 8510.7 us (-25.9%), p99 17983.4 -> 14860.5 us
  (-17.4%), background throughput 4.61 -> 12.12 MiB/s (+162.9%); the throughput
  penalty versus A0/A4 shrinks from 66.7% to 10.3%/10.4%.
- RV64 regressions: VFS ABI PASS, fs_latency PASS, page_cache_reclaim PASS, host
  ext4_probe PASS (including updated dirty-quota expectations).
- LA64 same-code 3-round pilot: 9/9 QEMU rc=0; A1 p50/p99 = 5754.0/12313.8 us,
  throughput 12.57 MiB/s versus A0 8275.6/21310.2 us at 14.18 MiB/s and A4
  10985.2/16312.1 us at 14.14 MiB/s. This is a 3-round, n<301 directional pilot;
  its A1 p99 is worse than the older LA64 snapshot (8.43 ms), so it is not claimed
  as an absolute LA64 p99 improvement.
- Results: `docs/evidence/results/port-rv-g29/`, `docs/evidence/results/port-la64-g29/`.
  Raw logs and regressions: `docs/evidence/raw/process-port/g29-qos-tradeoff/`.
  Full mechanism/limits/reproduction: `docs/evidence/G29_QOS_TRADEOFF_REPORT.md`.

## G30 inline critical fsync fast path (supersedes g29 performance numbers)

g30 adds a bounded metadata-stable in-place data fast path for Critical fsync:
when the full dirty/fsync-priority QoS layer is enabled and no older job/barrier
touches the inode, a Critical full-page overwrite of an already mapped block
inside the current EOF writes data directly in the submitting task and does not
wait behind background Ext4 `EvictPages` jobs. Ineligible shapes fall back to
the original transaction owner before any write. The transaction queue reserves
an `inline_active` marker so worker job selection and fast device barriers stay
ordered; g30 also writes only changed sectors of allocation bitmaps and fixes a
batched full-page EOF publication bug found by the new host probe.

- RV64 5 interleaved rounds x A0/A4/A1: 15 valid QEMU runs, all A1 rounds passed
  first attempt; one A4 round hit the pre-existing boot hang before measurement
  and was rerun successfully with a 240 s timeout (failed log archived).
- A0 p50/p99 = 9786.8/21928.8 us at 13.49 MiB/s; A4 = 9312.7/21223.1 us at
  13.49 MiB/s; **A1 = 5051.5/7728.2 us at 12.14 MiB/s**.
- A1 vs A0/A4: p50 -48.4%/-45.8%, p99 -64.8%/-63.6%, p999 -49.5%/-49.8%,
  max -43.4%/-56.1%; background throughput penalty 10.0%/10.0%.
- Versus g29 A1: p50 8510.7 -> 5051.5 us (-40.6%), p99 14860.5 -> 7728.2 us
  (-48.0%), throughput 12.12 -> 12.14 MiB/s (flat); readback probe proves the
  inline path persists 4096 bytes across a remount.
- Cost: A1 Normal fsync p50 12865.8 us versus g29 10470.9 us (+22.9%) because
  inline Critical reserves the transaction selector while active; Normal p99 is
  still below A0/A4. This is a Critical-priority tradeoff, not a universal win.
- RV64 regressions: VFS ABI PASS, fs_latency PASS, page_cache_reclaim PASS
  (one transient pre-program boot timeout rerun), host ext4_probe PASS including
  the new inline persistence and EOF tests.
- LA64 same-code 3-round pilot: 9/9 rc=0; A1 p50/p99 4554.0/16534.8 us at
  12.92 MiB/s vs A0 7911.8/16610.8 at 14.50 and A4 11173.3/37754.9 at 14.42.
  LA64 p99 is essentially tied with A0 with a high-variance outlier, so no
  absolute LA64 p99 improvement is claimed.
- Results: `docs/evidence/results/port-rv-g30/`, `docs/evidence/results/port-la64-g30/`.
  Raw logs/regressions: `docs/evidence/raw/process-port/g30-qos-inline-priority/`.
  Details: `docs/evidence/G30_QOS_INLINE_REPORT.md`.

## G31 true-SMP correction, latency/stability validation (supersedes g29/g30 SMP labels)

- **Erratum:** g29/g30 matrices used a build helper with `make all SMP=2`, but
  `os/Makefile` enables the `smp` feature only for `SMP=1`. Those measurements
  were actually UP on `-smp 2`; internal ablation comparisons remain valid as UP
  data, but their SMP=2 label is withdrawn.
- **Boot hang root cause:** all 11 affected runs had OpenSBI `Boot HART ID=1`
  (only one active kernel hart), vs 81 completed runs with ID=0. With the `smp`
  feature enabled, hart 0 comes online even when boot hart is 1; all 4 boot-hart1
  runs in the validation matrix completed, then final matrix 15/15 completed.
- **g31 changes:** dirty-sector masks let inline Critical write only changed
  512 B sectors; inline attempt/success/busy/shape counters added to `/proc/io_qos`;
  host probe now checks full-page and partial-sector inline persistence plus
  fallback shapes (tail<4K, sparse hole, >8 dirty pages); new
  `qos_barrier_stress.c` races same-inode fsync/truncate with sync()/syncfs().
- **Final RV64 true-SMP matrix (5 rounds x A0/A4/A1, 15/15 OK):**
  A0 p50/p99 = 8034.4/19094.0 us, Normal p50 9210.4 us, 13.91 MiB/s;
  A4 7973.4/18920.5 us, Normal 8763.7 us, 13.90 MiB/s;
  A1 **4754.5/7432.1 us**, Normal **9987.8 us**, **12.50 MiB/s**.
  A1 vs A0/A4: p50 -40.8%/-40.4%, p99 -61.1%/-60.7%, throughput -10.1%.
  The explicit absolute targets (Critical p50~5 ms, p99~8 ms, throughput>=12,
  Normal p50<=11.5 ms) are met, but after the SMP correction A0 Normal p50 is
  9.21 ms, so A1 Normal is still 8.4%/14.0% above A0/A4.
- **Inline coverage:** A1 inline attempts/success 307-308 per round, zero busy
  or shape fallbacks on the standard shape; A0/A4 attempts 0. Ineligible host
  shapes return false before write and persist via transaction fallback.
- **Long run (30 s, 3 A1 + 1 A0):** A1 Critical p50 4801.7 us, p99 10324.2 us
  (one round outlier 20656.6), Normal p50 8509.7 us, but steady background
  throughput only 6.57 MiB/s (vs A0 12.20): the 5 s throughput cannot be
  extrapolated to long-run.
- **Strong fault injection on final g31 kernel:** 20/20 PASS (volatile-cache
  LD_PRELOAD, concurrent same-inode writers/truncate/rename, SIGKILL 8 s,
  reboot verify + e2fsck clean). Barrier stress recorded 3/3 `STRESS_OK`, errors=0,
  verify=1 before shutdown; this only checks the program-side run, not post-shutdown
  correctness. See `EXT4_BARRIER_SMP_REPORT.md` for strict verification.
- Results: `docs/evidence/results/port-rv-g31/`, `docs/evidence/results/port-rv-g31-long/`.
  Raw evidence: `docs/evidence/raw/process-port/g31-smp-boot-and-stress/`.
  Details: `docs/evidence/G31_QOS_SMP_REPORT.md`.
- **LA64 true-SMP pilot (g31):** rebuilt with `make kernel-la SMP=1`, QEMU
  `-smp 2`, 3 rounds x A0/A4/A1 = 9/9 rc=0 with both harts online.
  A1 p50/p99 = 5055.1/9890.7 us, Normal p50 8671.9 us, 13.12 MiB/s;
  A0 6666.6/13857.2 us at 14.57 MiB/s; A4 7216.3/14421.8 us at 14.56.
  A1 p50 -24.2%/-30.0%, p99 -28.6%/-31.4% vs A0/A4, throughput -10.0%/-9.9%.
  Raw: `docs/evidence/raw/process-port/g31-smp-boot-and-stress/la64-final/`;
  parsed: `docs/evidence/results/port-la64-g31/`. Still a 3-round n<700 pilot.

## g34: LA64 fs latency and page-cache reclaim cells

- LA64 `tools/oscomp/test_fs_latency.sh`: PASS with QEMU `-smp 2` (kernel built
  `make kernel-la SMP=1`), output `fs-latency-ok`.
- LA64 `tools/oscomp/test_page_cache_reclaim.sh`: PASS with QEMU `-smp 4`,
  output `page-cache-reclaim-ok`.
- Logs: `docs/evidence/raw/process-port/g34-fs-la64/`.
