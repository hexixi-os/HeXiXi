#!/usr/bin/env bash
# Exercise dynamic sharded page cache, Active/Inactive promotion, multi-core shard reads,
# and low-memory direct reclaim under 128 MiB RAM.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

log=${1:-$WORK/page-cache-reclaim.log}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"

cc=${RV64_CC:-riscv64-linux-gnu-gcc}
kernel=${KERNEL:-$tmp/kernel-rv}
if [ -z "${KERNEL:-}" ]; then
    make -C "$REPO" all SMP=1 KERNEL_OUT="$kernel" PAGE_CACHE_POLICY="${PAGE_CACHE_POLICY:-adaptive}"
else
    (cd "$REPO/user" && cargo build --locked --release --bin oscomp_runner)
fi
cp "$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner" "$tmp/root/"
"$cc" -std=c11 -O2 -Wall -Wextra -Werror -static -pthread \
    "$REPO/tools/oscomp/tests/page_cache_reclaim.c" -o "$tmp/root/page_cache_reclaim"
printf './page_cache_reclaim\n' > "$tmp/root/basic_testcode.sh"
python3 - "$tmp/root/bulk.bin" <<'PY'
import sys
with open(sys.argv[1], "wb") as f:
    for p in range(2048):
        f.write(bytes([p & 0xff]) * 4096)
PY
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"

timeout --kill-after=5 "${QEMU_TIMEOUT:-60}" "${QEMU:-qemu-system-riscv64}" \
    -machine virt -smp "${QEMU_SMP:-4}" -m "${QEMU_MEM:-128M}" -nographic -bios default \
    -kernel "$kernel" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0,readonly=on" \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
    < /dev/null > "$log" 2>&1 || die "QEMU failed, see $log"

if grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log" ||
   ! grep -aqF 'page-cache-reclaim-ok ' "$log" ||
   ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
    die "page-cache-reclaim failed, see $log"
fi
grep -aF 'page-cache-reclaim-ok ' "$log" | tr -d '\r'
