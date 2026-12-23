#!/usr/bin/env bash
# 生成"官方布局"的 EXT4 测试盘，用于本地模拟评测机的行为：
#   /basic_testcode.sh        （来自 testsuits/scripts/basic/）
#   /basic/run-all.sh + 各用例
#   /text.txt /mnt /test_echo
#
# 用法: make_official_image.sh [输出目录]
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
WORK=${WORK:-$HOME/oscomp-work}
OUT=${1:-$WORK/official}
T="$WORK/fsroot/target"
SUITE=${SUITE:-$HOME/testsuits}

mkdir -p "$OUT"
rm -f "$OUT/disk.img"
dd if=/dev/zero of="$OUT/disk.img" bs=1M count=64 status=none
mkfs.ext4 -q -F -L OSCOMP "$OUT/disk.img"

CMDS="$OUT/cmds.txt"
: > "$CMDS"
echo "mkdir /basic" >> "$CMDS"

# 用例：官方名字 -> 本地二进制
declare -A MAP=(
  [getpid]=t_getpid [getppid]=t_getppid [uname]=t_uname [times]=t_times
  [sleep]=t_sleep [exit]=t_exit [fork]=t_fork [wait]=t_wait [waitpid]=t_waitpid
  [open]=t_open [read]=t_read [write]=t_write [close]=t_close [dup]=t_dup
  [dup2]=t_dup2 [openat]=t_openat [chdir]=t_chdir [getcwd]=t_getcwd
  [fstat]=t_fstat [mkdir_]=t_mkdir_ [unlink]=t_unlink [mount]=t_mount
  [umount]=t_umount [getdents]=t_getdents [execve]=t_execve [pipe]=t_pipe
  [brk]=t_brk [mmap]=t_mmap [munmap]=t_munmap [gettimeofday]=t_gettimeofday
  [yield]=t_yield [clone]=t_clone
)
for name in "${!MAP[@]}"; do
  src="$T/${MAP[$name]}"
  [ -f "$src" ] && echo "write $src /basic/$name" >> "$CMDS"
done

[ -f "$SUITE/scripts/basic/basic_testcode.sh" ] && \
  echo "write $SUITE/scripts/basic/basic_testcode.sh /basic_testcode.sh" >> "$CMDS"
[ -f "$SUITE/basic/user/src/oscomp/run-all.sh" ] && \
  echo "write $SUITE/basic/user/src/oscomp/run-all.sh /basic/run-all.sh" >> "$CMDS"
[ -f "$SUITE/basic/user/src/oscomp/text.txt" ] && \
  echo "write $SUITE/basic/user/src/oscomp/text.txt /basic/text.txt" >> "$CMDS"

# 运行器与辅助文件
for f in oscomp_runner busybox; do
  [ -f "$T/$f" ] && echo "write $T/$f /$f" >> "$CMDS"
done
# 这些在脚本里是相对 /basic 使用的
for f in test_echo mnt; do
  [ -f "$T/$f" ] && echo "write $T/$f /basic/$f" >> "$CMDS"
done

debugfs -w -f "$CMDS" "$OUT/disk.img" > "$OUT/debugfs.log" 2>&1 || true
echo "image: $OUT/disk.img  files: $(grep -c '^write' "$CMDS")"
