# TwinTail OS

**TwinTail OS** 是基于 Rust 的双架构宏内核操作系统，起源于 [rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)，支持 QEMU 上的 RISC-V64 与 LoongArch64。名称中 **Twin** 表示同时支持 RISC-V64 与 LoongArch64 的双架构设计，**Tail** 表示面向延迟敏感 I/O 的尾延迟优化；作品以类感知 I/O 分级、低尾延迟和事务化持久性为特色。代码仓与参赛队名沿用 HeXiXi OS / HeXiXi。`feat/fs-io-class` 已合并至 `main`，本文性能结果以 main 的 g31 真实 SMP 证据为准；最终 g37 进程执行与锁依赖专项已全量通过，版本与边界见下文。

> **参赛材料入口：** [submission/README.md](submission/README.md) 给出阅读顺序与一页结论；[设计文档 PDF](submission/设计文档.pdf) 说明系统设计、实测结果与边界；[过程性资料](submission/过程性资料.md)记录失败、回退与关键提交；[代码与证据索引](submission/代码与证据索引.md)把设计主张对应到源码、测试和原始日志。

## 项目概述

项目从教学内核逐步补齐了官方评测适配、五层 Workspace、无大内核锁的多核并发、按需内存与页缓存、VFS/EXT4/Overlay/tmpfs、双架构 HAL、驱动与网络，并在其上完成三项连续工作：

1. **跨层 I/O 延迟分级研究**：线程级 `IoClass`、LWW 脏页 owner、按类配额/回写、消融与等待分解；修复 `SleepMutex` 抢锁饥饿，并保留完整的负结果与失败回退。
2. **Ext4 事务 worker J0–J4**：由易失写缓存故障注入发现的持久性缺陷出发，完成单 owner 有界队列、锁外块 I/O、fsync barrier/有序异步 FLUSH、异步 dirty throttle、批写与连续分配。
3. **ProcessLifecycle Stage 3–18 到 `ProcessMemory` 的移植**：caller-context fork、Arc 共享地址空间、vfork、exec 可逆准备与 sibling 收敛、按需镜像栈、auto-reap、单一凭据来源、`process_probe` 与 LA64 trap slot，以及随后的凭据与共享 trap slot 锁边界修复。

项目把源码、提交历史、测试脚本、被评内核哈希、原始日志和失败记录作为同一套可核对交付物。设计取舍与限制见 [设计文档](submission/设计文档.pdf)，不要从功能条目数量推断性能或完整 Linux 兼容性。

## 最新 main 的验证：真实 SMP 的收益与边界

| 主题 | 已得到的结果 | 不能推出 |
|---|---|---|
| 真实 SMP 的 RV64 五轮交错矩阵 | A1 的 Critical fsync p50/p99 为 **4.755/7.432 ms**，A0/A4 为 8.034/19.094、7.973/18.921 ms；A1 后台吞吐 **12.50 MiB/s**，A0/A4 为 **13.91/13.90 MiB/s** | Critical p50 较 A0/A4 低约 40.8%/40.4%，p99 低约 61.1%/60.7%；短窗口吞吐代价约 10.1%，不是所有指标都改善 |
| 代价与长跑 | A1 的 Normal p50 为 9.988 ms，A0/A4 为 9.210/8.764 ms；30 s 长跑 A1 后台吞吐 6.57 MiB/s，A0 为 12.20 MiB/s | 收益是 Critical 优先的；Normal 中位延迟和长跑稳态吞吐仍有代价，短矩阵吞吐不能外推 |
| LA64 真实 SMP 三轮 pilot | A1 p50/p99 为 5.055/9.891 ms，对 A0/A4 的尾延迟更低；后台吞吐 13.12 对 14.57/14.56 MiB/s | 每组 n 为 650/657/667，不足 700、不报 p999，只作跨架构 pilot，不作正式等效结论 |
| 最终内核的故障与压力验证 | 易失写缓存模型下强故障注入 **20/20 PASS**；同 inode 并发与屏障压力三轮零错误并校验通过 | 软件易失缓存故障注入不等于真机、物理掉电或所有生产条件的认证 |
| 历史版本 | g28 的 A1 吞吐为 4.61 MiB/s，g29 回收吞吐代价，g30 引入 Critical inline 路径；g29/g30 的 SMP 标签已撤回为单活核结果 | 这些是演进证据；旧 g28 结果不再作为最终结论，也不能把 g29/g30 称作 SMP=2 正式结果 |

最终 RV64 矩阵：`eval/qos/results/port-rv-g31/`；30 s 长跑：`eval/qos/results/port-rv-g31-long/`；LA64 pilot：`eval/qos/results/port-la64-g31/`；原始日志：`eval/qos/raw/process-port/g31-smp-boot-and-stress/`。详见 [项目总总结](eval/qos/PROJECT_SUMMARY.md) §5.10、[G31 报告](eval/qos/G31_QOS_SMP_REPORT.md) 与 [设计文档](submission/设计文档.pdf)。

