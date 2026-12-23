# 跨层延迟分级：机制模型 v2（2026-12-18 负结果修订）

- 适用项目：HeXiXi OS `feat/fs-io-class`
- 模型版本：v2（取代设计稿/`项目创新.md` 早期隐含的 v1“分级即收益”模型）
- 证据绑定提交：基线 `6cc0d88d`；WP1 `a630a571`；FIFO 锁修正 `25da1ad7`；证据 `7befca8e`、`f4cfc237`
- 证据位置：`docs/evidence/results/matrix_summary.md`（最终 FIFO 矩阵）、`results/a630_pre_fifo/`（修正前）、`WP2_fifo_mutex.md`、`evidence_ledger.md`
- 结论先行：**负结果不是“再跑多几轮”的问题，而是 v1 模型漏掉了两个真实机制：共享 Ext4 事务锁的排队/公平性，以及后台自限流产生的额外锁事务。v2 把它们纳入因果模型，并相应下调主张、改写下一步实验。**

## 1. v1 隐含模型与它的证伪

v1（早期设计/叙事）的简化因果链：

```
设置 latency_nice/SCHED_BATCH
  → 派生 IoClass
  → CPU 短片 + 块队列优先 + 脏页预留 + fsync 前台优先
  → Critical fsync 尾延迟下降，后台仍前进
```

它隐含的假设及本轮证据：

| 编号 | v1 隐含假设 | 证据 | 状态 |
|---|---|---|---|
| A1 | 各层 class 优先级叠加即可改善端到端 Critical fsync | `a630` 前序 A1 p50/p99=103.15/951.99 ms，显著差于 A4 46.28/276.56、A0 29.09/270.95 | **被否证（至少不充分）** |
| A2 | 后台回写只是块设备/CPU 竞争者 | 等待分解：`fsync_own_writeback` 主导（10–100ms 级），`block_software_queue` 仅约 40–57 µs 平均、设备服务约 0.3–0.6 ms 平均 | **被否证**：真正共享瓶颈是 Ext4 `Ext4Storage::write_lock` 串行事务，而非块软件队列 |
| A3 | 锁是可睡眠互斥量即可，无需公平性建模 | 原 `SleepMutex` try-acquire+`wake_one` 允许运行中任务反复插队（barging）；FIFO 修正（`25da1ad7`）使 A1 p50 103.15→18.81ms、p99 951.99→64.02ms | **修正**：锁公平性是模型必须包含的变量，不是实现细节 |
| A4 | 限制 Background 脏页上限 D/4 只会让系统更稳，不妨碍 Critical | FIFO 后 A1/A2/A3（dirty 开）约 18.8–19.9ms p50、61.6–78.9ms p99；A4/A0（dirty 关）约 11.7–13.9ms p50、24.2–24.8ms p99。A1 每轮 `dirty_throttle_background` 平均数 6170 次 vs A4 29 / A0 45 | **需加入反馈项**：Background 自限流在后台调用线程上下文同步执行 Ext4 事务，增加 `write_lock` 事务率/队列，从而放大 Critical fsync 的 own writeback 等待；限制更紧反而可能更伤 Critical |
| A5 | fsync 前台优先只需按页预约即可显著改善 Critical | 主矩阵用分离 inode（同 inode 则 fsync 按 POSIX 语义会刷该 inode 全部脏页，校准 calib-a1 出现单次 68s）；同 inode 前台优先独立增量仍未做 | **未证/待专门实验** |
| A6 | 绝对延迟下降等于相对局部基线有收益 | FIFO 对所有组均大幅降延迟，但 A1 相对 A4 仍 p50 +35%、p99 +159%、后台吞吐 −39% | **被否证**：必须比较最强局部基线（A4/A0），不能拿“比修复前好”冒充机制收益 |

## 2. v2 模型：把锁与自限流反馈纳入因果链

### 2.1 Critical fsync 延迟的组成模型

对一次 Critical fsync（inode i）在 FIFO 修正后的时间近似分解：

```
T_fsync_i  ≈  W_res_i            （等待该 inode 的回写预约；后台批次按页让位）
             + W_write_lock       （Ext4 全局事务锁 FIFO 排队等待）
             + T_own_ext4         （在锁内执行：数据块写入 + inode 元数据更新）
             + W_block_sw + W_dev （块软件排队 + 设备服务；当前只占小项）
             + W_flush            （元数据写入 + FLUSH）
             + W_cpu              （CPU 调度/抢占；latency_nice 主要作用于此）
```

v1 只优化了 `W_res_i`、`W_block_sw/W_dev`、`W_cpu`，却把 `W_write_lock` 与 `T_own_ext4` 当成常量。实测（FIFO 后各 5 轮合并 `fs_latency` 直方图均值，含各任务混合；单位约 µs）：

