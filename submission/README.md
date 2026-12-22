# HeXiXi OS 参赛材料

> 代码快照：`feat/fs-io-class` @ `17731704`
> 最终证据归档：`222659cb`
> 文档版本：2026-12-22

本目录是面向评委的阅读入口。**完整可构建工程是仓库本身**；这里不复制第二份源码，只提供主设计文档、过程性资料和“主张—代码—实验—日志”索引。根目录 [README](../README.md) 给出项目画像与快速开始，[文档索引](../docs/INDEX.md) 给出全部工程文档的分类入口。

## 建议阅读顺序

| 顺序 | 文件 | 回答的问题 |
|---:|---|---|
| 1 | [设计文档（PDF）](设计文档.pdf) | 做了什么、为什么这样做、哪些已证、哪些有代价或未证 |
| 2 | [过程性资料](过程性资料.md) | 如何分阶段推进、遇到什么失败、如何回退与继续 |
| 3 | [代码与证据索引](代码与证据索引.md) | 每一类设计主张对应哪份源码、哪个测试、哪批原始日志 |
| 4 | [项目总总结](../eval/qos/PROJECT_SUMMARY.md) | 从 rCore 教学基线到最终快照的完整时间线 |
| 5 | [系统设计手册](../docs/DESIGN_MANUAL.md)、[构建与运行](../docs/BUILD.md)、[测试状态](../docs/TEST_STATUS.md) | 更细的模块说明、环境、命令和历史实验结果 |

主文档源文件为 [设计文档.tex](设计文档.tex)，使用 XeLaTeX + ctex 编译；生成的主文档为 19 页 A4。正文中的图表均为矢量或原生排版，PDF 可检索。

## 一页结论

HeXiXi OS 是以 rCore-Tutorial-v3 为教学起点、用 Rust 实现的双架构宏内核。当前工程有五层 Cargo Workspace、可在宿主测试的契约/同步/调度基座，以及进程、内存、VFS/EXT4/页缓存、VirtIO/网络、双架构 HAL 等模块。项目不仅报告功能完成，还保留了被评提交、原始日志、预注册口径、失败和回退。

三个结论必须分开读：

1. **明确的工程正结果。**`SleepMutex` 的 FIFO ticket 修复消除 Ext4 写锁上“新到者反复越过已排队者”的饥饿；同协议 A1 的 Critical fsync p99 从 951.99 ms 降至 64.02 ms。这个结果不被后来其他层的收益或损失改写。
2. **早期 QoS 阶段的负结果。**在 J0–J4 之前，A1 全开相对 A0/A4 的尾延迟和后台吞吐均更差；H2 睡眠 handoff、H4 同 inode 前台优先未过门并回退。这是真实的研究过程，不能删掉，也不能冒充最终快照的结论。
3. **最终集成快照上的有代价条件性结果。**在 `17731704` 上以 5 轮/组、SMP=2、256 MiB、2 MiB/s 复跑 RV64 最终矩阵：A1 Critical fsync p50/p99 为 **11.487/17.983 ms**，低于同内核 A0 的 12.449/24.229 ms 与 A4 的 12.245/25.230 ms；但 A1 后台吞吐 **4.61 MiB/s**，A0/A4 为 **13.84/13.83 MiB/s**，代价约 **−66.7%**。LA64 的 3 轮 pilot 方向一致，但每组 n<1000，不能与 RV64 正式矩阵等同。因此，正确的结论是“**尾延迟改善与显式吞吐权衡并存**”，不是免费加速或综合净收益。

当前耐久性认证仍须注意版本：较早 J3/J4 专用内核（RV64 `d55ae0ca…`）完成易失缓存 30/30、强故障注入 15/15；最终快照 `17731704` 已完成性能/消融矩阵及功能回归，**尚未重跑这两档强故障注入**，也没有真机/物理掉电证明。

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

代码、数据与可复现结论已在此目录；以下信息无法从 Git 通用作者字段可靠推出，请队伍按报名表核对后填入封面或提交系统：

- 队伍编号、队伍名称、正式队员姓名；
- 指导教师姓名；
- 最终在线仓库 URL、提交分支/标签，以及确认远程已包含最终提交与证据。

截至本文完成时，Git 分支状态应以 `git status`、`git log --decorate -1` 和远程仓库页面为准；若本地领先远程，提交比赛前须推送，不要把“本地存在提交”写成“线上已经公开”。
