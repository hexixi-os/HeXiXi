# 开发与测试指南

## 1. 启动流程与内核模块

QEMU 加载 OpenSBI（RISC-V64）或直接加载 ELF（LoongArch64）后进入 `rust_main`（`os/src/main.rs`）：

1. 解析 DTB（RISC-V64）或 `fw_cfg`/内存布局（LoongArch64），初始化内核堆与物理页帧分配器。
2. 初始化陷阱、时钟与（启用 `SMP=1` 时的）从核启动。
3. 探测根块设备：EXT4 官方盘启动内嵌 `oscomp_runner`，平铺盘加载根目录 runner，easy-fs 盘按 `run_tests` 或 `initproc` 启动。
4. 初始化运行时目录、网络栈并进入调度；首个进程以 0 退出后执行平台关机。

### `os/src/` 目录一览

| 模块 | 职责 |
|---|---|
| `boards/` | QEMU `virt` 板级常量与退出句柄（`qemu.rs`、`loongarch_virt.rs`） |
| `mm/` | Per-CPU 帧缓存与物理帧分配、内核堆、页表、VMA、定向 TLB Shootdown、按需 ELF 装载、CoW 与安全用户态拷贝 |
| `trap/` | 用户态陷阱分发（系统调用、缺页、时钟/外部中断路由 `irq.rs`）与 `TrapContext` |
| `task/` | 进程/线程控制块、fork/exec、Per-CPU RunQueue + Work Stealing 调度、`PostSwitch` 交接与信号状态 |
| `syscall/` | 200+ 条 Linux ABI 兼容系统调用实现（`fs`、`process`、`signal`、`thread`、`futex`、`sync`、`net`、`epoll`、`sysvipc`、`eventfd`） |
| `fs/` | 五层 VFS 挂载表、可写/只读 EXT4、内存 Overlay 与 `tmpfs`、EasyFS 持久化后端（`persistent/`）、16 分片动态页缓存、管道、设备与 `/proc` |
| `net/` | smoltcp IPv4 TCP/UDP 协议栈、回环、`AF_UNIX` 域套接字与中断驱动轮询 |
| `drivers/` | 统一 `virtio-drivers 0.7.0`（RV64 MMIO / LA64 PCI）、零拷贝直映 DMA、异步 VirtIO-Blk 与网卡驱动 |
| `sync/` | `hx-sync` 架构/任务钩子注入及用户态互斥锁、信号量、条件变量 |

### 运行环境要点

- **挂载与文件系统**：支持 `ext4`、`tmpfs`、`proc`、`devtmpfs`、`easyfs` 挂载与 `mount`/`umount2`（含 `MNT_DETACH`、`EBUSY`、`EXDEV`、`statfs`/`fstatfs`）。EXT4 启动自动挂载 `/dev/shm`、`/tmp`、`/var/tmp`（保留已有非空内容）并补齐 `/lib`↔`/lib64` 兼容链接。
- **设备与 `/proc`**：`/dev/{null,zero,random,urandom,tty,console,rtc}`；`/proc/self` 与 `/proc/<pid>` 提供 `cwd`、`exe`、`cmdline`、`stat`、`status`、`maps`、`mounts`、`fd`、`task`，及 `meminfo`、`cpuinfo`、`mounts`、`page_cache`、`schedstat`。
- **同步与栈**：`MAP_SHARED` 匿名/文件映射上的跨进程共享 `futex` 与 `clear_child_tid` 按物理页帧唤醒；双架构任务内核栈统一 16 KiB（含保护页）。

## 2. 调试

- **崩溃定位**：panic 会打印最后 8 条系统调用号与调用栈地址，用 `addr2line` 还原行号：
  ```bash
  addr2line -f -C -e target/riscv64gc-unknown-none-elf/release/os <地址>
  ```
- **缺失系统调用**：串口搜索 `unsupported syscall`（每轮最多打印 40 条，返回 `ENOSYS`）。
- **GDB**：带磁盘调试通过 `run_group.sh` 启动：
  ```bash
  GDB=1 tools/oscomp/run_group.sh <disk.img>    # 终端 1
  make -C os gdbclient                          # 终端 2
  ```

## 3. 专项功能回归

所有脚本在仓库根目录执行，通过独立测试盘自动校验：

