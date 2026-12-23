# Network ABI SMP2 certification

2026-12-23 multi-core Network ABI stress run on current `feat/fs-io-class`
(commit based on the process lock fixes). Kernels were built with `SMP=1`
so the `smp` feature is actually enabled, and run with QEMU `-smp 2`; every
passed log contains both `[smp] hart 0 online` and `[smp] hart 1 online`.

## Script fix

`tools/oscomp/test_net_abi.sh` previously rejected `--smp 2` for LoongArch
and always passed `SMP=1`? (actually omitted the flag) when auto-building the
LA64 kernel.  It now accepts 1 or 2 harts for both architectures, passes the
matching `SMP` build flag to `make kernel-la`, and runs LA64 with the requested
hart count when `all` is selected.

## Runs

Logs and run logs: `docs/evidence/raw/process-port/g33-net-smp/`.

| Architecture | Kernel | Rounds | Result | Extra coverage |
|---|---|---:|---|---|
| RV64 | `make all SMP=1` | 10 | 10/10 `[net-abi] PASS`, idle exit 0 | `--virtio --smp 2`: 10/10 `[net-abi] VIRTIO PASS` host TCP echo |
| LA64 | `make kernel-la SMP=1` | 10 | 10/10 `[net-abi] PASS`, idle exit 0 | `--smp 2`, full socket/unix/epoll/signal ABI; both harts online |
| RV64 | `SMP=1 LOCKDEP=1` | 3 | 3/3 PASS | `--smp 2`, no lockdep order/recursive reports |
| LA64 | `SMP=1 LOCKDEP=1` | 3 | 3/3 PASS | `--smp 2`, no lockdep order/recursive reports |

Kernel hashes and build logs are in the same evidence directory.

### LA64 VirtIO host-echo boundary

`--virtio` on LA64 is not possible in this host's `qemu-system-loongarch64`:
the binary reports `network backend 'user' is not compiled into this binary`.
That is a host QEMU build limitation, not a guest Network ABI failure. LA64
therefore passed the complete loopback socket ABI (`net_abi_test` without the
optional `/net-virtio` host-echo marker) on SMP2; the host TCP echo path was
exercised on RV64.

This is a repeated ABI stress and LOCKDEP run on two active harts, not a
throughput benchmark or a multi-thread socket microbenchmark.
