#!/usr/bin/env bash
# Abrupt-kill fsync durability probe (QEMU SIGKILL + reboot on same raw disk).
# NOTE: this is not a true power-loss test (host page cache is not discarded).
# Usage: run_crash_test.sh [kernel] [rounds=3] [kill_seconds=8]
set -uo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
KERNEL=${1:-$REPO/../qos-eval/wp3/kernel-rv-smp}
ROUNDS=${2:-3}
KILL_SEC=${3:-8}
OUT=${CRASH_OUT_DIR:-$REPO/docs/evidence/raw/wp3/crash}
mkdir -p "$OUT"
export PATH="$HOME/.cargo/bin:$PATH"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
CC=${RV64_CC:-riscv64-linux-gnu-gcc}
"$CC" -static -O2 -Wall -Wextra -Werror "$REPO/docs/evidence/experiments/fsync_crash.c" -o "$tmp/fsync_crash" || exit 1
cp "$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner" "$tmp/oscomp_runner"
chmod +x "$tmp/fsync_crash" "$tmp/oscomp_runner"
mkdir -p "$tmp/root"
cp "$tmp/fsync_crash" "$tmp/root/fsync_crash"
cp "$tmp/oscomp_runner" "$tmp/root/oscomp_runner"
printf './fsync_crash\n' > "$tmp/root/basic_testcode.sh"
truncate -s 128M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
pkill -f qemu-system-riscv64 || true
summary="$OUT/summary.txt"
: > "$summary"
for round in $(seq 1 "$ROUNDS"); do
  img="$tmp/crash-$round.img"
  cp "$tmp/disk.img" "$img"
  crashlog="$OUT/crash-r$round-killed.log"
  verifylog="$OUT/crash-r$round-verify.log"
  timeout -s KILL "${KILL_SEC}s" qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
      -kernel "$KERNEL" -no-reboot -drive "file=$img,if=none,format=raw,id=x0" \
      -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$crashlog" 2>&1
  kill_rc=$?
  acked=$(tr -d '\r' < "$crashlog" | grep -a '^CRASH_ACK seq=' | sed 's/.*seq=//' | tail -1)
  acked_n=$(tr -d '\r' < "$crashlog" | grep -ac '^CRASH_ACK seq=')
  cp "$img" "$tmp/e2fsck-$round.img"
  e2fsck -fy "$tmp/e2fsck-$round.img" > "$OUT/crash-r$round-e2fsck.log" 2>&1
  fsck_rc=$?
  timeout 45 qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
      -kernel "$KERNEL" -no-reboot -drive "file=$img,if=none,format=raw,id=x0" \
      -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$verifylog" 2>&1
  verify_rc=$?
  verify_line=$(tr -d '\r' < "$verifylog" | grep -a '^CRASH_VERIFY' | tail -1)
  idle=$(tr -d '\r' < "$verifylog" | grep -ac 'Idle process exit with exit_code 0')
  valid=$(printf '%s\n' "$verify_line" | sed -n 's/.*valid=\([0-9][0-9]*\).*/\1/p')
  acked=${acked:-0}; valid=${valid:-0}
  status=FAIL
  if [ "$kill_rc" -ne 0 ] && [ "$acked_n" -gt 0 ] && [ "$verify_rc" -eq 0 ] && [ "$idle" -ge 1 ] && [ "$valid" -ge "$acked" ]; then status=PASS; fi
  echo "round=$round kill_rc=$kill_rc acked_count=$acked_n acked_max=$acked verified_valid=$valid e2fsck_rc=$fsck_rc verify_rc=$verify_rc $status" | tee -a "$summary"
  echo "  $verify_line" >> "$summary"
done
cat "$summary"
grep -q 'FAIL' "$summary" && exit 1 || exit 0