| 组 | block 软件排队均值 | 设备服务均值 | fsync_own_writeback 均值 | fsync total 均值 | Critical p50 / p99（精确样本） |
|---|---:|---:|---:|---:|---:|
| A0（mask 7 全关） | 40.4 | 294.2 | 11,132 | 14,452 | 11.68 / 24.21 ms |
| A4（mask 4 去 dirty） | 41.6 | 299.8 | 12,062 | 15,586 | 13.89 / 24.76 ms |
| A1（mask 0 完整） | 45.0 | 460.7 | 18,183 | 21,063 | 18.81 / 64.02 ms |
| A2（去 CPU） | 45.8 | 590.3 | 21,683 | 24,639 | 19.79 / 78.95 ms |
| A3（去块层） | 44.7 | 449.8 | 17,471 | 20,409 | 19.88 / 61.65 ms |

解释：
- 块软件排队在五组都只有 ~40–46 µs 均值，几乎不解释毫秒级尾部；设备服务差异（A1 0.46ms vs A4 0.30ms）存在，但远小于 own writeback 的 18.2ms vs 12.1ms。**把调度优先级继续做在块队列上，不能消除 Ext4 事务锁瓶颈。**
- A1 的 `fsync_own_writeback` 均值比 A4 高约 51%（18.18 vs 12.06ms），与 Critical p50 高约 35% 同向；FIFO 修正后剩余差异主要来自锁内事务等待/持有时间变长。

### 2.2 锁排队模型与 FIFO 修正

设 `write_lock` 是单一服务台，FIFO 队列；每个事务（一次 `write_file_range`/`truncate_inode` 等）服务时间 `S_j`，到达率 `λ`。FIFO 下某请求的锁等待：

```
W_write_lock ≈ Σ_{j in queue ahead} S_j
```

- **修正前（barging）**：`SleepMutex` 释放后只 wake 一个 waiter，但运行中后台循环可抢在它之前再次拿锁。等待不是 FIFO 的有界前面人数，而是近似随机多次重试 → `W_write_lock` 可达数十到数百 ms。FIFO 修正（`25da1ad7`）后 waiter 按 ticket 顺序进入，消除饥饿，所有组延迟大降；**但 FIFO 不能降低 `λ×S` 的队列负载**。
- **dirty 开时的反馈**：Background 写者超过 `D/4` 后，在自己的 SCHED_BATCH 用户线程内逐批同步回写（`throttle_dirty(Background)` → `writeback_class_some` → 每页 Ext4 `write_file_range`）。因此 A1 每轮 `dirty_throttle_background` 均值约 6170 次（A4 约 29），后台线程成为频繁的 `write_lock` 请求者；A1 后台 throughput 8.03 vs A4 13.18 MiB/s，Critical p50/p99 也因多排队的 `S_j` 更差。**限制 Background 脏页本意是给 Critical 留内存余量，但实现把刷脏事务放进调用线程，产生了“限得越紧、锁竞争越高、Critical fsync 越慢”的负反馈。**
- A4（dirty 关）只在全局 dirty 预算（D=16384 页）超过时才偶发全局节流，后台写者更少主动做同步事务，因此 Critical 较好。A2/A3 仍带 dirty，故仍差；CPU 片提示或块层优先都不是主因（A2 vs A1、A3 vs A1 同档；A4 vs A0 差在 CPU/块层小项）。
- **A1 中 `reservation_foreground_waits` 低（~7/轮）不能说明 fsync 快**：它只说明 inode 写回预约等待少；耗时在 `fsync_own_writeback` 里的 Ext4 `write_lock` 排队（该直方图没有把锁等待单独拆出，见 §4 下一步）。

### 2.3 哪些结论现在可以稳定地说

1. **有收益的工程修复**：`SleepMutex` FIFO ticket lock 消除了锁抢占饥饿；同协议下所有组 p50/p99 显著下降（A1 p50 −81.8%、p99 −93.3%，A4/A0 也下降 60–91%）。这是可复现的工程/公平性贡献，不依赖“创新”叙事。
2. **机制可检验性成立**：消融 bit、LWW owner 不变量、等待分解、限流/预约/回写计数都真实变化；但是**可观测不等于有效**。
3. **原主创新主张（完整链路带来端到端尾延迟收益）在当前实现+Ext4 上为负**：A1 差于 A4/A0；不能对外宣称收益或“完整 QoS 保证”。
4. **v2 预测**：只要 `W_write_lock` 由后台同步事务主导，任何仅改 CPU 片/块队列/FS 类优先级的调整都不会把 A1 拉到 A4 之前；要获得收益，必须直接减少 Critical fsync 前方的 Ext4 事务队列或消除后台自限流的同步事务放大（见 §3）。

