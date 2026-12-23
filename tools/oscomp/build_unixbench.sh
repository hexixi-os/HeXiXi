#!/usr/bin/env bash
# 构建 riscv64 musl 静态 UnixBench 测试程序（非 PIE）
set -euo pipefail

SUITE=${SUITE:-$HOME/testsuits}
BIN=${TOOLCHAIN:-$HOME/toolchains/riscv64-linux-musl-cross/bin}
CC="$BIN/riscv64-linux-musl-gcc"

mkdir -p "$SUITE/UnixBench/pgms"
cd "$SUITE/UnixBench/src"

build() { # name src...
    local name=$1; shift
    "$CC" -static -no-pie -O2 -w -o "$SUITE/UnixBench/pgms/$name" "$@" -lm
    echo "  built $name"
}

build dhry2reg dhry_1.c dhry_2.c
build syscall syscall.c
build context1 context1.c
build pipe pipe.c
build spawn spawn.c
build execl execl.c
build fstime fstime.c
build looper looper.c
build hanoi hanoi.c
build big big.c

# /bin/true（syscall 用例的 exec 子测试需要）
printf 'int main(void){return 0;}\n' > /tmp/true.c
"$CC" -static -no-pie -O1 -o "$SUITE/UnixBench/pgms/true" /tmp/true.c
echo "done: $(ls "$SUITE/UnixBench/pgms" | wc -l) files"
