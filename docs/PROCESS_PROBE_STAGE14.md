# Process stage 14 — rollback probes

Only PROCESS_PROBE=1 adds the diagnostic syscall (1099, init group only), task
cookies, failpoints and 128-entry ring. Do not ship this test configuration.
The ring lock (level 7) only guards fixed storage; console output is outside it.
Events identify CPU, stable task cookie, current PID/TID, operation, object,
reservation generation or child sequence where applicable, and return/status.
The dump is a bounded diagnostic, not an atomic snapshot during concurrent writes.

Run from the repository with the same toolchains as test_process_fork.sh:

    for a in riscv64 loongarch64; do
      for n in 1 2 4 8; do
        QEMU_SMP=$n bash tools/oscomp/test_process_probe.sh "$a" "/tmp/probe-$a-$n.log"
      done
    done

8/8 boots passed (SMP=1 LOCKDEP=1). In each boot the dedicated init repeats
32 rounds. Force ENOMEM at kernel stack mapping and trap allocation for
private fork, shared VM and thread clone3, and immediately before process
publication for both kinds of fork. Check ECHILD and ESRCH. Fail after the
first pipe reservation, before pair installation, and with room for only one
fd (EMFILE); outputs stay untouched. Reuse fd 3/4 and requested PID 9001,
verify child cannot arm a failure, wait for exit 42, and check wraparound.

Expected counters after each rollback and successful round: two identities
(init and initial process group), one stack, one current Mm context, three
occupied fd slots including reservations, one registry entry and no children.
Allow up to one second for off-CPU recycling. These are specific allocation
and ownership checks, not a general-purpose heap leak detector.