| 回归项 | 命令 |
|---|---|
| 基座与 EasyFS 宿主单元测试 | `cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs` |
| `hx-sync` Lockdep 宿主单元测试 | `cargo test -p hx-sync --features lockdep` |
| EXT4 区间读取、可写持久化与页缓存（宿主） | `bash tools/oscomp/test_ext4.sh [sdcard-rv.img]` |
| 双架构 2/4/8 核并发压测 | `bash tools/oscomp/test_smp_scale.sh all "$HOME/oscomp-work/smp-scale"` |
| 核亲和性与 `/proc/schedstat`（双架构） | `bash tools/oscomp/test_sched_affinity.sh` |
| 低内存动态页缓存直接回收 | `bash tools/oscomp/test_page_cache_reclaim.sh` |
| ELF 入口契约与组选择（双架构） | `bash tools/oscomp/test_exec_entry.sh <riscv64\|loongarch64> /tmp/hexixi-exec.log` |
| VFS、挂载、设备与共享 `futex`（双架构） | `bash tools/oscomp/test_vfs_abi.sh <riscv64\|loongarch64> /tmp/hexixi-vfs.log` |
| IPv4 TCP/UDP、epoll 与 VirtIO 网络（双架构） | `bash tools/oscomp/test_net_abi.sh [--virtio] <riscv64\|loongarch64\|all>` |
| EasyFS 持久化数据盘（双架构） | `bash tools/oscomp/test_persistent_fs.sh <riscv64\|loongarch64\|all> /tmp/hexixi-persist` |
| basic ABI | `bash tools/oscomp/test_basic_abi.sh` |
| 按需 ELF | `bash tools/oscomp/test_elf_demand.sh` |
| Overlay | `bash tools/oscomp/test_overlay_fs.sh` |
| 双架构 mmap / VMA | `ARCH=loongarch64 bash tools/oscomp/test_mmap_vma.sh [log]` |
| 双架构 fork CoW / OOM 回滚 | `ARCH=loongarch64 FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh [log]` |
| 页缓存策略对照 | `bash tools/oscomp/test_page_cache_policy.sh <scenario> <log>` |
| RISC-V64 双核 SMP | `make all SMP=1 && KERNEL="$PWD/kernel-rv" bash tools/oscomp/test_smp.sh /tmp/hexixi-smp.log` |
| Pipe 等待队列 | `tools/oscomp/test_pipe_wait.sh`（默认 RV64 双核，单核用 `QEMU_SMP=1`，LoongArch64 用 `ARCH=loongarch64`） |
| LoongArch64 启动与 `clone` | `make kernel-la && bash tools/oscomp/test_loongarch_boot.sh /tmp/hexixi-la.log` |
| 动态 ELF（需先准备 fixture） | `bash tools/oscomp/test_elf_dynamic.sh <fixture-root> <log>` |
| pthread ABI（需先准备 fixture） | `bash tools/oscomp/test_pthread_abi.sh <fixture-root> <log>` |

### 双架构 mmap 与 fork 回归

在 Linux 仓库根目录运行。`ARCH` 默认为 `riscv64`，也可设为 `loongarch64`；未知架构在构建前报错。两个脚本都用单核和独立 EXT4 盘。省略日志参数时分别写入 `$WORK/mmap-vma.log`、`$WORK/fork-cow.log`。跨架构运行请指定不同文件：

```bash
out=$(mktemp -d)
for arch in riscv64 loongarch64; do
  ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-mmap.log" || exit 1
  ARCH="$arch" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$arch-cow.log" || exit 1
done
```

`QEMU_MEM` 默认 256 MiB，只有 RV64 fork 用 128 MiB。`QEMU_TIMEOUT` 默认 30 秒，超时即失败。完整回归检查客机架构、线程退出清零、测试成功标记和正常关机。`FORK_BENCH_ONLY=1` 只跑 40 MiB 驻留集的 fork → exec，不能代替隔离和 OOM 回归。

`KERNEL` 指定预编译内核，`USER_BIN_DIR` 指定同架构的 `oscomp_runner` 和本版测试程序所在目录。可分别指定，同时指定则跳过两项构建。例如，复用上一步的 LA64 产物：

```bash
target=loongarch64-unknown-none-softfloat
ARCH=loongarch64 KERNEL="$PWD/target/$target/release/os" \
  USER_BIN_DIR="$PWD/user/target/$target/release" FORK_BENCH_ONLY=0 \
  bash tools/oscomp/test_fork_cow.sh "$out/prebuilt-loongarch64-cow.log"
```

### 构建动态 ELF / pthread 测试 fixture

```bash
fixture=$(mktemp -d)
mkdir -p "$fixture/lib"
musl_cc=/path/to/riscv64-buildroot-linux-musl-gcc
glibc_cc=riscv64-linux-gnu-gcc

"$musl_cc" -fPIE -pie -O2 tools/oscomp/tests/elf_hello.c -o "$fixture/hello-musl"
"$glibc_cc" -fPIE -pie -O2 tools/oscomp/tests/elf_hello.c -o "$fixture/hello-glibc"
"$glibc_cc" -fno-pie -no-pie -Wl,-Ttext-segment=0x50000000 -O2 tools/oscomp/tests/elf_hello.c -o "$fixture/hello-glibc-exec"
"$musl_cc" -fPIE -pie -pthread -O2 tools/oscomp/tests/pthread_abi.c -o "$fixture/pthread-musl"
"$glibc_cc" -fPIE -pie -pthread -O2 tools/oscomp/tests/pthread_abi.c -o "$fixture/pthread-glibc"

install -m755 "$("$musl_cc" -print-file-name=libc.so)" "$fixture/lib/ld-musl-riscv64-sf.so.1"
for lib in ld-linux-riscv64-lp64d.so.1 libc.so.6 libpthread.so.0 libm.so.6 libresolv.so.2; do
    install -m755 "$("$glibc_cc" -print-file-name="$lib")" "$fixture/lib/$lib"
done
debugfs -R "dump /musl/busybox $fixture/busybox" /path/to/sdcard-rv.img && chmod +x "$fixture/busybox"
```

## 4. 本地模拟盘（basic 快速离线调试）

```bash
bash tools/oscomp/setup.sh
bash tools/oscomp/build_runner.sh
bash tools/oscomp/build_busybox.sh
bash tools/oscomp/build_tests.sh
bash tools/oscomp/make_local_image.sh
make -C os build
bash tools/oscomp/run_group.sh ~/oscomp-work/local/disk.img 256M 200 ~/oscomp-work/local/basic.log
bash tools/oscomp/score_basic.sh ~/oscomp-work/local/basic.log
```

> 本地模拟盘为平铺布局，仅用于离线调试，最终成绩以官方原盘为准。
