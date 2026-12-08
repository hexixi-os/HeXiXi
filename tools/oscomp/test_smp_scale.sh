#!/usr/bin/env bash
# Run constant-work SMP stress on both architectures and retain each serial log.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

arch=${1:-all}
out=${2:-$WORK/smp-scale}
runs=${SMP_SCALE_RUNS:-3}
cores=${SMP_SCALE_CORES:-"2 4 8"}
[ "$#" -le 2 ] || die "usage: $0 [all|riscv64|loongarch64] [log directory]"
[[ $runs =~ ^[1-9][0-9]*$ ]] || die "SMP_SCALE_RUNS must be a positive integer"
read -r -a counts <<< "$cores"
[ "${#counts[@]}" -gt 0 ] || die "SMP_SCALE_CORES is empty"
for n in "${counts[@]}"; do
    case $n in 2|4|8) ;; *) die "unsupported core count: $n" ;; esac
done
case $arch in
    all) arches=(riscv64 loongarch64) ;;
    riscv64|loongarch64) arches=("$arch") ;;
    *) die "unsupported architecture: $arch" ;;
esac
command -v mkfs.ext4 >/dev/null || die "mkfs.ext4 is required"
command -v python3 >/dev/null || die "python3 is required"
mkdir -p "$out"
out=$(cd "$out" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

run_qemu() {
    python3 - "${QEMU_TIMEOUT:-90}" "$@" <<'PY'
import subprocess
import sys

try:
    sys.exit(subprocess.run(sys.argv[2:], stdin=subprocess.DEVNULL,
                            timeout=float(sys.argv[1])).returncode)
except subprocess.TimeoutExpired:
    print(f"QEMU timed out after {sys.argv[1]} seconds", file=sys.stderr)
    sys.exit(124)
PY
}

failed=0
for arch in "${arches[@]}"; do
    root="$tmp/$arch/root"
    mkdir -p "$root"
    case $arch in
        riscv64)
            cc=${RV64_CC:-riscv64-linux-gnu-gcc}
            kernel=${RV64_KERNEL:-$tmp/kernel-rv}
            if [ -z "${RV64_KERNEL:-}" ]; then
                make -C "$REPO" all SMP=1 KERNEL_OUT="$kernel"
            else
                (cd "$REPO/user" && cargo build --locked --release --bin oscomp_runner)
            fi
            target=riscv64gc-unknown-none-elf
            platform=(-bios default)
            device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
            qemu=${RV64_QEMU:-qemu-system-riscv64}
            ;;
        loongarch64)
            cc=${LA64_CC:-loongarch64-linux-gnu-gcc}
            kernel=${LA64_KERNEL:-$tmp/kernel-la}
            if [ -z "${LA64_KERNEL:-}" ]; then
                make -C "$REPO" kernel-la SMP=1 LA_KERNEL_OUT="$kernel"
            else
                (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "+${LA_TOOLCHAIN:-1.98.1}" \
                    build --locked --release --target loongarch64-unknown-none-softfloat \
                    --bin oscomp_runner)
            fi
            target=loongarch64-unknown-none-softfloat
            platform=(-monitor none -nic none)
            device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
            qemu=${LA64_QEMU:-qemu-system-loongarch64}
            ;;
    esac
    [ -f "$kernel" ] || die "kernel not found: $kernel"
    command -v "$cc" >/dev/null || die "cross compiler not found: $cc"
    command -v "$qemu" >/dev/null || die "QEMU not found: $qemu"
    cp "$REPO/user/target/$target/release/oscomp_runner" "$root/"
    "$cc" -std=c11 -O2 -Wall -Wextra -Werror -static -pthread \
        "$REPO/tools/oscomp/tests/smp_scale.c" -o "$root/smp_scale"
    printf './smp_scale\n' > "$root/basic_testcode.sh"

    disk="$tmp/$arch/disk.img"
    truncate -s 32M "$disk"
    mkfs.ext4 -q -F -b 4096 -d "$root" "$disk"
    for n in "${counts[@]}"; do
        for ((run = 1; run <= runs; ++run)); do
            log="$out/$arch-smp$n-run$run.log"
            if run_qemu "$qemu" -machine virt -smp "$n" -m "${QEMU_MEM:-1G}" \
                -nographic "${platform[@]}" -kernel "$kernel" -no-reboot \
                -drive "file=$disk,if=none,format=raw,id=x0,readonly=on" -device "$device" \
                > "$log" 2>&1 &&
                ! grep -aqE 'PANIC|Panicked at|\[kfault\]' "$log" &&
                grep -aqF 'smp-scale-process-ok ' "$log" &&
                grep -aqF 'smp-scale-pthread-ok ' "$log" &&
                grep -aqF 'smp-scale-shootdown-ok ' "$log" &&
                grep -aqF 'smp-scale-file-fault-ok ' "$log" &&
                grep -aqF 'smp-scale-group-exit-ok ' "$log" &&
                grep -aqF "smp-scale-ok cores=$n " "$log" &&
                grep -aqF 'Idle process exit with exit_code 0' "$log"; then
                printf 'PASS %s smp=%s run=%s %s\n' "$arch" "$n" "$run" "$log"
            else
                printf 'FAIL %s smp=%s run=%s %s\n' "$arch" "$n" "$run" "$log" >&2
                failed=1
            fi
        done
    done
done
exit "$failed"
