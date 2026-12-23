# H4：同 inode fsync 前台优先独立实验（2026-12-19，wp5）

- 目的：把“fsync/msync 前台优先（每页取得 inode writeback reservation）”从 dirty 配额/类顺序里**独立**出来验证，避免把 A1 与 A4 的整体差异误归给前台优先。
- 内核：`~/wt/qos-eval/wp5/kernel-rv-smp`（sha256 `3fdb3cf0…dd4a14`）。在最终 wp3 代码上加**独立消融 bit3**（`ABLATE_FSYNC_PRIORITY=1<<3`），只关闭“每页前台优先”：dirty 预留/类顺序仍启用，但 Background batch 整批持有 inode writeback reservation；默认 mask=0 不受影响。宿主测试更新并通过。
- 负载（`experiments/qos_h4_msync.c` / `run_h4.sh`）：所有线程共享**同一个 72MiB inode**；Background（SCHED_BATCH）顺序 pwrite `[0,72MiB)`；Critical（SCHED_OTHER + latency_nice=-20）只写该 inode 尾部专用页（`mmap(MAP_SHARED)`，offset=72MiB），然后 `msync(addr,4096,MS_SYNC)`——只刷这一页范围，不刷全 inode；无 Normal 线程。RV64 QEMU SMP=2/256MiB/写限速 2MiB/s；warmup 1500ms + 测量 5000ms；三组各 3 轮交错。
- 原始日志：`raw/exp/h4-{full,priooff,dirtyoff}-r{1,2,3}.log`；汇总 `results/h4_same_inode_summary.md`；分析脚本 `experiments/analyze_h4.py`。

## 结果

| 组 | 处理 | 轮数 | Critical n | msync p50 | p90 | p99 | max | 后台 MiB/s | 最长无进展 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| full | mask=0，dirty 开 + 每页前台优先 ON | 3 | 38 | 91.62 ms | 1048.51 ms | **1833.75 ms** | 1833.75 ms | 10.82 | 30.4 ms |
| priooff | mask=8，dirty 开 + bit3 关闭前台优先 | 3 | 114 | 133.08 ms | 152.61 ms | 176.28 ms | 187.99 ms | 11.00 | 341.8 ms |
| dirtyoff | mask=4，dirty 全关（对照） | 3 | 230 | 15.00 ms | 125.84 ms | 135.79 ms | 172.75 ms | 13.42 | 195.5 ms |

逐轮 full msync p50/p99：95.8/1048.5、86.8/1267.6、73.5/1833.8 ms；priooff：135.7/188.0、132.6/162.8、131.8/176.3 ms。full 每轮 n=12/14/12，priooff n=38/38/38，dirtyoff n=78/78/74。

机制计数（逐轮均值）：full `reservation_foreground_waits≈18.7`、`background_yields≈66`、`background_taken≈20.7`、`dirty_throttle_background≈9756`；priooff 对应 48.0 / 6310 / 97626 / 9956；dirtyoff 164.3 / 324 / 4987.7 / 97。H1 `ext4_write_lock_critical` 三组均仅 0.07–0.15 ms，不是主因；主要等待表现为 `fsync_own_writeback` 与块设备服务（同 inode 并发写回/2MiB/s 限速下的同步 flush 队列）。

## 判定（预注册：完整 vs 仅关前台优先，尾部分位改善 ≥15% 且吞吐下降 ≤10% 才算 H4 独立增量）

**H4 失败（负结果）**：
- full 相比 priooff，p50 中位数更低（91.62 vs 133.08 ms）但 **p99 反而从 176.28 ms 恶化到 1833.75 ms**（约 10.4×），每轮 p99 都 >1s；无“尾部分位改善 ≥15%”。
- full 的 Critical 完成数只有 38/3 轮 vs priooff 114/3 轮（dirtyoff 230），说明每页优先让 Critical 自身大量时间落在长时间的 own-writeback/设备等待里；吞吐三者接近 10.8–13.4 MiB/s，但尾部与完成数明显不佳。
- 因为 full 与 priooff 都保留 dirty 预留/类顺序，差异只能是“前台优先/批次 reservation 粒度”及由此引发的并发时序；结论是**该实现下前台优先不是收益来源，且可能使同 inode tail 变差**。不能把 H4 的 median 变化对外宣称为成功，也不能把 dirtyoff 的低延迟归功于前台优先（dirtyoff 根本没启用它）。
- 局限：Critical 样本少（full 38）、msync 受同 inode 大并发写回/设备限速影响；只做了这一种映射范围负载，未定位全部机制（例如同步 `sync_device` 与后台 device queue 的交互），所以这是**可证伪的失败实验**而非精确因果分解。新 bit3 保留在源码中只为复现该负结果；默认 mask=0 行为未变（此前所有矩阵/回归在 bit3 引入前，wp6 回归在其引入后复验）。

## 结论

同 inode fsync 前台优先没有独立端到端收益；最终不宣称该支撑机制有效。后续若要研究，应先解决共享 inode 的并发写回/块设备同步 flush 结构，而不是继续调 reservation 粒度。
