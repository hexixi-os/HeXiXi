#!/usr/bin/env bash
set -uo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
KERNEL=${KERNEL:-$REPO/../qos-eval/wp3/kernel-rv-smp}
OUT=${OUT:-$REPO/docs/evidence/raw/wp3/ioprio}
mkdir -p "$OUT"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root"
riscv64-linux-gnu-gcc -static -O2 -Wall -Wextra -Werror \
  "$REPO/docs/evidence/experiments/ioprio_probe.c" -o "$tmp/root/ioprio_probe" || exit 1
cp "$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner" "$tmp/root/"
printf './ioprio_probe\n' > "$tmp/root/basic_testcode.sh"
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
timeout --kill-after=5 45 qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
  -kernel "$KERNEL" -no-reboot -drive "file=$tmp/disk.img,if=none,format=raw,id=x0" \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$OUT/ioprio_probe.log" 2>&1
rc=$?
echo "qemu_exit=$rc"
grep -aE '^ioprio_|Idle process exit' "$OUT/ioprio_probe.log" | tr -d '\r' | tee "$OUT/summary.txt"
