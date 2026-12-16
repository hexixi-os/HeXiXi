#!/usr/bin/env bash
# Exercise fork isolation and the resident-memory fork→exec workload.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

log=${1:-$WORK/fork-cow.log}
arch=${ARCH:-riscv64}
case $arch in
    riscv64)
        target=riscv64gc-unknown-none-elf
        cargo_args=()
        build=(all KERNEL_OUT)
        memory=${QEMU_MEM:-128M}
        platform=(-bios default)
        device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
        ;;
    loongarch64)
        target=loongarch64-unknown-none-softfloat
        cargo_args=("+${LA_TOOLCHAIN:-1.98.1}")
        build=(kernel-la LA_KERNEL_OUT)
        memory=${QEMU_MEM:-256M}
        platform=(-monitor none -nic none)
        device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
        ;;
    *) die "unsupported ARCH: $arch" ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/root" "$(dirname "$log")"

if [ -z "${USER_BIN_DIR:-}" ]; then
    (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "${cargo_args[@]}" build \
        --locked --release --target "$target" --bin fork_cow_test --bin oscomp_runner)
    USER_BIN_DIR="$REPO/user/target/$target/release"
fi
if [ -z "${KERNEL:-}" ]; then
    KERNEL="$tmp/kernel"
    make -C "$REPO" "${build[0]}" "${build[1]}=$KERNEL"
fi
cp "$USER_BIN_DIR/fork_cow_test" "$USER_BIN_DIR/oscomp_runner" "$tmp/root/"
cp "$USER_BIN_DIR/fork_cow_test" "$tmp/root/fork-cow-leaf"
printf './fork_cow_test\n' > "$tmp/root/basic_testcode.sh"
if [ "${FORK_BENCH_ONLY:-0}" = 1 ]; then
    touch "$tmp/root/fork-cow-perf-only"
fi
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$tmp/root" "$tmp/disk.img"

timeout --kill-after=5 "${QEMU_TIMEOUT:-30}" "${QEMU:-qemu-system-$arch}" \
    -machine virt -smp 1 -m "$memory" -nographic "${platform[@]}" -kernel "$KERNEL" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0" \
    -device "$device" \
    < /dev/null > "$log" 2>&1 || die "QEMU 未正常退出（状态 $?），见 $log"

if grep -aiqE 'panic|\[kfault\]|terminating on signal' "$log" || \
   ! grep -aqF "fork-cow arch=$arch" "$log" || \
   ! grep -aqF 'fork-cow-test-ok' "$log" || \
   ! grep -aqF 'Idle process exit with exit_code 0' "$log"; then
    die "fork COW 回归失败，见 $log"
fi
if [ "${FORK_BENCH_ONLY:-0}" != 1 ]; then
    grep -aqF 'fork-cow-clear-tid-ok' "$log" || die "线程退出清零检查失败，见 $log"
    grep -aqF 'fork-cow-isolation-ok' "$log" || die "fork 隔离检查失败，见 $log"
    grep -aqF 'fork-cow-oom-ok' "$log" || die "fork 内存不足回滚检查失败，见 $log"
fi
printf 'fork COW 回归通过，日志 %s\n' "$log"
