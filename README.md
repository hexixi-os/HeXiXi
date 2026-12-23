# TwinTail OS

**TwinTail OS** 是基于 Rust 的双架构宏内核操作系统，起源于 [rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)，支持 QEMU 上的 RISC-V64 与 LoongArch64。名称中 **Twin** 表示同时支持 RISC-V64 与 LoongArch64 的双架构设计，**Tail** 表示面向延迟敏感 I/O 的尾延迟优化；作品以类感知 I/O 分级、低尾延迟和事务化持久性为特色。代码仓与参赛队名沿用 HeXiXi OS / HeXiXi。当前开发分支为 `feat/fs-io-class`；本文所引用的**代码快照为 `17731704`**，最终矩阵与文档归档见提交 `222659cb` 及之后的文档提交。

> **参赛材料入口：** [submission/README.md](submission/README.md) 给出阅读顺序与一页结论；[设计文档 PDF](submission/设计文档.pdf) 说明系统设计、实测结果与边界；[过程性资料](submission/过程性资料.md)记录失败、回退与关键提交；[代码与证据索引](submission/代码与证据索引.md)把设计主张对应到源码、测试和原始日志。

## 项目概述

项目从教学内核逐步补齐了官方评测适配、五层 Workspace、无大内核锁的多核并发、按需内存与页缓存、VFS/EXT4/Overlay/tmpfs、双架构 HAL、驱动与网络，并在其上完成三项连续工作：

1. **跨层 I/O 延迟分级研究**：线程级 `IoClass`、LWW 脏页 owner、按类配额/回写、消融与等待分解；修复 `SleepMutex` 抢锁饥饿，并保留完整的负结果与失败回退。
2. **Ext4 事务 worker J0–J4**：由易失写缓存故障注入发现的持久性缺陷出发，完成单 owner 有界队列、锁外块 I/O、fsync barrier/有序异步 FLUSH、异步 dirty throttle、批写与连续分配。
3. **ProcessLifecycle Stage 3–18 到 `ProcessMemory` 的移植**：caller-context fork、Arc 共享地址空间、vfork、exec 可逆准备与 sibling 收敛、按需镜像栈、auto-reap、单一凭据来源、`process_probe` 与 LA64 trap slot。

项目把源码、提交历史、测试脚本、被评内核哈希、原始日志和失败记录作为同一套可核对交付物。设计取舍与限制见 [设计文档](submission/设计文档.pdf)，不要从功能条目数量推断性能或完整 Linux 兼容性。

## 最终快照的验证：三个结论分开看

| 主题 | 已得到的结果 | 不能推出 |
|---|---|---|
| FIFO `SleepMutex` 工程修复 | 同协议 A1 的 Critical fsync p99 951.99→64.02 ms（−93.3%），p50 103.15→18.81 ms | 不能仅凭它宣称跨层分级优于公平基线 |
| 早期 QoS 专项内核 | A1 相对 A0/A4 的 p50/p99/p999 更差、后台吞吐更低；H2/H4 未过门并回退 | 不能冒充最终快照；也不能从最终新结果删去这段失败证据 |
| 最终快照 `17731704`，RV64 5 轮/组 | A1 p50/p99 **11.487/17.983 ms**，A0/A4 为 12.449/24.229、12.245/25.230 ms；A1 后台吞吐 **4.61 MiB/s**，A0/A4 为 **13.84/13.83 MiB/s** | 尾延迟较低但后台吞吐约 **−66.7%**；是明确的权衡，不是免费或综合净收益 |
| 最终快照 LA64 3 轮 pilot | A1 p50/p99 5.941/8.434 ms，对 A0/A4 的尾延迟方向一致；A1 吞吐 4.96 对 14.57/14.51 MiB/s | 每组 n<1000、无同时间旧基线 A/B，只作跨架构 pilot 支持 |
| 较早 J3/J4 专用内核 | 30/30 易失缓存顺序测试、15/15 更强故障注入通过；严格配额下尾延迟与吞吐权衡 | 强故障注入与专用内核矩阵**尚未在最终快照重跑**；QEMU 软件故障注入不是真机/物理掉电 |

最终 RV64 矩阵：`eval/qos/results/port-rv-final/`；同时间旧基线：`eval/qos/results/port-rv-base/`；LA64 pilot：`eval/qos/results/port-la64-final/`；原始日志与解析：`eval/qos/raw/process-port/g28-full-matrix/`。版本与证据边界详见 [项目总总结](eval/qos/PROJECT_SUMMARY.md) §5.7 与 [设计文档](submission/设计文档.pdf) §4.5。

