# HeXiXi OS 文档索引

> 核对日期：2026-12-23。当前代码基线：`main`，提交 `b30c1d95`，已包含最新代码提交 `9c6d7b3b` 的进程锁边界修复；`feat/fs-io-class` 已合并到 main。
> 本文只负责导航；结论、数字及其适用版本仍以各专题报告和原始证据为准。

## 先读哪几份

1. [参赛文档与阅读顺序](../submission/README.md)：面向评委的提交说明。
2. [设计文档（PDF）](../submission/设计文档.pdf)／[LaTeX 源文件](../submission/设计文档.tex)：系统主线、关键机制、验证与边界。
3. [过程性资料](../submission/过程性资料.md)：阶段演进、关键提交、失败与回退、复现入口。
4. [代码与证据索引](../submission/代码与证据索引.md)：设计主张对应的源码、测试与原始证据。
5. [项目总总结](../eval/qos/PROJECT_SUMMARY.md)：从 rCore 教学内核到当前工程与研究的完整时间线。

## 使用与验证

| 文档 | 用途 | 版本说明 |
|---|---|---|
| [构建与运行](BUILD.md) | 工具链、RV64/LA64 构建、常见参数 | 使用前先读，命令与当前 Makefile 对应 |
| [开发与测试指南](DEVELOPMENT.md) | 内核模块、调试、专项回归入口 | 工程手册 |
| [测试状态](TEST_STATUS.md) | 官方盘、内存、调度等历史实测与限制 | 含多个阶段的实测结果；不是单一提交的认证清单 |
| [对接官方评测](oscomp-evaluation.md) | 评测契约与基线记录 | 官方原盘口径 |
| [参考文献](REFERENCES.md) | 规范、工具链与上游仓库 | 外部资料入口 |

## 系统设计与专题

| 文档 | 内容 |
|---|---|
| [系统设计手册](DESIGN_MANUAL.md) | 较完整的模块设计手册；保留早期基线与 PR-42 时点的数据，最新综合状态见参赛设计文档 |
| [QoS 阶段评估报告](../eval/qos/evaluation_report.md) | 跨层 I/O 延迟分级的机制、预注册口径、负结果与归因 |
| [QoS 机制模型 v2](../eval/qos/mechanism_model_v2.md) | 锁队列、自限流、可证伪预测与修订过程 |
| [QoS 机制不变量](../eval/qos/mechanism_invariants.md) | 语义、不变量、正反用例、消融边界 |
| [QoS 相关工作](../eval/qos/related_work.md) | 对照工作与借鉴边界 |
| [Ext4 事务重构设计](../eval/qos/EXT4_TRANSACTION_REFACTOR_DESIGN.md) | J0–J4 的设计背景与目标 |
| [Ext4 J0–J2 报告](../eval/qos/J0_J1_J2_REPORT.md) | 单 owner worker、锁外块 I/O、barrier 与有序 FLUSH |
| [Ext4 J3–J4 报告](../eval/qos/J3_J4_REPORT.md) | 异步 dirty throttle、批写、连续分配、强故障注入与性能矩阵 |
| [ProcessLifecycle 移植报告](../eval/qos/PROCESS_PORT_REPORT.md) | Stage 3–18 到 `ProcessMemory` 的移植与验证 |
| [进程锁边界修复报告](../eval/qos/PROCESS_LOCKFIX_REPORT.md) | G32 对凭据、调度权限与 LA64 共享 trap slot 的锁逆序和递归修复，以及定向验证边界 |
| [进程移植计划](PROCESS_LIFECYCLE_PORT_PLAN.md) | 移植范围与验收项 |
| [进程 probe 移植计划](../eval/qos/PROCESS_PROBE_PORT_PLAN.md) | `process_probe` 的边界与验证 |
| [进程模块改造验收](PROCESS_ACCEPTANCE.md) | 旧分支的阶段验收资料，用于追溯设计来源 |

## 过程、失败与证据

| 入口 | 用途 |
|---|---|
| [项目总总结](../eval/qos/PROJECT_SUMMARY.md) | 主时间线：适配、QoS、J0–J4、ProcessLifecycle 与最终状态 |
| [QoS 执行台账](../eval/qos/README.md) | 2026-12-18 执行阶段的文件地图与历史口径；阶段状态以工程总总结为准 |
| [证据账本](../eval/qos/evidence_ledger.md) | QoS 阶段的“声明—代码—实验—日志—结论”索引 |
| [QoS 工程贡献](../eval/qos/WP3_engineering_contributions.md) | 修复前后、公平对照及敏感数字的口径复核 |
| [QoS 失败与回退记录](../eval/qos/ARCH_REFACTOR_NOTES.md) | 持久性缺陷、未合入的修复、回退主线 |
| [FIFO 锁修复报告](../eval/qos/WP2_fifo_mutex.md) | Ext4 写锁抢锁饥饿的定位与同协议前后对照 |
| [H2 睡眠 handoff](../eval/qos/WP2_H2_sleep_handoff.md) | 机制线索成立但端到端未过门、代码已回退 |
| [H4 同 inode 前台优先](../eval/qos/H4_same_inode.md) | 独立消融 bit3 的负结果 |
| [LA64 QoS pilot](../eval/qos/WP3_la64_pressure.md) | 与 RV64 方向一致的有限样本结果 |
| [易失写缓存故障注入](../eval/qos/WP2B_powerloss_sim.md) | QoS 阶段发现的持久性缺陷及其局限 |
| [原始日志目录](../eval/qos/raw/) | QEMU/宿主原始输出，按阶段归档 |
| [结果目录](../eval/qos/results/) | CSV/JSON/汇总表；使用前看对应报告中的版本和样本说明 |

## 代码从哪里读

| 关注点 | 入口 |
|---|---|
| Workspace 与分层 | 根目录 `Cargo.toml`、`crates/` |
| 启动与评测装配 | `os/src/main.rs`、`crates/hx-arch/`、`os/src/trap/`、`user/src/bin/oscomp_runner.rs` |
| 进程与线程 | `os/src/task/`、`os/src/syscall/process.rs`、`os/src/syscall/thread.rs` |
| 地址空间与 VMA | `os/src/mm/`、`os/src/task/process.rs` 的 `ProcessMemory` |
| 同步与调度 | `crates/hx-sync/`、`crates/hx-sched/`、`os/src/sync/` |
| I/O 分类与消融开关 | `os/src/fs/qos.rs`、`os/src/fs/procfs.rs` |
| 页缓存与回写 | `os/src/fs/page_cache.rs` |
| Ext4 事务 worker | `os/src/fs/ext4/txn.rs`、`write.rs`、`os/src/drivers/block/virtio_blk.rs` |
| 协议栈、VFS、驱动契约 | `os/src/net/`、`os/src/fs/`、`crates/hx-vfs-core/`、`crates/hx-driver-core/` |
| 实测脚本 | `tools/oscomp/`、`eval/qos/experiments/` |

## 文档口径

- “已证”必须能追到被评提交、测试脚本和原始证据；“只得到方向性支持”不写成“已证”。
- J0–J4 的 **J3/J4 性能矩阵**绑定较早专用内核；它不能冒充当前代码快照的成绩。
- QoS 完整机制是负结果；FIFO SleepMutex 修复是工程正结果。两者不能合并成“跨层机制已降低尾延迟”。
- 原始日志和报告是事实来源；本索引、摘要或后续幻灯片若与证据冲突，先修文档，不修改历史数据。
