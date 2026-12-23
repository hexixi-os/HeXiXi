#!/usr/bin/env bash
# Long-running per-class scheduler run-queue latency benchmark.
# Boots a fresh kernel N times, runs a mixed Critical/Normal/Background
# workload for BENCH_SECONDS, and aggregates the /proc/sched_latency p99 values.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

arch=${1:-riscv64}
logs=${2:-$WORK/sched-latency-bench}
seconds=${BENCH_SECONDS:-5}
iterations=${BENCH_ITERATIONS:-3}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$logs"

case "$arch" in
    riscv64)
        cc=${RV64_CC:-riscv64-linux-gnu-gcc}
        target=riscv64gc-unknown-none-elf
        platform=(-bios default)
        device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
        (cd "$REPO/user" && cargo build --locked --release --bin oscomp_runner)
        if [ -z "${KERNEL:-}" ]; then
            KERNEL="$tmp/kernel"
            make -C "$REPO" all SMP=1 KERNEL_OUT="$KERNEL"
        fi
        ;;
    loongarch64)
        cc=${LA64_CC:-loongarch64-linux-gnu-gcc}
        target=loongarch64-unknown-none-softfloat
        platform=(-monitor none -nic none)
        device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
        (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "+${LA_TOOLCHAIN:-1.98.1}" \
            build --locked --release --target "$target" --bin oscomp_runner)
        if [ -z "${KERNEL:-}" ]; then
            KERNEL="$tmp/kernel"
            make -C "$REPO" kernel-la SMP=1 LA_KERNEL_OUT="$KERNEL"
        fi
        ;;
    *) die "unsupported ARCH: $arch" ;;
esac
cp "$REPO/user/target/$target/release/oscomp_runner" "$tmp/root/"
"$cc" -std=c11 -O2 -Wall -Wextra -Werror -Wno-unused-function -static \
    -DBENCH_ONLY -DBENCH_SECONDS_DEFAULT="$seconds" \
    "$REPO/tools/oscomp/tests/sched_advanced.c" -o "$tmp/root/sched_latency_bench"
printf './sched_latency_bench\n' > "$tmp/root/basic_testcode.sh"
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"

for iteration in $(seq 1 "$iterations"); do
    log="$logs/$arch-iter$iteration.log"
    timeout --kill-after=5 "${QEMU_TIMEOUT:-90}" "${QEMU:-qemu-system-$arch}" \
        -machine virt -smp 1 -m 1G -nographic "${platform[@]}" -kernel "$KERNEL" -no-reboot \
        -drive "file=$tmp/disk.img,if=none,format=raw,id=x0,readonly=on" -device "$device" \
        < /dev/null > "$log" 2>&1 || die "benchmark boot $iteration failed, see $log"
    if grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log" ||
       ! grep -aqF 'sched-advanced-bench-ok' "$log"; then
        die "benchmark run $iteration failed, see $log"
    fi
done

python3 - "$logs" "$arch" "$iterations" "$seconds" <<'PY'
import statistics
import sys
from pathlib import Path

logs, arch, iterations, seconds = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
classes = ["critical", "normal", "background"]
data = {name: [] for name in classes}
for i in range(1, iterations + 1):
    path = Path(logs) / f"{arch}-iter{i}.log"
    for line in path.read_text(errors="replace").splitlines():
        if not line.startswith("BENCH "):
            continue
        tokens = line.split()
        if len(tokens) < 3:
            continue
        name = tokens[1]
        if name not in classes:
            continue
        fields = dict(token.split("=", 1) for token in tokens[2:])
        data[name].append({k: int(v) for k, v in fields.items() if k in ("count", "sum_ns", "max_ns", "p50_ns", "p90_ns", "p99_ns")})
print(f"sched-latency benchmark: arch={arch} iterations={iterations} seconds={seconds}")
summary = ["class,iterations,p50_median_ns,p90_median_ns,p99_median_ns,p99_max_ns,max_median_ns"]
for name in classes:
    rows = data[name]
    if not rows:
        print(f"{name}: no samples")
        continue
    p50 = statistics.median(r["p50_ns"] for r in rows)
    p90 = statistics.median(r["p90_ns"] for r in rows)
    p99 = statistics.median(r["p99_ns"] for r in rows)
    p99_max = max(r["p99_ns"] for r in rows)
    max_med = statistics.median(r["max_ns"] for r in rows)
    print(f"{name}: p50={p50}ns p90={p90}ns p99_median={p99}ns p99_max={p99_max}ns max_median={max_med}ns")
    summary.append(f"{name},{len(rows)},{p50},{p90},{p99},{p99_max},{max_med}")
Path(logs, "summary.csv").write_text("\n".join(summary) + "\n")
print(f"wrote {Path(logs) / 'summary.csv'}")
PY
