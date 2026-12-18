#!/usr/bin/env bash
# SMP creation, filesystem and address-space sharing, vfork, exec handoff and rollback.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

[ "$#" -eq 2 ] || die "usage: $0 <riscv64|loongarch64> <serial-log>"
arch=$1
log=$2
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root/fs-a" "$tmp/root/fs-mount" "$tmp/root/fs-jail/inside" "$(dirname "$log")"
printf jail > "$tmp/root/fs-jail/inside-only"

case "$arch" in
    riscv64)
        target=riscv64gc-unknown-none-elf
        cargo=(cargo)
        kernel=(all "KERNEL_OUT=$tmp/kernel")
        platform=(-m 256M -bios default -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0)
        ;;
    loongarch64)
        target=loongarch64-unknown-none-softfloat
        cargo=(env RUSTC_BOOTSTRAP=user_lib cargo "+${LA_TOOLCHAIN:-1.98.1}")
        kernel=(kernel-la "LA_KERNEL_OUT=$tmp/kernel")
        platform=(-m 1G -monitor none -nic none -device virtio-blk-pci,drive=x0,disable-legacy=on,romfile=)
        ;;
    *) die "unsupported architecture: $arch" ;;
esac
if [ -z "${USER_BIN_DIR:-}" ]; then
    (cd "$REPO/user" && "${cargo[@]}" build --locked --release --target "$target" --bin process_fork_abi --bin oscomp_runner)
    USER_BIN_DIR="$REPO/user/target/$target/release"
fi
if [ -z "${KERNEL:-}" ]; then
    make -C "$REPO" "${kernel[@]}" SMP=1 LOCKDEP=1
    KERNEL="$tmp/kernel"
fi
if [ "${REAP_INIT_ONLY:-0}" = 1 ]; then
    cp "$USER_BIN_DIR/process_fork_abi" "$tmp/root/initproc"
else
    cp "$USER_BIN_DIR/process_fork_abi" "$USER_BIN_DIR/oscomp_runner" "$tmp/root/"
    printf './process_fork_abi\n' > "$tmp/root/basic_testcode.sh"
    printf 'not an executable\n' > "$tmp/root/bad-exec-image"
fi
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"

timeout --kill-after=5 "${QEMU_TIMEOUT:-45}" "${QEMU:-qemu-system-$arch}" \
    -machine virt -smp "${QEMU_SMP:-2}" -nographic -kernel "$KERNEL" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0,readonly=on" "${platform[@]}" \
    < /dev/null > "$log" 2>&1 || die "QEMU did not exit successfully, see $log"

if [ "${REAP_INIT_ONLY:-0}" = 1 ]; then
    if grep -aqE '\[kernel\] PANIC|Panicked at' "$log" ||
       ! grep -aqF 'wait-reap-init-adoption-ok' "$log" ||
       ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
        die "Process reaper adoption regression failed, see $log"
    fi
    printf 'Process reaper adoption passed (%s): %s\n' "$arch" "$log"
    exit 0
fi

if grep -aqE '\[kernel\] PANIC|Panicked at' "$log" ||
   ! grep -aqF 'image-stack-demand-cow-ok' "$log" ||
   ! grep -aqF 'mm-concurrent-cold-copyout-ok' "$log" ||
   ! grep -aqF 'clone-exec-wait-class-ok' "$log" ||
   ! grep -aqF 'clone-exit-signal-abi-ok' "$log" ||
   ! grep -aqF 'clone-exit-validation-abi-ok' "$log" ||
   ! grep -aqF 'fork-leader-with-sibling-abi-ok' "$log" ||
   ! grep -aqF 'fork-nonleader-abi-ok' "$log" ||
   ! grep -aqF 'fs-context-fork-copy-ok' "$log" ||
   ! grep -aqF 'fs-context-cross-group-clone-ok' "$log" ||
   ! grep -aqF 'fs-context-cross-group-clone3-ok' "$log" ||
   ! grep -aqF 'fs-context-private-thread-proc-mount-ok' "$log" ||
   ! grep -aqF 'fs-context-teaching-thread-shared-ok' "$log" ||
   ! grep -aqF 'fs-context-shared-through-exec-ok' "$log" ||
   ! grep -aqF 'sighand-invalid-flags-ok' "$log" ||
   ! grep -aqF 'sighand-cross-group-clone-ok' "$log" ||
   ! grep -aqF 'sighand-cross-group-clone3-ok' "$log" ||
   ! grep -aqF 'fp-fork-switch-signal-ok' "$log" ||
   ! grep -aqF 'fp-exec-reset-ok' "$log" ||
   ! grep -aqF 'sighand-cross-page-ok' "$log" ||
   ! grep -aqF 'sighand-private-copy-clear-ok' "$log" ||
   ! grep -aqF 'sighand-exec-detaches-ok' "$log" ||
   ! grep -aqF 'sighand-atomic-swaps-ok' "$log" ||
   ! grep -aqF 'shared-vm-exit-abi-ok' "$log" ||
   ! grep -aqF 'shared-vm-new-image-abi-ok' "$log" ||
   ! grep -aqF 'shared-vm-parent-survives-exec-abi-ok' "$log" ||
   ! grep -aqF 'vfork-exit-caller-abi-ok' "$log" ||
   ! grep -aqF 'vfork-new-image-abi-ok' "$log" ||
   ! grep -aqF 'vfork-exec-caller-abi-ok' "$log" ||
   ! grep -aqF 'vfork-fast-exit-abi-ok' "$log" ||
   ! grep -aqF 'vfork-kill-caller-abi-ok' "$log" ||
   [ "$(grep -acF 'exec-prepare-rollback-abi-ok' "$log")" -ne 2 ] ||
   [ "$(grep -acF 'exec-credentials-abi-ok' "$log")" -ne 2 ] ||
   [ "$(grep -acF 'exec-new-leader-abi-ok' "$log")" -ne 2 ] ||
   ! grep -aqF 'exec-tgid-handoff-abi-ok' "$log" ||
   ! grep -aqF 'exec-blocked-siblings-abi-ok' "$log" ||
   ! grep -aqF 'exec-vfork-sibling-abi-ok' "$log" ||
   ! grep -aqF 'exec-shared-files-abi-ok' "$log" ||
   [ "$(grep -acF 'exec-one-winner-abi-ok' "$log")" -ne 1 ] ||
   ! grep -aqF 'exec-convergence-races-abi-ok' "$log" ||
   ! grep -aqF 'wait-observe-and-retry-ok' "$log" ||
   ! grep -aqF 'wait-mixed-consumers-ok' "$log" ||
   ! grep -aqF 'wait-job-events-ok' "$log" ||
   ! grep -aqF 'wait-selector-abi-ok' "$log" ||
   ! grep -aqF 'wait-orphan-adoption-ok' "$log" ||
   ! grep -aqF 'usage-sleep-not-charged-ok' "$log" ||
   ! grep -aqF 'usage-exit-snapshot-once-ok' "$log" ||
   ! grep -aqF 'usage-stop-not-reaped-ok' "$log" ||
   ! grep -aqF 'wait-reap-ignore-and-clone-ok' "$log" ||
   ! grep -aqF 'wait-reap-nocldwait-signal-usage-ok' "$log" ||
   ! grep -aqF 'wait-reap-concurrent-waiters-ok' "$log" ||
   ! grep -aqF 'wait-reap-stop-race-ok' "$log" ||
   ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
    die "Process fork ABI regression failed, see $log"
fi
printf 'Process fork ABI passed (%s): %s\n' "$arch" "$log"
