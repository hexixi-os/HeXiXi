# 2 分钟演示脚本（现场/录屏）

> 目标：2 分钟内讲清“问题是什么新机制带来的，代价是什么”，并诚实展示负结果与修复。**所有数字来自脚本/原始日志，不许临场手改数值；演示失败直接退回预录原始日志与 `results/` 图表。**

## 演示前准备（不占 2 分钟）

在 WSL 仓库 `~/wt/wt-fs-io-class`：

```bash
export PATH="$HOME/.cargo/bin:$PATH"
export KERNEL=~/wt/qos-eval/wp3/kernel-rv-smp   # 最终代码 HEAD(fefb1d96) 内核，sha256 73e9e5a6…40d7be
```

若要现场重跑短版（每个约 10 秒：warmup 500ms+测量 2500ms；共 3 组 ≈35s）：

```bash
for spec in "demo-a0 7" "demo-a4 4" "demo-a1 0"; do
  set -- $spec
  bash docs/evidence/experiments/run_pressure.sh "$1" "$2" 500 2500 1 72 20000 256M 2 2097152
done
python3 docs/evidence/experiments/parse_experiments.py docs/evidence/raw/exp docs/evidence/results --prefix demo-
```

- 运行日志：`docs/evidence/raw/exp/demo-a{0,4,1}-r1.log`（含每一条 Critical fsync 原始样本和 `/proc` 前后快照）。
- 若现场 QEMU 失败/超时：直接用已归档的 `results/a630_pre_fifo/matrix_summary.md`、`results/matrix_summary.md`、`results/h1_lock_wait_summary.md`、`results/h2try/matrix_summary.md` 和 `results/charts/*.svg` 讲述，并声明“以下为预录原始数据”。

## 2 分钟时间线（建议照读）

**0:00–0:25｜问题与机制**
- 展示 slide/`mechanism_model_v2.md` 的因果图。
- 口播：“目标场景是弱存储、小内存、多任务混跑的轻量单体内核。线程用调度属性（SCHED_BATCH/RT 或 `latency_nice<0`）表达 Critical/Normal/Background，同一 class 语义派生到块队列、脏页预算/回写与 fsync 预约；核心问题是这个跨层分级到底有没有端到端收益，代价是什么。”

**0:25–0:55｜压力下发生什么**
- 打开 `results/matrix_summary.md`（或 `results/charts/critical_fsync_tail.svg` / `tradeoff.svg`）。
- 指出：72MiB 后台写、盘限速 2MiB/s、SMP=2/256MiB、A0/A4/A1/A2/A3 各 10 轮交错；Critical 小写入+fsync。对比 A0（全关，灰）A4（去 dirty，蓝）A1（完整，红）。
- 口播关键数字：“最终 FIFO 内核 10 轮正式扩样下，A1 Critical fsync p50/p99/p999 = 15.42/63.72/200.03 ms（n=2078），弱于 A4 10.43/24.01/37.19 ms（n=1465）和 A0 9.41/22.53/113.06 ms（n=1377）；A1 后台吞吐 8.80 MiB/s，低于 A4 13.28 / A0 13.27；A1 最长无进展 3.0s vs 0.35s。完整链路没有带来收益，这是负结果。”

**0:55–1:20｜为什么（机制归因/模型）**
- 打开 `results/h1_lock_wait_summary.md`。
- 口播：“H1 按任务 IoClass 记录 Ext4 全局 `write_lock` 等待：Critical 等待均值 A1 10.96ms > A4 7.01 > A0 4.96ms，p99 桶下界 33.6 > 16.8 > 8.4ms；而块软件排队三组都只有 0.035–0.038ms，不解释毫秒级尾部。模型 v2 预测正确：瓶颈是共享 Ext4 事务锁，且 Background 自限流在调用线程同步做 Ext4 事务增加了锁队列（A1 `dirty_throttle` 21868 次 vs A4 206/A0 376）。”

**1:20–1:40｜我们真正修好了什么**
- 打开 `WP2_fifo_mutex.md` 前后对比表。
- 口播：“定位到 `SleepMutex` 允许运行中后台循环反复抢锁（barging），把 Critical fsync 饥饿到 103/952ms。改成 FIFO ticket lock（释放时按票交接）后，5 轮同协议 A1 p50/p99 分别降到 18.81/64.02ms（−82%/−93%），10 轮扩样为 15.42/63.72ms；所有组绝对延迟大幅下降，SMP+LOCKDEP 回归通过。这是可复现的公平性工程修复，但不是跨层机制收益。”

**1:40–2:00｜代价、失败与结论**
- 指向 `results/h2try/matrix_summary.md` 与 `WP2_H2_sleep_handoff.md`。
- 口播：“按模型尝试 H2：后台写者超限时真正睡眠、worker 刷脏。A1 p99 从 5 轮 FIFO 的 64.02 降到 25.37ms，但仍差于 A4 21.48ms，且后台吞吐 3.57 vs 13.25 MiB/s（−73%），未过预注册 ≥15% 尾收益/≤10% 吞吐损失门，已回退。结论：不能说跨层分级已有收益；可说的是 FIFO 锁公平性修复、LWW owner/预留/回写语义与可观测消融方法。下一步若继续，必须从根因（Ext4 全局写锁分片/取消或新协调机制）突破，而不是继续调优先级。”
- 收尾展示 `evidence_ledger.md` 与 `raw/`，强调“每个数字能追到提交、脚本、原始日志”。

## 备用证据（若被问）

- 为什么不是 CPU/块层解释？A2/A3（仍 dirty 开）19.79/78.95、19.88/61.65ms，仍与 A1 同档差于 A0/A4；块软件排队仅 µs 级；H1 锁等待按 A1>A4>A0 排序。
- 为什么之前说 103ms？那是 FIFO 修复前 `a630a571`；已归档 `results/a630_pre_fifo/`，同协议可比。
- 观测是否拖慢结果？`results/observation_overhead.md` + `results/stats0/`：on/off 差异不一致且主结论在 stats off 下仍成立；不宣称低开销。
- 为什么没有真机/掉电？尚未完成，在报告局限性中明确标未证；不得用 QEMU 趋势代替真机。
