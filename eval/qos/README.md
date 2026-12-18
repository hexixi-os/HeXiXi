# `eval/qos/` — 跨层延迟分级证据包（2026-12-18 执行稿）

本目录按 `D:/workspace/core/计划书.md` 的优先级建立，绑定：
- 基线代码：`feat/fs-io-class` @ `6cc0d88d9a99484434fb81464dd546015cc7b5ac`
- WP1 机制改造：`a630a57158b0648f816caa2b020ea3e0d1c27305`
- 证据/数据提交：本目录所在提交（`git log -1 -- eval/qos`）

## 目录

| 路径 | 内容 |
|---|---|
| `WP0_baseline.md` | 基线冻结：环境、提交、构建命令/hash、实际重跑的回归、文档修订清单、统计口径与预注册门槛 |
| `evidence_ledger.md` | “声明 → 位置 → 代码 → 实现状态 → 测试/脚本 → 原始日志 → 结论”账本（WP0 主产物） |
| `mechanism_invariants.md` | 机制语义、不变量、正反用例、消融开关边界、等待分解定义、已知边界（WP1） |
| `experiments/qos_pressure.c` | RV64 QEMU 压力负载：Critical（latency_nice=-20）/Normal/N 个 Background（SCHED_BATCH），写小记录+fsync 与 24–72 MiB 后台写 |
| `experiments/run_pressure.sh` | 编译 guest、生成 128 MiB EXT4 镜像、启动带 `throttling.bps-write` 的 QEMU 一轮、校验退出 |
| `experiments/run_matrix.sh` | 交错轮次 A0/A4/A1 矩阵入口（参数化） |
| `experiments/parse_experiments.py` | 从 QEMU 原始日志解析 raw samples → CSV/JSON/Markdown；精确分位数与 bootstrap CI |
| `raw/baseline-6cc0d88d/` | 基线提交的宿主/ QEMU 原始日志、环境快照、内核 sha256 |
| `raw/wp1/` | `a630a571` 构建日志（SMP=1 RV64 内核 sha256 `82b3…a72f`）与改造后回归 QEMU 日志 |
| `raw/exp/` | 压力矩阵每个 QEMU 轮的完整串口日志（含原始样本、`/proc` 前后快照）；`matrix.log`/`matrix72.log` 为调度日志 |
| `results/matrix_summary.md` | 最终（同全局 dirty 预算的 72 MiB）矩阵自动汇总：分组分位数、CI、逐轮值、机制计数 |
| `results/matrix_runs.csv` / `matrix_samples.csv` / `matrix_summary.json` | 机器可读的逐轮指标 / 原始样本 / 分组汇总 |
| `results/calib24/` | 早期 24 MiB 工作量校准结果（后台未触及 64 MiB 全局预算，**不是公平主比较**，保留用于说明校准过程） |

## 一键复跑（在 WSL 仓库内）

```bash
cd ~/wt/wt-fs-io-class
export PATH="$HOME/.cargo/bin:$PATH"

# 1) 宿主不变量/回归（含新增 LWW、消融边界测试）
cargo test -p hx-sched
cargo test -p hx-sync
bash tools/oscomp/test_ext4.sh

# 2) 构建带 oscomp_runner+smp 的 RV64 内核（WP1 改造后）
mkdir -p ~/wt/qos-eval/wp1
make all SMP=1 KERNEL_OUT=~/wt/qos-eval/wp1/kernel-rv-smp

# 3) QEMU 回归（示例）
KERNEL=~/wt/qos-eval/wp1/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_fs_latency.sh
KERNEL=~/wt/qos-eval/wp1/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_sched_policy.sh
KERNEL=~/wt/qos-eval/wp1/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_sched_advanced.sh
KERNEL=~/wt/qos-eval/wp1/kernel-rv-smp bash tools/oscomp/test_vfs_abi.sh riscv64
KERNEL=~/wt/qos-eval/wp1/kernel-rv-smp bash tools/oscomp/test_basic_abi.sh

# 4) 压力矩阵 + 自动汇总（RV64 QEMU，SMP=2，256 MiB，盘写限速 2 MiB/s，5 轮交错，每轮 1.5s 预热+5s 测量）
KERNEL=~/wt/qos-eval/wp1/kernel-rv-smp bash eval/qos/experiments/run_matrix.sh matrix72 5 72 1500 5000 1 20000 256M 2 2097152
python3 eval/qos/experiments/parse_experiments.py eval/qos/raw/exp eval/qos/results --prefix matrix72-
```

注意：`run_pressure.sh` 通过 `/qos_config` 文件传参（`oscomp_runner` 不传递自定义 argv）。每轮结束后程序 `unlink` 后台文件并显式清理，避免 72 MiB 脏页在 teardown 阶段经限速盘刷出导致测量外的长尾；详见 `mechanism_invariants.md` §9。

## 最重要的结论（如实）

- **机制可检验性通过**：三个消融 bit 真正切换对应层；LWW owner 计数、配额/预留、回写代际、消融边界有宿主断言；新增等待分解/预约/限流/回写顺序计数在 QEMU 压力下非零变化；基线与改造后回归通过。
- **收益未证，当前短跑是负结果**：同全局 dirty 预算（`D=16384` 页）的 72 MiB 矩阵中，完整链路 A1 的 Critical fsync 尾部不优于最强局部基线 A4（仅块层/CPU 开）或 A0；后台有效进展也更差（详见 `results/matrix_summary.md`）。补充 3 轮 A2（去 CPU 提示）/A3（去块层）仍远差于 A0/A4，提示 dirty 分桶层开启本身与恶化同现。首要边界是 Ext4 全局 `Ext4Storage::write_lock` 把所有写路径串行化，`fsync_own_writeback` 占主导，块软件排队只占极小比例；跨层优先级不能绕过它。
- 本矩阵是**短跑校准证据**（每组 5 轮、数百次 fsync，未达计划书每组 ≥1000 次与真机门槛），不能替代正式主实验。
- 未完成：真机弱存储、掉电注入、LA64 本轮、观测开销量化、同 inode fsync 前台优先独立增量、A5 显式优先级对照。全部在账本中标“未证/待做”，不以历史数字补齐。
