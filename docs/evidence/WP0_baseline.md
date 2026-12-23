# WP0：基线冻结与环境（执行记录）

> 本文件记录 2026-12-18 实际复核的环境、提交、命令与原始日志位置。所有数字均能在 `raw/` 找到原始文件；没有原始记录的数字不进入主结论。

## 1. 待测基线

- 仓库：WSL2 `Ubuntu-24.04` 内 `~/wt/wt-fs-io-class`
- 分支：`feat/fs-io-class`（跟踪 `hexixi/feat/fs-io-class`）
- 执行开始时提交：`6cc0d88d9a99484434fb81464dd546015cc7b5ac`，工作区干净（`git status --porcelain` 空）
- 基线文档：`D:/workspace/core/计划书.md`、`D:/workspace/core/项目创新.md`（2026-12-18）
- 本次机制改造提交：`a630a57158b0648f816caa2b020ea3e0d1c27305`
  - 改动的内核源码：`os/src/fs/qos.rs`、`os/src/fs/page_cache.rs`、`os/src/fs/latency.rs`、`os/src/fs/procfs.rs`、`os/src/fs/ext4/native.rs`、`os/src/drivers/block/virtio_blk.rs`、`os/src/task/sched.rs`
  - 宿主测试：`tools/oscomp/tests/ext4_probe.rs`
  - 内核行为与基线提交的差异仅限上述 8 个文件（`git diff --stat 6cc0d88d..a630a571` 可复算）；评估脚本/数据在之后的提交中。

## 2. 环境快照（原始记录见 `raw/baseline-6cc0d88d/env.txt`）

| 项 | 版本/值 |
|---|---|
| 宿主 | Windows 11 + WSL2；Linux 6.18.33.2-microsoft-standard-WSL2，x86_64 |
| WSL CPU/内存 | 8 个逻辑 CPU；15.6 GiB RAM（WSL 可见） |
| 工具链 | rustc 1.64.0-nightly (f6f9d5e73 2022-08-04)，cargo 1.64.0-nightly；stable；1.98.1（LA64 用） |
| QEMU | RV64: 8.2.2 (Debian 1:8.2.2+ds-0ubuntu1.18)；LA64: 10.1.0 |
| C 交叉编译 | riscv64-linux-gnu-gcc 13.3.0（Ubuntu 13.3.0-6ubuntu2~24.04.1） |
| 镜像工具 | mke2fs 1.47.0 (5-Feb-2023)，e2fsck 1.47.0 |
| 构建命令 | `make all SMP=1 KERNEL_OUT=/home/rc/wt/qos-eval/baseline/kernel-rv-smp`（RV64, features=oscomp_runner,smp） |
| 基线内核 | 1,678,976 bytes，sha256 `25a4a59133c2ef88cbc55edeca7a9e98898cada593aef8cc843a0d04cec72d47` |
| 机制改造后内核 | 1,687,304 bytes，sha256 `82b3b867b7293c69694dac378b08ff7b584781975996ef62bd3fcb18015da72f`（`a630a571`，SMP=1，`docs/evidence/raw/wp1/build-rv-smp.log`） |

> 说明：`a630a571` 之后的本提交只增加 `docs/evidence/` 文档/脚本，不改变内核源码。若再次构建得到不同字节，请以 `git rev-parse HEAD` 与构建日志为准。

## 3. 基线回归（提交 6cc0d88d）

宿主：
- `cargo test -p hx-sched`：16 fair + 9 group + 4 scheduling = 29 passed，日志 `raw/baseline-6cc0d88d/cargo-test-hx-sched.log`
- `cargo test -p hx-sync`：13 passed，日志 `raw/baseline-6cc0d88d/cargo-test-hx-sync.log`
- `bash tools/oscomp/test_ext4.sh`：exit 0（含 ext4 持久化、fsync 全范围、后台回写、dirty 三类配额/预留/回写顺序），日志 `raw/baseline-6cc0d88d/test_ext4.log`

RV64 QEMU（基线内核，SMP=2，内存 1G 除另注；测试脚本在 `tools/oscomp/`）：
- `test_fs_latency.sh`：通过（fs-latency-ok），日志 `raw/baseline-6cc0d88d/fs_latency.qemu.log`
- `test_sched_policy.sh`：通过（sched-policy-ok），日志 `raw/baseline-6cc0d88d/sched_policy.qemu.log`
- `test_sched_advanced.sh`：通过（sched-advanced-ok），日志 `raw/baseline-6cc0d88d/sched_advanced.qemu.log`
- `test_vfs_abi.sh riscv64`（SMP=2）：通过，日志 `raw/baseline-6cc0d88d/vfs_abi_smp2.qemu.log`
- `test_basic_abi.sh`：通过，日志 `raw/baseline-6cc0d88d/basic_abi.qemu.log`

**未在本次基线复核中重跑**（旧数据不得直接进主结论）：页缓存 −67.9% 对照、低内存/共享零页数字、LA64 QEMU 回归、真机测试、掉电测试、官方 basic 全量矩阵、观测开/关开销。它们在证据账本中标为“待复核/未证”。

## 4. 本次复核发现的高风险文档表述与修正

