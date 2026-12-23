#!/usr/bin/env bash
# Exercise filesystem wait-latency histograms (/proc/fs_latency):
# block-queue waits, page-cache loads, fsync and dirty throttling.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

log=${1:-$WORK/fs-latency.log}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"
arch=${ARCH:-riscv64}
case $arch in
    riscv64)
        cc=${RV64_CC:-riscv64-linux-gnu-gcc}
        target=riscv64gc-unknown-none-elf
        platform=(-bios default)
        device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
        (cd "$REPO/user" && cargo build --locked --release --bin oscomp_runner)
        if [ -z "${KERNEL:-}" ]; then
            KERNEL="$tmp/kernel"
            make -C "$REPO" all SMP=1 KERNEL_OUT="$KERNEL"
        fi
        ;;
    loongarch64)
        cc=${LA64_CC:-loongarch64-linux-gnu-gcc}
        target=loongarch64-unknown-none-softfloat
        platform=(-monitor none -nic none)
        device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
        (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "+${LA_TOOLCHAIN:-1.98.1}" \
            build --locked --release --target "$target" --bin oscomp_runner)
        if [ -z "${KERNEL:-}" ]; then
            KERNEL="$tmp/kernel"
            make -C "$REPO" kernel-la SMP=1 LA_KERNEL_OUT="$KERNEL"
        fi
        ;;
    *) die "unsupported ARCH: $arch" ;;
esac
cp "$REPO/user/target/$target/release/oscomp_runner" "$tmp/root/"
"$cc" -std=c11 -O2 -Wall -Wextra -Werror -static \
    "$REPO/tools/oscomp/tests/fs_latency.c" -o "$tmp/root/fs_latency"
printf './fs_latency\n' > "$tmp/root/basic_testcode.sh"
# 512 KiB fixture with a non-zero pattern so every page is a real cache miss.
python3 - "$tmp/root" <<'PY'
from pathlib import Path
import sys

root = Path(sys.argv[1])
page = bytes(range(256)) * 16
with (root / "latency.bin").open("wb") as file:
    for _ in range(128):
        file.write(page)
PY
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
# The test creates /fsync_probe and fsyncs it, so the image must stay writable.
timeout --kill-after=5 "${QEMU_TIMEOUT:-90}" "${QEMU:-qemu-system-$arch}" \
    -machine virt -smp "${QEMU_SMP:-1}" -m 1G -nographic "${platform[@]}" -kernel "$KERNEL" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0" -device "$device" \
    < /dev/null > "$log" 2>&1 || die "QEMU did not exit successfully, see $log"
if grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log" ||
   ! grep -aqF 'fs-latency-ok' "$log" ||
   ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
    die "fs latency regression failed, see $log"
fi
grep -aF 'fs-latency' "$log" | tr -d '\r'
printf 'fs-latency-ok (%s) %s\n' "$arch" "$log"
