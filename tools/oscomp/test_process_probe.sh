#!/usr/bin/env bash
# Fault injection and resource accounting with a dedicated diagnostic init.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

[ "$#" -eq 2 ] || die "usage: $0 <riscv64|loongarch64> <serial-log>"
arch=$1
log=$2
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"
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
    (cd "$REPO/user" && "${cargo[@]}" build --locked --release --target "$target" --bin process_probe)
    USER_BIN_DIR="$REPO/user/target/$target/release"
fi
if [ -z "${KERNEL:-}" ]; then
    make -C "$REPO" "${kernel[@]}" SMP=1 LOCKDEP=1 PROCESS_PROBE=1
    KERNEL="$tmp/kernel"
fi
cp "$USER_BIN_DIR/process_probe" "$tmp/root/initproc"
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"

timeout --kill-after=5 "${QEMU_TIMEOUT:-45}" "${QEMU:-qemu-system-$arch}" \
    -machine virt -smp "${QEMU_SMP:-2}" -nographic -kernel "$KERNEL" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0,readonly=on" "${platform[@]}" \
    < /dev/null > "$log" 2>&1 || die "QEMU did not exit successfully, see $log"

if grep -aqE '\[kernel\] PANIC|Panicked at' "$log" ||
   ! grep -aqF 'process-probe-rollback-ok' "$log" ||
   ! grep -aqF 'Idle process exit with exit_code 0' "$log" ||
   [ "$(grep -acF '[process] cpu=' "$log")" -ne 128 ]; then
    die "Process probe failed, see $log"
fi
for event in install cancel wait spawn exit 'fail id=1' 'fail id=2' 'fail id=3' 'fail id=4' 'fail id=5'; do
    grep -aqF "op=$event " "$log" || die "Missing event $event in $log"
done
printf 'Process probe passed (%s): %s\n' "$arch" "$log"