| 问题 | 位置（原文档） | 处理 |
|---|---|---|
| `latency_nice` 与主线 Linux ABI 未区分 | `项目创新.md` §2.1、§3.1、§6.3、§4.1；设计文档 v2 摘要 | 在 `项目创新.md` 开头“口径与证据边界”与 §2.1 明确：`latency_nice`（`SCHED_FLAG_LATENCY_NICE=0x80`、VER2 扩展字段）为自定义/AOSP 风格扩展，非主线 Linux ABI；自定义 `sched_group`（syscall 1050）单列兼容性边界。 |
| “实测”未区分环境 | `项目创新.md` §9 说“QEMU/WSL 趋势”，但正文多处“实测” | 在开头口径处统一：本文性能数字除非明确写“真机”，均为 WSL 宿主或 QEMU 8.2.2 RV64 仿真趋势/回归，不代表真实硬件；宿主测试与 QEMU 分开标注。本次无真机数据。 |
| “低开销”“低锁竞争”等未量化措辞 | `项目创新.md` §0、§2.2、§2.7、§4.4、§6.1、§7 | 删除/限定“低开销/低锁竞争/完整 QoS”断言，改为“采样可关闭，开销未在本轮量化”；测试只证明功能可关闭/计数可用，不证明低开销。§3.6 的 QEMU 8.4/33.6/50.3 ms 旧调度 p99 数字未重跑，降级为待复核趋势，不进入主结论。 |
| “脏页升级优先/任何写不能降级 Critical” | `项目创新.md` §2.4、§4.1、§4.3；实现原为历史最高 class | 本次按计划书风险条修订为 last-writer-wins（见 `mechanism_invariants.md` §2）：低等级覆盖迁移计数，写净/截断清除 owner；文档同步修改。 |
| 未移植进程阶段仍列已实现 | `项目创新.md` 开头与 §2.3 末尾 | 保留“待移植/未完成”标注（开头与 §10 已有），未将其纳入本次结论；设计文档旧状态中的“尚未做”列表（CBS/准入/RT throttling/组调度）与当前分支实际实现不一致，按 `docs/TEST_STATUS.md` 与代码为准——本次已通过 `sched_policy`/`sched_advanced` QEMU 回归，CBS/准入/RT throttling/组调度存在；具体亚毫秒绝对保证仍需实测边界说明。 |
| 证据数值无可追溯原始记录 | 全文多数历史数字（4096 段 MADV −96.4%、共享零页 −97.56%、fork 643× 等） | 统一标为“历史记录/未在本次复核”，不进入本轮主结论表；需要时按 `docs/TEST_STATUS.md` 对应日志复核，缺原始文件的进“待复核”。 |

## 5. 统计口径（预注册）

- **精确样本分位数**：对原始 `total_ns` / `fsync_ns` 排序，使用 nearest-rank：`sorted[ceil(p*n)-1]`。报告 p50/p90/p99/max；p999 仅在样本数 n≥1000 时报告，否则不报（避免不可靠尾部）。
- **直方图分位数**（`/proc/fs_latency`、`/proc/sched_latency`）：2 的幂桶下界估计（返回 `1<<(b-1)`），只能用于机制计数趋势，不能与精确样本分位数混用；主结果用 raw samples 精确统计。
- **重复与区间**：每个实验组独立启动/轮次 ≥3；轮次间交错组别减少时间漂移；原始样本合并后报告分位数并给 deterministic percentile bootstrap 95% CI（2000 次重采样，seed=20261218）；同时给出逐轮值便于看稳定性。
- **异常值**：不剔除原始样本；如需汇总说明，以每轮 p50/p99 与全部 max 同时呈现，不以最佳轮次代替整体。
- **初步门槛（预注册，不可事后改）**：相对最强局部基线 A4/A0，Critical fsync 至少一个尾部分位（p99 或 p999）下降 ≥15%，总吞吐下降 ≤10%，Background 持续有进展，且无正确性失败，才认为机制有效性达标。若样本不足/不显著，结论为“未证/负结果”，不得改写门槛。本次为**短跑校准级**（见 `results/matrix_summary.md`），不满足正式主实验的 ≥1000 样本/组门槛时只报告为“初步 QEMU 短跑”，不当作最终证明。

## 6. 续篇（2026-12-18 晚）：FIFO SleepMutex 修正

- 追加代码提交：`25da1ad781359363fa48ff810bb5ae730361ad1c`（`crates/hx-sync/src/sleep_mutex.rs`）：SleepMutex 改为 FIFO ticket lock，修复 Ext4 全局 `write_lock` 上的抢锁饥饿。
- 最终实验内核：`~/wt/qos-eval/wp2/kernel-rv-smp`，sha256 `050a00645e22e142e8ec140807fad1066d63b06ffd819119a03618d01cb3d88c`；SMP+LOCKDEP 构建 sha256 `016e88406a86c5d6fb262883191dc329c0d9f1e4df788d562d177223692445d9`。构建/回归原始日志见 `raw/wp2/`。
- 最终同协议矩阵（FIFO 内核）覆盖先前主结果；`results/a630_pre_fifo/` 保留前序（`a630a571`）结果用于对比。结论仍是负向（A1 差于 A4/A0），详见 `WP2_fifo_mutex.md` 与 `evidence_ledger.md` C19/C11。
