#!/usr/bin/env bash
# Run one LoongArch64 pressure round using the Rust user_lib workload.
# Usage: run_pressure_la64.sh tag mask warmup_ms duration_ms bg region_mb period_us mem smp bps
set -euo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
[ "$#" -eq 10 ] || { echo "usage: $0 tag mask warmup duration bg region period mem smp bps" >&2; exit 2; }
tag=$1 mask=$2 warmup=$3 duration=$4 bg=$5 region=$6 period=$7 mem=$8 smp=$9 bps=${10}
KERNEL=${KERNEL:-$REPO/../qos-eval/wp3/kernel-la}
TARGET_DIR=${LA64_USER_TARGET:-$REPO/user/target/loongarch64-unknown-none-softfloat/release}
OUT=${QOS_RAW_DIR:-$REPO/docs/evidence/raw/exp}
mkdir -p "$OUT"
log="$OUT/$tag.log"
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root"
cp "$TARGET_DIR/qos_pressure_rs" "$tmp/root/qos_pressure"
cp "$TARGET_DIR/oscomp_runner" "$tmp/root/oscomp_runner"
printf '%s %s %s %s %s %s 1\n' "$mask" "$warmup" "$duration" "$bg" "$region" "$period" > "$tmp/root/qos_config"
printf './qos_pressure\n' > "$tmp/root/basic_testcode.sh"
truncate -s 128M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"
throttle=""
[ "$bps" -gt 0 ] && throttle=",throttling.bps-write=$bps"
tmo=${QOS_TIMEOUT:-$(( (warmup + duration) / 1000 + 120 ))}
set +e
timeout --kill-after=5 "$tmo" qemu-system-loongarch64 -machine virt -smp "$smp" -m "$mem" -nographic \
  -monitor none -nic none -kernel "$KERNEL" -no-reboot \
  -drive "file=$tmp/disk.img,if=none,format=raw,id=x0$throttle" \
  -device virtio-blk-pci,drive=x0,disable-legacy=on,romfile= \
  < /dev/null > "$log" 2>&1
rc=$?
set -e
echo "tag=$tag qemu_exit=$rc log=$log"
[ $rc -eq 0 ] && [ -s "$log" ] || { tail -40 "$log" >&2; exit 1; }
if ! grep -aq 'QOS_DONE' "$log" || ! grep -aq 'Idle process exit with exit_code 0' "$log" || grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log"; then
  echo "LA64 guest failed: $tag" >&2
  grep -aE 'QOS_ERROR|QOS_SUMMARY|Panicked|QOS_DONE' "$log" | tail -15 >&2 || true
  exit 1
fi
grep -aE '^QOS_CONFIG|^QOS_SUMMARY|^QOS_DONE' "$log" | tr -d '\r' | tail -8
