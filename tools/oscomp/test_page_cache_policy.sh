#!/usr/bin/env bash
# Run one page-cache workload from a fresh RISC-V boot.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

[ "$#" -eq 2 ] || die "用法: $0 <hot_stride|pressure|mixed32|mixed128|sequential|reuse|revisit|busybox> <串口日志>"
scenario=$1
size=32M
cold_pages=1024
case "$scenario" in
    hot_stride)
        [ "${PAGE_CACHE_FIXED_256:-1}" = 1 ] || die "hot_stride 需要固定 256 页"
        export PAGE_CACHE_FIXED_256=1
        ;;
    pressure)
        [ "${PAGE_CACHE_FIXED_256:-0}" = 0 ] || die "pressure 需要动态容量"
        QEMU_MEM=${QEMU_MEM:-256M}
        [ "$QEMU_MEM" = 256M ] || die "pressure 需要 QEMU_MEM=256M"
        size=112M
        cold_pages=20480
        ;;
    mixed32|mixed128|sequential|reuse|revisit|busybox) ;;
    *) die "未知负载 $scenario" ;;
esac
policy=${PAGE_CACHE_POLICY:-}
case "$policy" in
    ''|none|lru|adaptive) ;;
    *) die "未知页缓存策略 $policy" ;;
esac
log=$2
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"

if [ -z "${USER_BIN_DIR:-}" ]; then
    (cd "$REPO/user" && cargo build --release --bin page_cache_probe --bin oscomp_runner)
    USER_BIN_DIR="$REPO/user/target/riscv64gc-unknown-none-elf/release"
fi
if [ -z "${KERNEL:-}" ]; then
    KERNEL="$tmp/kernel-rv"
    policy=${policy:-lru}
    make -C "$REPO" all KERNEL_OUT="$KERNEL" PAGE_CACHE_POLICY="$policy"
fi
image=${PAGE_CACHE_IMAGE:-$tmp/disk.img}
if [ ! -f "$image" ]; then
    cp "$USER_BIN_DIR/page_cache_probe" "$USER_BIN_DIR/oscomp_runner" "$tmp/root/"
    if [ "$scenario" = busybox ]; then
        [ -f "${PAGE_CACHE_BUSYBOX:-}" ] || die "请用 PAGE_CACHE_BUSYBOX 指定 RISC-V BusyBox ELF"
        cp "$PAGE_CACHE_BUSYBOX" "$tmp/root/page-cache-busybox"
    fi
    printf './page_cache_probe\n' > "$tmp/root/basic_testcode.sh"
    printf '%s\n' "$scenario" > "$tmp/root/scenario"
    python3 - "$tmp/root" "$cold_pages" <<'PY'
from pathlib import Path
import sys

root = Path(sys.argv[1])
for path, pages, marker in [("cold.bin", int(sys.argv[2]), 0x10000), ("hot.bin", 128, 0x20000)]:
    with (root / path).open("wb") as file:
        for page in range(pages):
            file.write((marker + page).to_bytes(4, "little") * 1024)
PY
    truncate -s "$size" "$tmp/disk.img"
    mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
    if [ "$image" != "$tmp/disk.img" ]; then
        mkdir -p "$(dirname "$image")"
        cp -n "$tmp/disk.img" "$image"
    fi
fi

timeout --kill-after=5 "${QEMU_TIMEOUT:-45}" "${QEMU:-qemu-system-riscv64}" \
    -machine virt -smp 1 -m "${QEMU_MEM:-128M}" -nographic -bios default -kernel "$KERNEL" -no-reboot -snapshot \
    -drive "file=${image//,/,,},if=none,format=raw,id=x0" \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
    < /dev/null > "$log" 2>&1 || die "QEMU 未正常退出，见 $log"

if grep -aiqE 'panic|\[kfault\]' "$log" || \
   ! grep -aqE 'Idle process exit with exit_code 0([[:space:]]|$)' "$log"; then
    die "页缓存实验失败，见 $log"
fi
python3 - "$log" "$scenario" "$policy" <<'PY'
import sys

log, scenario, policy = sys.argv[1:]
with open(log, errors="replace") as serial:
    results = [line.strip() for line in serial if line.startswith("page-cache-result ")]
if len(results) != 1:
    sys.exit(f"{log}: expected one page-cache-result")
fields = {}
for token in results[0].split()[1:]:
    key, _, value = token.partition("=")
    if not value or key in fields:
        sys.exit(f"{log}: invalid field {token}")
    fields[key] = value
if fields.get("scenario") != scenario:
    sys.exit(f"{log}: expected scenario={scenario}, got {results[0]}")
actual = fields.get("policy", "").lower()
if actual not in ("none", "lru", "adaptive") or (policy and actual != policy):
    sys.exit(f"{log}: unexpected policy={actual}")
metrics = ("hits misses evictions bypasses refaults resident pinned history "
           "sectors hot_hits hot_misses us capacity endcap")
for key in metrics.split():
    if not fields.get(key, "").isdecimal():
        sys.exit(f"{log}: missing or invalid {key}")
    fields[key] = int(fields[key])
if scenario in ("hot_stride", "pressure"):
    caps = (fields["capacity"], fields["endcap"])
    hits, misses = fields["hot_hits"], fields["hot_misses"]
    if actual == "none" or not fields["evictions"]:
        sys.exit(f"{log}: expected cache evictions")
    if scenario == "hot_stride" and (caps != (256, 256) or (hits, misses) != (384, 0)):
        sys.exit(f"{log}: expected fixed 256 pages and 384 hot hits")
    if scenario == "pressure" and (not all(256 < cap <= 16384 for cap in caps) or hits + misses != 128):
        sys.exit(f"{log}: expected dynamic capacity and 128 hot accesses")
print(results[0])
PY
