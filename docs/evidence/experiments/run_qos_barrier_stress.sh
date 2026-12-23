#!/usr/bin/env bash
# Run concurrent same-inode fsync/truncate + sync()/syncfs() barrier stress.
# Usage: run_qos_barrier_stress.sh <tag> [kernel]
set -euo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
tag=${1:?tag}
KERNEL=${2:-${KERNEL:-$REPO/../qos-eval/port/kernel-g1}}
OUT=${QOS_STRESS_DIR:-$REPO/docs/evidence/raw/process-port/g31-stress}
mkdir -p "$OUT"
log="$OUT/$tag.log"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export PATH="$HOME/.cargo/bin:$PATH"
mkdir -p "$tmp/root"
riscv64-linux-gnu-gcc -static -O2 -Wall -Wextra -Werror -pthread \
  "$REPO/docs/evidence/experiments/qos_barrier_stress.c" -o "$tmp/root/qos_barrier_stress"
RUNNER=${RUNNER:-$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner}
[ -f "$RUNNER" ] || { echo "missing oscomp_runner: $RUNNER" >&2; exit 1; }
cp "$RUNNER" "$tmp/root/oscomp_runner"
printf './qos_barrier_stress\n' > "$tmp/root/basic_testcode.sh"
truncate -s 160M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
set +e
timeout --kill-after=5 "${QOS_STRESS_TIMEOUT:-70}" qemu-system-riscv64 \
  -machine virt -smp 2 -m 256M -nographic -bios default -kernel "$KERNEL" -no-reboot \
  -drive "file=$tmp/disk.img,if=none,format=raw,id=x0" \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$log" 2>&1
rc=$?
set -e
echo "tag=$tag qemu_exit=$rc log=$log"
grep -aE 'STRESS_(RESULT|OK|FAIL)|QOS_ERROR|Panic|PANIC|Idle process exit' "$log" | tr -d '\r' | tail -20 || true
[ $rc -eq 0 ] && grep -aq 'STRESS_OK' "$log" && grep -aq 'Idle process exit with exit_code 0' "$log"
