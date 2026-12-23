# TwinTail OS 参赛材料

> 代码快照：`feat/fs-io-class` @ `17731704`
> 最终证据归档：`222659cb`
> 文档版本：2026-12-22

本目录是面向评委的阅读入口。**完整可构建工程是仓库本身**；这里不复制第二份源码，只提供主设计文档、过程性资料和“主张—代码—实验—日志”索引。根目录 [README](../README.md) 给出项目画像与快速开始，[文档索引](../docs/INDEX.md) 给出全部工程文档的分类入口。

## 建议阅读顺序

| 顺序 | 文件 | 回答的问题 |
|---:|---|---|
| 1 | [设计文档（PDF）](设计文档.pdf) · [设计文档（Word）](设计文档.docx) | 做了什么、为什么这样做、哪些已证、哪些有代价或未证 |
| 2 | [过程性资料](过程性资料.md) | 如何分阶段推进、遇到什么失败、如何回退与继续 |
| 3 | [代码与证据索引](代码与证据索引.md) | 每一类设计主张对应哪份源码、哪个测试、哪批原始日志 |
| 4 | [项目总总结](../eval/qos/PROJECT_SUMMARY.md) | 从 rCore 教学基线到最终快照的完整时间线 |
| 5 | [系统设计手册](../docs/DESIGN_MANUAL.md)、[构建与运行](../docs/BUILD.md)、[测试状态](../docs/TEST_STATUS.md) | 更细的模块说明、环境、命令和历史实验结果 |

主文档源文件为 [设计文档.tex](设计文档.tex)，使用 XeLaTeX + ctex 编译；生成的主文档为 19 页 A4，正文保持黑白学术技术报告体例，框架与机制图采用彩色矢量分区，并在关键设计处附实际源码节选。作品正式名为 **TwinTail OS**：**Twin** 表示同时支持 RISC-V64 与 LoongArch64 的双架构设计，**Tail** 表示面向延迟敏感 I/O 的低尾延迟优化，并以类感知分级和事务化持久性作为系统特色。封面采用报名信息中的学校、队伍名、成员和指导教师。正文中的图、表和代码清单均为矢量或原生排版，PDF 可检索。

另提供 [可编辑 Word 版本](设计文档.docx)。正文、标题、表格、代码清单与参考文献均为原生 Word 对象，6 幅架构与实验图以高清图片嵌入；封面、目录、三节页码与页眉页脚均已排版。Word 版本采用宋体、微软雅黑、Times New Roman 与 Consolas，便于在 Windows Word 中继续编辑。

字体按 Chronix 2025 设计文档的嵌入字体组合设置：中文正文与粗体为 **Noto Serif CJK SC Regular/Bold**，辅助无衬线字体为 **Noto Sans CJK SC Regular**，西文正文为 **Times New Roman**，代码为 **Consolas**，数学符号为 **NewCMMath**。三份 Noto 字体依 SIL OFL 1.1 放在 `submission/fonts/`（许可证同目录）；Times New Roman 与 Consolas 使用 Windows 已安装字体，不随仓库分发。在 `submission/` 目录下执行 `xelatex 设计文档.tex` 两次即可重建（Windows TeX Live 需具备上述系统字体）。

## 一页结论

TwinTail OS（代码仓沿用 HeXiXi OS）是以 rCore-Tutorial-v3 为教学起点、用 Rust 实现的双架构宏内核。系统形成了五层 Cargo Workspace、无大内核锁的并发架构、进程/内存/文件/网络/设备等核心模块，并把性能分析、机制设计、故障注入与可复现验证贯穿到开发过程中。

1. **双架构宏内核与进程语义。**系统支持 RV64/LA64、SMP、按需 ELF/CoW、VMA 映射、页缓存、可写 EXT4/Overlay、VirtIO 与网络；最终快照的双架构进程/内存专项、`process_fork_abi`、`process_probe`、`fork_cow`、`mmap_vma` 及代表性跨子系统回归通过。2025 初赛官方原盘的历史验证为 24/24 组完成、12 组满分。
2. **I/O 延迟分级的最终结果。**通过等待分解定位 Ext4 写锁越队问题并修复 `SleepMutex`，同协议 A1 的 Critical `fsync` p99 从 951.99 ms 降至 64.02 ms；进一步完成 Ext4 事务 worker J0–J4。最终代码快照 `17731704` 的 RV64 五轮正式矩阵中，A1 的 Critical `fsync` p50/p99 为 **11.487/17.983 ms**，低于同内核 A0 的 12.449/24.229 ms 与 A4 的 12.245/25.230 ms；LA64 三轮实验结果方向一致。该收益以显式的后台吞吐配额为代价：A1 为 4.61 MiB/s，A0/A4 为 13.84/13.83 MiB/s，体现低尾延迟与后台吞吐间的设计取舍。
3. **Ext4 事务重构与耐久性。**J0–J4 以单 owner 有界队列、锁外块 I/O、按 inode barrier、有序异步 FLUSH、异步 dirty throttle、批写与连续分配重构写回路径；较早 J3/J4 专用内核通过 30/30 易失缓存顺序测试与 15/15 更强故障注入。最终快照已完成性能/消融矩阵与功能回归；强故障注入与真机/物理掉电认证仍按其实际版本和范围表述。

