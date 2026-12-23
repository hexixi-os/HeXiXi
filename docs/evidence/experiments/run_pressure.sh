#!/usr/bin/env bash
# Build the QoS pressure guest, make a fresh EXT4 image and run one QEMU round.
# Usage: run_pressure.sh <tag> <mask> <warmup_ms> <duration_ms> <bg_threads>
#                          <region_mb> <period_us> <mem> <smp> <bps_write>
set -euo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
[ "$#" -eq 10 ] || { echo "usage: $0 tag mask warmup_ms duration_ms bg_threads region_mb period_us mem smp bps_write" >&2; exit 2; }
tag=$1 mask=$2 warmup=$3 duration=$4 bg=$5 region=$6 period=$7 mem=$8 smp=$9 bps=${10}
export PATH="$HOME/.cargo/bin:$PATH"
ARCH=${ARCH:-riscv64}
KERNEL=${KERNEL:-$REPO/../qos-eval/wp1/kernel-rv-smp}
RUNNER=${RUNNER:-$REPO/user/target/riscv64gc-unknown-none-elf/release/oscomp_runner}
CC=${RV64_CC:-riscv64-linux-gnu-gcc}
OUT=${QOS_RAW_DIR:-$REPO/docs/evidence/raw/exp}
mkdir -p "$OUT"
log="$OUT/$tag.log"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root"
"$CC" -static -O2 -Wall -Wextra -Werror -pthread \
    "$REPO/docs/evidence/experiments/qos_pressure.c" -o "$tmp/root/qos_pressure"
[ -f "$RUNNER" ] || { echo "missing runner: $RUNNER" >&2; exit 1; }
cp "$RUNNER" "$tmp/root/oscomp_runner"
stats=${QOS_LATENCY_STATS:-1}
printf '%s %s %s %s %s %s %s\n' "$mask" "$warmup" "$duration" "$bg" "$region" "$period" "$stats" > "$tmp/root/qos_config"
printf './qos_pressure\n' > "$tmp/root/basic_testcode.sh"
truncate -s 128M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
throttle=""
[ "$bps" -gt 0 ] && throttle=",throttling.bps-write=$bps"
tmo=${QOS_TIMEOUT:-$(( (warmup + duration) / 1000 + 90 ))}
set +e
timeout --kill-after=5 "$tmo" qemu-system-riscv64 -machine virt -smp "$smp" -m "$mem" \
    -nographic -bios default -kernel "$KERNEL" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0$throttle" \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
    < /dev/null > "$log" 2>&1
rc=$?
set -e
echo "tag=$tag qemu_exit=$rc log=$log"
if [ $rc -ne 0 ] || [ ! -s "$log" ]; then
    echo "QEMU failed: $tag rc=$rc" >&2
    tail -40 "$log" >&2 || true
    exit 1
fi
if ! grep -aq 'QOS_DONE' "$log" || ! grep -aq 'Idle process exit with exit_code 0' "$log" || grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log"; then
    echo "Guest run failed or panicked: $tag" >&2
    grep -aE 'QOS_ERROR|QOS_SCHED|Panicked|PANIC|QOS_SUMMARY' "$log" | tail -20 >&2 || true
    exit 1
fi
grep -aE '^QOS_CONFIG|^QOS_SCHED|^QOS_SUMMARY|^QOS_DONE' "$log" | tr -d '\r' | tail -12
