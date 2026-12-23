# H4 同 inode fsync/msync 前台优先独立实验（wp5，RV64 QEMU）

内核：`~/wt/qos-eval/wp5/kernel-rv-smp`（sha256 `3fdb3cf0…dd4a14`；HEAD + 新的独立消融 bit3：只关闭每页前台优先/让 Background 批次整批持有 inode writeback reservation）。负载：所有线程共享同一 72MiB inode；Background SCHED_BATCH 顺序 pwrite；Critical `SCHED_OTHER+latency_nice=-20` 只写 mmap MAP_SHARED 的尾部专页并 `msync(…,4096,MS_SYNC)`（只 sync 该范围，不刷全 inode）。RV64 QEMU SMP=2/256MiB/写限速 2MiB/s，warmup 1500ms + 测量 5000ms；三组各3轮交错。

| 组 | 处理 | 轮数 | Critical n | msync p50 ms | p90 | p99 | max | 后台 MiB/s | 最长无进展 ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| full | dirty开 + 每页前台优先 ON | 3 | 38 | 91.62 | 1048.51 | 1833.75 | 1833.75 | 10.82 | 30.4 |
| priooff | dirty开 + bit3 关闭前台优先 | 3 | 114 | 133.08 | 152.61 | 176.28 | 187.99 | 11.00 | 341.8 |
| dirtyoff | dirty全关 | 3 | 230 | 15.00 | 125.84 | 135.79 | 172.75 | 13.42 | 195.5 |

## 逐轮 msync p50/p99 (ms) 与关键机制计数（逐轮合并/均值）

- **full** 逐轮 n/p50/p99: n=12/p50=95.8/p99=1048.5, n=14/p50=86.8/p99=1267.6, n=12/p50=73.5/p99=1833.8
  - `reservation_foreground_waits`=18.7, `foreground_immediate`=4.0, `background_yields`=66.3, `background_taken`=20.7, `dirty_throttle_background`=9756, `writeback_pages_B/N/C`=19/1/0
  - H1 ext4_write_lock_critical mean=0.07ms, block_software_queue mean=32.35ms, block_device_service mean=6320.04ms, fsync_own_writeback mean=6274.84ms
- **priooff** 逐轮 n/p50/p99: n=38/p50=135.7/p99=188.0, n=38/p50=132.6/p99=162.8, n=38/p50=131.8/p99=176.3
  - `reservation_foreground_waits`=48.0, `foreground_immediate`=4.0, `background_yields`=6310.3, `background_taken`=97626.3, `dirty_throttle_background`=9956, `writeback_pages_B/N/C`=753/1/0
  - H1 ext4_write_lock_critical mean=0.07ms, block_software_queue mean=427.32ms, block_device_service mean=3767.12ms, fsync_own_writeback mean=1036.09ms
- **dirtyoff** 逐轮 n/p50/p99: n=78/p50=15.0/p99=133.1, n=78/p50=14.4/p99=139.2, n=74/p50=98.6/p99=172.8
  - `reservation_foreground_waits`=164.3, `foreground_immediate`=24.7, `background_yields`=324.0, `background_taken`=4987.7, `dirty_throttle_background`=97, `writeback_pages_B/N/C`=803/1/0
  - H1 ext4_write_lock_critical mean=0.15ms, block_software_queue mean=443.07ms, block_device_service mean=3200.84ms, fsync_own_writeback mean=480.43ms

## 判定（预注册：完整 vs 仅关前台优先，msync 尾部分位改善 ≥15% 且后台吞吐下降 ≤10% 才算 H4 有独立增量）

- full vs priooff: p50 91.62 vs 133.08ms, p99 1833.75 vs 176.28ms.
- 说明：本实验只隔离“每页前台优先 vs 整批持有 reservation”的差异（两组都保留 dirty 预留/分类回写；dirtyoff 仅作对照）。样本量小（每轮约十余个 Critical msync）且 msync 本身受同 inode 大并发写回/块限速影响；必须结合逐轮波动判读，不把候选差异事后改门。