## 最终快照的证据在哪里

| 主张 | 结果文件 | 原始/过程文件 |
|---|---|---|
| 最终 RV64 五轮矩阵 | [最终内核汇总](../eval/qos/results/port-rv-final/matrix_summary.md) | [g28 原始数据](../eval/qos/raw/process-port/g28-full-matrix/) |
| 同时间旧 `wp3` 基线 | [旧基线汇总](../eval/qos/results/port-rv-base/matrix_summary.md) | 同上 |
| 最终 LA64 三轮 pilot | [LA64 汇总](../eval/qos/results/port-la64-final/matrix_summary.md) | 同上 |
| 早期 QoS 十轮负结果 | [QoS 阶段结果](../eval/qos/results/matrix_summary.md) | [QoS 评估报告](../eval/qos/evaluation_report.md)、[证据账本](../eval/qos/evidence_ledger.md) |
| Ext4 J0–J4 较早专用内核 | [J0–J2 报告](../eval/qos/J0_J1_J2_REPORT.md)、[J3–J4 报告](../eval/qos/J3_J4_REPORT.md) | `eval/qos/raw/` 下 `j2/`、`j3/`、`j3-strong/`；`eval/qos/results/` 下 `j2final/`、`j3final/` |
| 进程移植与当前回归 | [移植报告](../eval/qos/PROCESS_PORT_REPORT.md)、[总总结](../eval/qos/PROJECT_SUMMARY.md) | `eval/qos/raw/process-port/g24…g27`、`g28-full-matrix` |

## 复现入口

环境以 [docs/BUILD.md](../docs/BUILD.md) 为准；仓库放在 WSL/Linux 文件系统内，不在 `/mnt/d` 上构建为佳。常用入口：

```bash
# RISC-V64 / LoongArch64 评测内核
make all
make all SMP=1 LOCKDEP=1
make kernel-la
make kernel-la SMP=1

# 宿主核心 crate
cargo test -p hx-sync -p hx-sched -p hx-vfs-core -p hx-driver-core

# 文件系统 / 进程 / 官方评测相关脚本
bash tools/oscomp/test_ext4.sh
bash tools/oscomp/test_process_fork.sh
bash tools/oscomp/test_vfs_abi.sh
```

性能复跑的脚本、参数、被评内核和解析方式见 [eval/qos/README.md](../eval/qos/README.md)、[PROCESS_PORT_REPORT.md](../eval/qos/PROCESS_PORT_REPORT.md) 以及各结果目录中的 `matrix_summary.md`。不要只抄命令而漏掉 `KERNEL=`、`SMP`、`QOS_TIMEOUT` 和环境；历史脚本默认变量不一定是最终内核。

## 提交前的人工信息

代码、数据与可复现结论已在此目录。封面已按报名信息填写：杭州电子科技大学，参赛队名 HeXiXi，队伍成员李子轩、陈怀宇、冯佳豪，指导教师刘真、杨浩，2026 年操作系统原理赛道。作品正式名为 TwinTail OS，代码仓及队名沿用 HeXiXi OS / HeXiXi。队伍编号等其余字段按今年提交表单填写。

最终在线仓库 URL、提交分支/标签，以及远程是否包含最终提交与证据仍应在提交前确认。

截至本文完成时，Git 分支状态应以 `git status`、`git log --decorate -1` 和远程仓库页面为准。本文档依据 2026 年华东区域赛章程与技术方案核对：设计文档需说明搭建思路、模块设计、实现重点与创新、功能性能测试；文档按 CC-BY-SA 4.0 开源。技术方案的完整提交物还包括源码、构建/环境辅助文件与过程性资料，沿用仓库现有结构提交。