最终 g31 内核还通过了 host `ext4_probe`、VFS ABI、`fs_latency`、`page_cache_reclaim`，以及新增的 inline 全页与 256 B 部分扇区持久化、回退形状和同 inode 并发压力。历史官方原盘记录为 24/24 组完成、12 组满分、0 panic（2026-12-03），不代表每个后续提交都重新跑过全盘。

最终代码合入 `86bc56fa`（2026-12-24 00:51 +08:00）：g31真实SMP矩阵、20/20强故障注入与3/3压力仍是最终性能/持久性证据；在 `a1652c68` 收窄LA64共享trap slot锁作用域之后，g36/g37又修复了exec-terminate trap入口CPU状态清理、并发exec winner仲裁及clock cold copyout地址空间竞争。最终LA64 `SMP=1 LOCKDEP=1` 进程fork专项复跑 **4/4全量通过**，无锁逆序/递归报告；LA64普通内核SMP2 1/1、RV64 LOCKDEP 1/1也通过。g35的`exec-prepare-rollback-abi-ok`超时只是修复过程的中间状态，不是最终结论。证据见 [最终进程修复报告](eval/qos/PROCESS_EXEC_FINAL_FIX.md)、[进程锁修复报告](eval/qos/PROCESS_LOCKFIX_REPORT.md)与 `eval/qos/raw/process-port/g37-exec-final/`。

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
| [设计文档 PDF](submission/设计文档.pdf) | 23 页送审主报告：A4/A1 消融口径、g31 真 SMP 收益与代价、最终 g37 进程/锁验证及 AI 使用声明 |
| [设计文档 Word](submission/设计文档.docx) | 可编辑 Word 源文件：正文、表格、图与附录；送审 PDF 由该 Word 版导出 |
| [答辩 PPT v5](TwinTail-OS-答辩-v5.pptx) · [预览 PDF](TwinTail-OS-答辩-v5.pdf) | 放在仓库根目录的最终答辩材料：27页、可编辑图表/表格，含最终g37结果与AI声明附录 |
| [AI 工具使用声明与交互记录](submission/AI工具使用声明与交互记录.md) | 按区域赛章程第八节披露 DeepSeek Harness / deepseek-flash 的用途、产出、验证去向与责任边界 |
| [验证版本与内核哈希](submission/验证版本与内核哈希.md) | 过程材料：g31/g33/g34及最终g36/g37被评内核SHA-256与证据目录；不放入设计报告附录 |
| [送审核对报告](reports/送审核对报告-20261224.md) | 章程提交项、main 代码—文档—PPT 对照、已修正问题及诚实边界 |
| [项目总总结](eval/qos/PROJECT_SUMMARY.md) | 从 rCore 适配到最终快照的完整时间线与当前结论 |
| [系统设计手册](docs/DESIGN_MANUAL.md) | 模块级较早完整手册；保留历史数据，最新快照结论以主报告为准 |
| [构建与运行](docs/BUILD.md) · [开发与测试](docs/DEVELOPMENT.md) · [测试状态](docs/TEST_STATUS.md) | 环境、调试、回归入口、实测状态与限制 |
| [QoS 评估报告](eval/qos/evaluation_report.md) · [Ext4 J0–J2](eval/qos/J0_J1_J2_REPORT.md) · [J3–J4](eval/qos/J3_J4_REPORT.md) · [进程移植](eval/qos/PROCESS_PORT_REPORT.md) | 各阶段的详细设计、数据、失败与限制 |

设计文档使用与 Chronix 2025 获奖报告相同的字体组合：Noto Serif CJK SC（思源宋体）、Noto Sans CJK SC、Times New Roman、Consolas 与 NewCMMath；Noto 字体及许可证随 `submission/fonts/` 保留，编译说明见 [参赛材料说明](submission/README.md)。

## 分支与许可证

- `main`：当前主线，包含 QoS、Ext4 事务重构、ProcessMemory 移植、g31 真实 SMP 加固及g36/g37最终LA exec/copyout修复；最终代码基线为 `86bc56fa`（2026-12-24 00:51 +08:00），之后提交只更新材料。`hexixi/main`公开仓库已同步。旧的 `origin/main` 是上游 rCore 镜像，不是本作品状态。
- `feat/fs-io-class`：保留的开发分支，已合入上述代码。
- `origin/main` 是上游 rCore 教学基线，不应当作本作品当前功能状态。
- 上游及第三方代码保留其来源与许可证；本地 VirtIO 修改见 `third_party/virtio-drivers/`。根目录 [LICENSE](LICENSE) 随上游保留。
