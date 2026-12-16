#!/usr/bin/env bash
# Build and boot a small EXT4 fixture that exercises the mmap ABI.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

log=${1:-$WORK/mmap-vma.log}
arch=${ARCH:-riscv64}
case $arch in
    riscv64)
        target=riscv64gc-unknown-none-elf
        cargo_args=()
        build=(all KERNEL_OUT)
        memory=${QEMU_MEM:-256M}
        platform=(-bios default)
        device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
        ;;
    loongarch64)
        target=loongarch64-unknown-none-softfloat
        cargo_args=("+${LA_TOOLCHAIN:-1.98.1}")
        build=(kernel-la LA_KERNEL_OUT)
        memory=${QEMU_MEM:-256M}
        platform=(-monitor none -nic none)
        device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
        ;;
    *) die "unsupported ARCH: $arch" ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"

if [ -z "${USER_BIN_DIR:-}" ]; then
    (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "${cargo_args[@]}" build \
        --locked --release --target "$target" --bin mmap_vma_test --bin oscomp_runner)
    USER_BIN_DIR="$REPO/user/target/$target/release"
fi
if [ -z "${KERNEL:-}" ]; then
    KERNEL="$tmp/kernel"
    make -C "$REPO" "${build[0]}" "${build[1]}=$KERNEL"
fi
cp "$USER_BIN_DIR/mmap_vma_test" "$USER_BIN_DIR/oscomp_runner" "$tmp/root/"
printf './mmap_vma_test\n' > "$tmp/root/basic_testcode.sh"
python3 - "$tmp/root/mmap-fixture.bin" <<'PY'
from pathlib import Path
import sys

Path(sys.argv[1]).write_bytes(b"".join(bytes([value]) * 4096 for value in b"ABCD") + b"E" * 11)
PY
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"

timeout --kill-after=5 "${QEMU_TIMEOUT:-30}" "${QEMU:-qemu-system-$arch}" \
    -machine virt -smp "${QEMU_SMP:-1}" -m "$memory" -nographic "${platform[@]}" -kernel "$KERNEL" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0" \
    -device "$device" \
    < /dev/null > "$log" 2>&1 || die "QEMU 未正常退出（状态 $?），见 $log"

if grep -aiqE 'panic|\[kfault\]|terminating on signal' "$log" || \
   ! grep -aqF "mmap-vma arch=$arch" "$log" || \
   ! grep -aqF 'mmap-vma-restore-ok' "$log" || \
   ! grep -aqF 'mmap-vma-first-fit-ok' "$log" || \
   ! grep -aqF 'mmap-vma-dontneed-range-ok' "$log" || \
   ! grep -aqF 'mmap-vma-clear-tid-ok' "$log" || \
   ! grep -aqF 'mmap-vma-vmlck-ok' "$log" || \
   ! grep -aqF 'mmap-vma-memlock-ok' "$log" || \
   ! grep -aqF 'mmap-vma-map-locked-ok' "$log" || \
   ! grep -aqF 'mmap-vma-populate-ok' "$log" || \
   ! grep -aqF 'mmap-vma-pagemap-ok' "$log" || \
   ! grep -aqF 'mmap-vma-madv-populate-ok' "$log" || \
   ! grep -aqF 'mmap-vma-mlockall-ok' "$log" || \
   ! grep -aqF 'mmap-vma-zero-ok' "$log" || \
   ! grep -aqF 'mmap-vma-leaf-unmap-ok' "$log" || \
   ! grep -aqF 'mmap-vma-test-ok' "$log" || \
   ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
    die "mmap/VMA 回归失败，见 $log"
fi
printf 'mmap/VMA 回归通过，日志 %s\n' "$log"
