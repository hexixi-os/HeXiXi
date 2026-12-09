# 核夕夕 HeXiXi

基于 Rust 的双架构模块化宏内核操作系统（起源于 [rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)），支持在 QEMU 的 **RISC-V64（单核 / 2・4・8 核 SMP）** 与 **LoongArch64（单核 / 2・4・8 核 SMP）** 平台上运行全国大学生操作系统比赛（oscomp）官方测例。

## 当前能力

- **架构与多核（BKL-Free）**：双架构统一 HAL（`hx-arch`），无大内核锁并发架构与 8 级全局锁序（支持 `LOCKDEP=1` 运行时检查）；支持 RV64（OpenSBI HSM/RFENCE + PLIC）与 LA64（IOCSR Mailbox/IPI + EIOINTC）的 2/4/8 核 SMP、Per-CPU RunQueue + Work Stealing 调度器（`hx-sched`）与真实 `sched_setaffinity`。
- **内存与装载**：动态内核堆、Per-CPU 64 帧本地帧缓存与三级内存压力水位线直接回收；按需 ELF 加载、`fork` CoW、两阶段无持锁阻塞缺页、基于活跃 CPU 位图的定向/批量 TLB Shootdown、文件/匿名 `mmap` 与 VMA 拆分/`mremap`、动态 ELF 解释器（musl / glibc）。
- **进程与线程**：实现 **200+ Linux 系统调用**，支持 `clone` / `clone3`、进程内与跨进程共享 `futex`（含 `requeue`/`robust_list`）、TLS、64 位信号投递、`pthread` 线程组、SysV IPC 与 `eventfd`/`timerfd`/`signalfd`。
- **文件系统与页缓存**：五层 VFS（`hx-vfs-core`）与动态挂载注册表；支持原生可写 EXT4（`e2fsck -fn` 零错误）、只读 EXT4 + 可写内存 Overlay、独立 `tmpfs`、EasyFS `/persist` 持久化数据盘、`/proc` 与 `/dev`；16 分片条带化动态容量页缓存（Active/Inactive + `Adaptive` 抗扫描 + 并发 Single-flight + 脏页版本校验回写）。
- **设备与网络**：统一 `virtio-drivers 0.7.0`（RV64 MMIO + LA64 PCI）、`VirtioHal` 线性直映射零拷贝 DMA、VirtIO-Blk 非阻塞提交与 RV64 PLIC 中断异步完成；`smoltcp` IPv4 TCP/UDP + `AF_UNIX` 域套接字、网卡中断驱动轮询、`ppoll` 与水平/边沿触发 `epoll`。
- **评测对接**：`make all` / `make kernel-la` 产出内嵌 `oscomp_runner` 的 `kernel-rv` / `kernel-la`。2025 初赛原盘可通过 `--legacy-image` 运行 24 组 `/musl` 与 `/glibc` 测试，见 [对接官方评测](docs/oscomp-evaluation.md)。

> 分支说明：`oscomp-adaptation` 为主开发分支，`main` 为上游原版教学内核基线。

## 快速开始

在 Linux / Ubuntu（或 WSL2 / macOS）下执行，环境配置见 [构建与运行](docs/BUILD.md)。

```bash
# 构建 RISC-V64 评测内核（单核 / 多核 / Lockdep）
make all
make all SMP=1
make all SMP=1 LOCKDEP=1

# 构建 LoongArch64 评测内核（单核 / 多核）
make kernel-la
make kernel-la SMP=1

# 宿主机核心基座与 EasyFS 单元测试
cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs

# 官方盘 basic 回归
SUITE=~/testsuits-pre-20250615 tools/oscomp/run_official_basic.sh ~/sdcard-rv.img ~/oscomp-work/official-basic
```

## 目录结构

```
crates/         7 个独立核心基座 crate（hx-abi、hx-sync、hx-mm-types、hx-arch、hx-driver-core、hx-vfs-core、hx-sched）
os/             内核源码（boards/、drivers/、fs/、mm/、net/、sync/、syscall/、task/、trap/）
user/           用户态库、回归测试程序与 oscomp_runner
easy-fs/        EasyFS 文件系统库（教学盘 / usertests / 持久化数据盘）
easy-fs-fuse/   easy-fs 镜像打包工具
tools/oscomp/   官方盘评测矩阵、本地模拟盘构建与专项回归脚本
docs/           项目文档与模块设计规范
```

## 文档

| 文档 | 内容 |
|---|---|
| [系统设计手册](docs/DESIGN_MANUAL.md) | HeXiXi 操作系统整体设计说明书（架构、双架构 HAL、并发基座、进程/内存/驱动/VFS/信号/网络与评测数据） |
| [架构与基座规范](docs/ARCHITECTURE.md) | 轻量基座 Workspace 分层、核心 Trait 契约、全局锁序约束与模块设计文档模板 |
| [并发与事件基座设计](docs/design/sync.md) | `hx-abi`、`hx-sync` 契约、全局锁序与双核控制台串行化设计 |
| [构建与运行](docs/BUILD.md) | 环境安装、RISC-V64 / LoongArch64 / SMP 构建、usertests、持久化数据盘与常见问题 |
| [开发与测试指南](docs/DEVELOPMENT.md) | 内核模块、启动流程、调试方法、本地模拟盘与专项回归 |
| [对接官方评测](docs/oscomp-evaluation.md) | 评测机契约、官方原盘回归与 24 项评测矩阵 |
| [测试状态](docs/TEST_STATUS.md) | 当前各平台与各专项回归的实测结果与已知限制 |
| [参考链接](docs/REFERENCES.md) | 赛事仓库、内核资料、工具链与测例上游地址 |

## 许可证

沿用上游许可证，见 [LICENSE](LICENSE)。