## 3. 基于 v2 的下一步假设与判据（预注册）

### H1（归因确认，先做）：Ext4 `write_lock` 等待是剩余差异的主因
- 改动/观测：在 `SleepMutex` 或 `Ext4Storage::write_lock` 外增加按等待者类别的 `wait_ticks/count`（可在不改变调度的情况下记录）；同时统计 A1/A4 每轮后台同步 Ext4 事务数（可按 `write_file_range` 入口计数）。
- 预测：A1 的 `write_lock` 等待均值/尾部显著高于 A4；关闭 dirty（A4）后该等待显著下降；A2/A3 与该等待仍相关，而 block 软件队列项保持 ~µs 级。
- 证伪：若 A1/A4 的 `write_lock` 等待相同而 A1 仍慢，则第一根因不在锁，需要转向设备服务/调度/元数据路径；不得继续宣称锁模型成立。

**H1 执行结果（2026-12-18 晚追加，已通过）**：在 FIFO 内核上仅增加观测（提交 `fefb1d96`：`Ext4Storage::lock_write()` 按调用任务 `IoClass` 记录 `ext4_write_lock_{background,normal,critical}` 直方图），同协议跑 A0/A4/A1 各 3 轮（内核 sha256 `73e9e5a6…40d7be`，日志 `raw/exp/h1-*`、`raw/wp3/`，汇总 `results/h1_lock_wait_summary.md`）。结果完全按预测方向排序：

| 观测（3 轮合并；`sum_ns/count` 为等待>0 的均值） | A0 mask=7 | A4 mask=4 | A1 mask=0 |
|---|---:|---:|---:|
| Critical 的 Ext4 write_lock 等待均值 | 4.96 ms | 7.01 ms | **10.96 ms** |
| Critical write_lock 等待 p99 桶下界 | 8.4 ms | 16.8 ms | **33.6 ms** |
| Background 的 write_lock 等待均值 | 1.99 ms | 2.47 ms | **5.81 ms** |
| Normal 的 write_lock 等待均值 | 4.24 ms | 6.55 ms | **7.58 ms** |
| `fsync_own_writeback` 均值（所有任务） | 6.81 ms | 10.00 ms | **16.56 ms** |
| `block_software_queue` 均值 | 0.035 ms | 0.036 ms | 0.038 ms |
| `block_device_service` 均值 | 0.222 ms | 0.247 ms | 0.471 ms |
| `dirty_throttle` 次数（3 轮合计） | 376 | 206 | **21868** |

H1 在未参与拟合的新观测上证实 v2 的定量方向预测：A1 > A4 > A0 的 write_lock 等待及尾部与 `fsync_own_writeback` 排序一致；块软件排队仍为 ~35–38 µs，不能解释毫秒级尾部；dirty 开的 A1 产生约百倍于 A4 的限流调用。由此可以判定“剩余差异主因是 Ext4 write_lock 等待（含 Background 自限流放大）”而不是块层队列。H2 尚未实施，因此机制收益仍未证，下一步按 H2 预注册门槛尝试解耦。

### H2（候选修复）：解耦 Background 自限流与 Ext4 事务锁
- 方向：Background 超限时不要在用户后台线程直接执行同步 Ext4 事务；可以让后台写者进入可被唤醒的睡眠/等待（真正 park，而非忙让出），由内核 worker 批量执行；或显著增大 Background 自限流批大小并确保锁持有者按 FIFO 让位，降低事务到达率 λ。不要重复已失败的 `suspend_current_and_run_next` 忙让出 handoff（`results/wp2btry/`，A1 退化到 p50≈2.55s）。
- 预测（按计划书预设门不可事后改）：A1 相对最强局部基线 A4 的 Critical fsync p99 或 p999 下降 ≥15%，后台吞吐下降 ≤10%，后台持续进展（最长无进展不显著恶化），无任何正确性回归。
- 若 H2 达成：主创新候选可重新表述为“类感知脏页预留 + 锁/回写协调，且不牺牲后台进展”，并补齐同 inode fsync 优先、真机弱存储、≥1000 次/组×≥5 轮。
- 若 H2 不达成或收益不稳定：按计划书 §2.3/§3.2 将主创新重定位为“失败/条件性机制研究 + 工程贡献（FIFO 锁公平性、观测/消融方法）”，不继续堆功能；这仍是合法结论。