当前快照还通过了：双架构 `process_fork_abi`、`PROCESS_PROBE=1 process_probe`、`fork_cow`、`mmap_vma`、VFS ABI；Network ABI（RV64 SMP2、LA64 SMP1）；Ext4 宿主探针；RV64 `fs_latency` 与 `page_cache_reclaim`。证据在 `eval/qos/raw/process-port/g27-vfs-net-ext4-rep/` 与 `g28-full-matrix/`。历史官方原盘记录为 24/24 组完成、12 组满分、0 panic（2026-12-03），不代表每个后续提交都重新跑过全盘。

## 快速开始

在 Linux / Ubuntu（或 WSL2；不支持原生 Windows）下执行，环境配置和参数见 [构建与运行](docs/BUILD.md)。

```bash
# RISC-V64：单核、多核、运行时锁序检查
make all
make all SMP=1
make all SMP=1 LOCKDEP=1

# LoongArch64
make kernel-la
make kernel-la SMP=1

# 宿主核心基座测试
cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs

# 代表性专项脚本
bash tools/oscomp/test_ext4.sh
bash tools/oscomp/test_process_fork.sh
bash tools/oscomp/test_vfs_abi.sh
```

性能矩阵需要指定被评 `KERNEL`、`QOS_RAW_DIR`、`QOS_TIMEOUT` 等参数；以实验报告和脚本头部说明为准，不要直接以脚本默认内核对应当前快照。

## 仓库结构

| 路径 | 内容 |
|---|---|
| `crates/` | 7 个可独立测试的基座 crate：ABI/地址类型/设备/VFS 契约、调度、双架构 HAL 与同步 |
| `os/` | 内核源码：`task/`、`mm/`、`fs/`、`net/`、`drivers/`、`syscall/`、`sync/`、`trap/`、`arch/` |
| `user/` | 用户态库、回归测试与内嵌 `oscomp_runner` |
| `easy-fs/`、`easy-fs-fuse/` | 教学 EasyFS 库与镜像打包器 |
| `tools/oscomp/` | 构建、本地盘、官方盘和专项回归脚本 |
| `eval/qos/` | QoS、J0–J4、进程移植的阶段报告、实验脚本、原始日志、结果与总总结 |
| `submission/` | 参赛设计文档（PDF/TeX）、过程性资料、代码与证据索引 |
| `docs/` | 文档索引、系统设计手册、构建/开发/测试指南与历史阶段记录 |
| `third_party/` | 本地 VirtIO 驱动 fork（含有序异步 FLUSH 支持）及许可证 |

## 文档导航

| 文档 | 内容 |
|---|---|
| [文档索引](docs/INDEX.md) | 按“先读 / 使用与验证 / 系统专题 / 过程证据”分类的全部入口 |
| [参赛材料说明](submission/README.md) | 面向评委的阅读顺序与最终结果摘要 |
| [设计文档 PDF](submission/设计文档.pdf) | 19 页主报告：概述与核心亮点、彩色系统架构图、源码节选、关键机制与性能验证 |
| [设计文档 Word](submission/设计文档.docx) | 可编辑 Word 版：原生段落、标题、表格、代码清单与高清插图 |
| [项目总总结](eval/qos/PROJECT_SUMMARY.md) | 从 rCore 适配到最终快照的完整时间线与当前结论 |
| [系统设计手册](docs/DESIGN_MANUAL.md) | 模块级较早完整手册；保留历史数据，最新快照结论以主报告为准 |
| [构建与运行](docs/BUILD.md) · [开发与测试](docs/DEVELOPMENT.md) · [测试状态](docs/TEST_STATUS.md) | 环境、调试、回归入口、实测状态与限制 |
| [QoS 评估报告](eval/qos/evaluation_report.md) · [Ext4 J0–J2](eval/qos/J0_J1_J2_REPORT.md) · [J3–J4](eval/qos/J3_J4_REPORT.md) · [进程移植](eval/qos/PROCESS_PORT_REPORT.md) | 各阶段的详细设计、数据、失败与限制 |

设计文档使用与 Chronix 2025 获奖报告相同的字体组合：Noto Serif CJK SC（思源宋体）、Noto Sans CJK SC、Times New Roman、Consolas 与 NewCMMath；Noto 字体及许可证随 `submission/fonts/` 保留，编译说明见 [参赛材料说明](submission/README.md)。

## 分支与许可证

- `feat/fs-io-class`：当前开发分支，包含 QoS、Ext4 事务重构与进程移植；具体提交关系以 `git log --decorate` 为准。
- `main` / 上游历史分支保留 rCore 教学基线与既有开发记录，不应当作当前功能状态。
- 上游及第三方代码保留其来源与许可证；本地 VirtIO 修改见 `third_party/virtio-drivers/`。根目录 [LICENSE](LICENSE) 随上游保留。
