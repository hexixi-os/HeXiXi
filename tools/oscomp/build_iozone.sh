#!/usr/bin/env bash
# 构建 riscv64 musl 静态 iozone（非 PIE）并生成官方布局的 EXT4 测试盘
set -euo pipefail

SUITE=${SUITE:-$HOME/testsuits}
BIN=${TOOLCHAIN:-$HOME/toolchains/riscv64-linux-musl-cross/bin}
WORK=${WORK:-$HOME/oscomp-work}
OUT=${1:-$WORK/iozone}

cd "$SUITE/iozone"
make -s clean >/dev/null 2>&1 || true
make -j"$(nproc)" CC="$BIN/riscv64-linux-musl-gcc -static -no-pie" linux
echo "built iozone: $(ls -l iozone | awk '{print $5}') bytes"

mkdir -p "$OUT"
rm -f "$OUT/disk.img"
dd if=/dev/zero of="$OUT/disk.img" bs=1M count=64 status=none
mkfs.ext4 -q -F -L IOZONE "$OUT/disk.img"

CMDS="$OUT/cmds.txt"
: > "$CMDS"
echo "write $SUITE/scripts/iozone/iozone_testcode.sh /iozone_testcode.sh" >> "$CMDS"
echo "write $SUITE/iozone/iozone /iozone" >> "$CMDS"
echo "write $SUITE/busybox/busybox /busybox" >> "$CMDS"
echo "write $WORK/fsroot/target/oscomp_runner /oscomp_runner" >> "$CMDS"
debugfs -w -f "$CMDS" "$OUT/disk.img" > "$OUT/debugfs.log" 2>&1 || true
echo "image: $OUT/disk.img"