**H2 执行结果（2026-12-18 晚追加，未通过，已回退）**：用真正的 wait-queue park（专用 `DIRTY_ROOM_WAKE`，2ms 重新检查，worker 每轮唤醒；非 wp2btry 的忙让出）在 `page_cache.rs::throttle_dirty(Background)` 临时实现“后台写者超限时睡眠、worker 刷脏”，构建于 wp4 内核（sha256 `420dca7c…7d09ac`；`raw/wp4/build-rv-smp.log`），A0/A4/A1 各 3 轮交错（`raw/exp/h2try-*`、`results/h2try/`、`WP2_H2_sleep_handoff.md`）：

| 组 | Critical n | fsync p50 | fsync p99 | 后台用户吞吐 MiB/s |
|---|---:|---:|---:|---:|
| A0 | 352 | 11.00 ms | 20.85 ms | 13.27 |
| A4 | 477 | 11.20 ms | 21.48 ms | 13.25 |
| A1 | 703 | 12.95 ms | 25.37 ms | **3.57** |

相对 FIFO A1，H2 把 p50 18.81→12.95ms（−31%）、p99 64.02→25.37ms（−60%），方向符合 v2；但相对 A4/A0：A1 p50 仍高约 16–18%、p99 仍高 18–22%，未达“至少一个尾部分位改善 ≥15%”，且后台吞吐下降 73%（远超 ≤10% 门）。H2 后 H1 探针显示 Critical write_lock 等待 A1 已降到 ~6.5ms（A0 6.8/A4 7.8，直方图混任务），剩余差异转向调度/设备/flush 小项，说明 H2 确实移除了大部分锁竞争但不能转化为优于基线的端到端收益。**判定：H2 失败，已回退 page_cache 临时修改、未进入最终代码；主创新按计划书重定位为条件性/负机制研究 + 工程贡献（FIFO 锁公平性、LWW 语义、观测与消融方法），停止继续堆功能。**

### H3（边界）：块层 priority 的适用条件
- 预测：只有在 `W_write_lock`/其他上层串行点不再是主导（例如每 inode/多队列或去共享事务锁、或人为制造块设备队列积压）时，块层 class 优先级才对尾延迟有可测增量；在当前共享 Ext4 锁 + 72MiB 压测下块层贡献可忽略。
- 验证方式：未来在无共享写锁路径或受控块层排队实验中比较 A3 vs A1/A4；当前不把“块层优先有效”作为已证结论。

### H4（未证但保留候选）：同 inode fsync 前台优先
- 专用实验：让 Background 回写只刷某 inode 的部分脏页，Critical 只写同 inode 的另一页并 fsync；**注意 POSIX fsync 会刷该 inode 全部脏页**，因此预期收益上界受整 inode 脏页量与 Ext4 写锁限制，可能仍为负。只有它单独显示可重复的等待下降才算机制增量。

## 4. 模型对应的设计/文档修订

- `项目创新.md` §0：更新为 v2 结论（FIFO 工程修复已证、主创新收益仍负/未证、剩余锁竞争模型与 H1/H2）。
- `mechanism_invariants.md` §1–§9：保留不变量/边界/消融语义；§9 边界加入 SleepMutex FIFO 修正与 v2 锁队列模型；`research model` 不再假设 class 优先级能穿透 Ext4 事务锁。
- `evidence_ledger.md`：C19 记 FIFO 修复（已证工程），C20 记失败 handoff（负证据），C11 保持“未证/负结果”，新增本模型文档引用。
- `WP2_fifo_mutex.md`：完整记录修复、前后对比、失败实验与后续建议。
- 对外口径（答辩/申报）：
  - ✅ 可以说：“实现了线程级延迟分类、逐页 LWW owner、预留与回写预约、可关闭观测和逐层消融；发现并修复了 SleepMutex 抢锁饥饿（QEMU 同协议 p99 改善 93%），给出了可复现负结果与机制模型 v2。”
  - ❌ 不能说：“跨层延迟分级已降低 Critical fsync 尾延迟/完整 QoS 保证”；也不能拿 FIFO 修复前后的改善冒充跨层机制收益。
  - 下一步只说：“将按 H1/H2 验证锁竞争模型；若不能使 A1 优于 A4/A0，则主创新按计划书降级为条件性机制/工程贡献。”

## 5. 版本记录

| 版本 | 日期 | 依据 | 主要变化 |
|---|---|---|---|
| v1 | ≤2026-12-18 白天 | 设计稿、历史回归 | 假设 class 贯穿各层即可带来尾延迟收益；锁定为“候选”，但隐含收益预期 |
| v2 | 2026-12-18 晚 | a630 负结果 + FIFO 修正实验 + `f4cfc237` | 显式建模 Ext4 `write_lock` FIFO 队列、SleepMutex barging/公平性、Background 自限流事务放大；下调主张；新增 H1/H2/H3/H4 可证伪预测与门槛 |
