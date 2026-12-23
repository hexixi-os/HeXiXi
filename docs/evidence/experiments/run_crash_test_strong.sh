#!/usr/bin/env bash
# Stronger software write-cache-loss fault injection:
#  - in-place overwrite of a 256-slot file (fsync per record)
#  - concurrent same-inode writers on one 4KiB page (separate slots, fsync)
#  - truncate/shrink metadata with valid prefix records
#  - directory rename metadata + dir fsync (cur replaced atomically)
# Usage: run_crash_test_strong.sh [kernel] [rounds=20] [kill_seconds=8]
set -uo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
KERNEL=${1:-$REPO/../qos-eval/j0/kernel-rv-smp}
ROUNDS=${2:-20}
KILL_SEC=${3:-8}
OUT=${STRONG_OUT_DIR:-$REPO/docs/evidence/raw/j3-strong}
mkdir -p "$OUT"
export PATH="$HOME/.cargo/bin:$PATH"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
gcc -shared -fPIC -O2 -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -Wall -Wextra -Werror \
  "$REPO/docs/evidence/experiments/volatile_cache.c" -o "$tmp/volatile_cache.so" -ldl -pthread || exit 1
riscv64-linux-gnu-gcc -static -O2 -Wall -Wextra -Werror \
  "$REPO/docs/evidence/experiments/strong_crash.c" -o "$tmp/strong_crash" || exit 1
cp "$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner" "$tmp/oscomp_runner"
mkdir -p "$tmp/root/meta"
cp "$tmp/strong_crash" "$tmp/root/strong_crash"
cp "$tmp/oscomp_runner" "$tmp/root/oscomp_runner"
: > "$tmp/root/strong_empty"
: > "$tmp/root/trunc.bin"
truncate -s 131072 "$tmp/root/ovw.bin"
truncate -s 4096 "$tmp/root/conc.bin"
printf './strong_crash\n' > "$tmp/root/basic_testcode.sh"
truncate -s 128M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
pkill -f qemu-system-riscv64 || true
summary="$OUT/summary.txt"
: > "$summary"
for round in $(seq 1 "$ROUNDS"); do
  img="$tmp/strong-$round.img"
  cp "$tmp/disk.img" "$img"
  crashlog="$OUT/strong-r$round-killed.log"
  verifylog="$OUT/strong-r$round-verify.log"
  trace="$OUT/strong-r$round-shim-trace.log"
  : > "$trace"
  timeout -s KILL "${KILL_SEC}s" env LD_PRELOAD="$tmp/volatile_cache.so" \
    VOLCACHE_FILE="$img" VOLCACHE_TRACE="$trace" \
    qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
    -kernel "$KERNEL" -no-reboot -drive "file=$img,if=none,format=raw,id=x0" \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$crashlog" 2>&1
  kill_rc=$?
  timeout 45 qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
    -kernel "$KERNEL" -no-reboot -drive "file=$img,if=none,format=raw,id=x0" \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$verifylog" 2>&1
  verify_rc=$?
  idle=$(tr -d '\r' < "$verifylog" | grep -ac 'Idle process exit with exit_code 0')
  verdict=$(python3 "$REPO/docs/evidence/experiments/strong_crash_verify.py" "$crashlog" "$verifylog")
  vrc=$?
  e2fsck_out="$OUT/strong-r$round-e2fsck.log"
  cp "$img" "$tmp/e2fsck-$round.img"
  e2fsck -fy "$tmp/e2fsck-$round.img" > "$e2fsck_out" 2>&1
  fsck_rc=$?
  fsck_clean=0
  if [ "$fsck_rc" -eq 0 ]; then
    fsck_clean=1
  elif [ "$fsck_rc" -eq 1 ]; then
    # The repair pass fixed recoverable crash garbage (e.g. orphan/deleted
    # inode after kill during reclaim, or extent-tree compaction).  Require a
    # second read-only pass to report a completely clean filesystem.
    if e2fsck -fn "$tmp/e2fsck-$round.img" > "$OUT/strong-r$round-e2fsck2.log" 2>&1; then
      fsck_clean=1
    fi
  fi
  status=FAIL
  if [ "$kill_rc" -ne 0 ] && [ "$verify_rc" -eq 0 ] && [ "$idle" -ge 1 ] && [ "$vrc" -eq 0 ] && [ "$fsck_clean" -eq 1 ]; then
    status=PASS
  fi
  echo "round=$round kill_rc=$kill_rc verify_rc=$verify_rc idle=$idle e2fsck_rc=$fsck_rc clean_after_fsck=$fsck_clean $verdict $status" | tee -a "$summary"
  if [ "$status" = FAIL ]; then
    cp "$img" "$OUT/strong-r$round-FAILED.img"
    cp "$crashlog" "$OUT/strong-r$round-FAILED-killed.log"
    cp "$verifylog" "$OUT/strong-r$round-FAILED-verify.log"
    echo "FAILED_IMAGE_PRESERVED=$OUT/strong-r$round-FAILED.img"
  fi
done
cat "$summary"
grep -q 'FAIL' "$summary" && exit 1 || exit 0
