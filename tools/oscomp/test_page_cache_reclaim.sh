#!/usr/bin/env bash
# Exercise dynamic sharded page cache, Active/Inactive promotion, multi-core shard reads,
# and low-memory direct reclaim on RV64 (128 MiB) and LA64 (256 MiB).
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

log=${1:-$WORK/page-cache-reclaim.log}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"

case ${ARCH:-riscv64} in
    riscv64)
        cc=${RV64_CC:-riscv64-linux-gnu-gcc}
        target=riscv64gc-unknown-none-elf
        kernel=${KERNEL:-$tmp/kernel-rv}
        qemu=${QEMU:-qemu-system-riscv64}
        memory=${QEMU_MEM:-128M}
        platform=(-bios default)
        device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
        if [ -z "${KERNEL:-}" ]; then
            make -C "$REPO" all SMP=1 KERNEL_OUT="$kernel" PAGE_CACHE_POLICY="${PAGE_CACHE_POLICY:-adaptive}"
        else
            (cd "$REPO/user" && cargo build --locked --release --bin oscomp_runner)
        fi
        ;;
    loongarch64)
        cc=${LA64_CC:-loongarch64-linux-gnu-gcc}
        target=loongarch64-unknown-none-softfloat
        kernel=${KERNEL:-$tmp/kernel-la}
        qemu=${QEMU:-qemu-system-loongarch64}
        # LA64 currently uses a fixed 255 MiB physical RAM limit at boot.
        memory=${QEMU_MEM:-256M}
        platform=(-monitor none -nic none)
        device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
        if [ -z "${KERNEL:-}" ]; then
            make -C "$REPO" kernel-la SMP=1 LA_KERNEL_OUT="$kernel"
        else
            (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "+${LA_TOOLCHAIN:-1.98.1}" \
                build --locked --release --target "$target" --bin oscomp_runner)
        fi
        ;;
    *) die "unsupported architecture: $ARCH" ;;
esac
cp "$REPO/user/target/$target/release/oscomp_runner" "$tmp/root/"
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

timeout --kill-after=5 "${QEMU_TIMEOUT:-60}" "$qemu" \
    -machine virt -smp "${QEMU_SMP:-4}" -m "$memory" -nographic "${platform[@]}" \
    -kernel "$kernel" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0,readonly=on" \
    -device "$device" \
    < /dev/null > "$log" 2>&1 || die "QEMU failed, see $log"

if grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log" ||
   ! grep -aqF 'page-cache-reclaim-ok ' "$log" ||
   ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
    die "page-cache-reclaim failed, see $log"
fi
grep -aF 'page-cache-reclaim-ok ' "$log" | tr -d '\r'
