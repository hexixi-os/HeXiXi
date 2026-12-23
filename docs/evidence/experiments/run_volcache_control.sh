#!/usr/bin/env bash
# Positive control for volatile_cache.so: an un-fsynced 512B pwrite exists only
# in the shim's volatile cache and is lost on SIGKILL; without the shim the host
# page cache/file size retains it.
set -uo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
KERNEL=${1:-$REPO/../qos-eval/wp3/kernel-rv-smp}
OUT=${CRASH_OUT_DIR:-$REPO/docs/evidence/raw/wp6/powerloss}
mkdir -p "$OUT"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
gcc -shared -fPIC -O2 -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0 -Wall -Wextra -Werror \
  "$REPO/docs/evidence/experiments/volatile_cache.c" -o "$tmp/volatile_cache.so" -ldl -pthread || exit 1
riscv64-linux-gnu-gcc -static -O2 -Wall -Wextra -Werror "$REPO/docs/evidence/experiments/unsynced_probe.c" -o "$tmp/unsynced_probe" || exit 1
mkdir -p "$tmp/root"
cp "$tmp/unsynced_probe" "$tmp/root/unsynced_probe"
cp "$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner" "$tmp/root/oscomp_runner"
: > "$tmp/root/crash.dat"
printf './unsynced_probe\n' > "$tmp/root/basic_testcode.sh"
truncate -s 128M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
for mode in shim noshim; do
  cp "$tmp/disk.img" "$tmp/$mode.img"
  if [ "$mode" = shim ]; then
    timeout -s KILL 3s env LD_PRELOAD="$tmp/volatile_cache.so" VOLCACHE_FILE="$tmp/$mode.img" \
      qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
      -kernel "$KERNEL" -no-reboot -drive "file=$tmp/$mode.img,if=none,format=raw,id=x0" \
      -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$OUT/control-$mode.log" 2>&1
  else
    timeout -s KILL 3s qemu-system-riscv64 -machine virt -smp 2 -m 256M -nographic -bios default \
      -kernel "$KERNEL" -no-reboot -drive "file=$tmp/$mode.img,if=none,format=raw,id=x0" \
      -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 < /dev/null > "$OUT/control-$mode.log" 2>&1
  fi
  rc=$?
  wrote=$(grep -ac '^UNSYNCED_WROTE' "$OUT/control-$mode.log" || true)
  desc=$(debugfs -R "stat /crash.dat" "$tmp/$mode.img" 2>/dev/null | grep -E 'Size:' | head -1 | tr -d '\r')
  found=$(debugfs -R "cat /crash.dat" "$tmp/$mode.img" 2>/dev/null | grep -ac 'UNSYNCED-TEST' || true)
  echo "mode=$mode kill_rc=$rc wrote=$wrote data_found_after_kill=$found $desc" | tee -a "$OUT/control-summary.txt"
done
