# WP1 观测采样开销测量（QEMU，最终 H1 观测内核）

内核：`~/wt/qos-eval/wp3/kernel-rv-smp`（sha256 `73e9e5a6…40d7be`，含 FIFO SleepMutex + H1 Ext4 write_lock 观测）。负载：mask=0（A1 完整机制）、RV64 QEMU SMP=2、256 MiB、盘限速 2 MiB/s、72 MiB 后台文件、warmup 1500 ms + 测量 5000 ms；通过 `/proc/sys/kernel/sched_latency_stats` 切换（on=1 采样，off=0 关闭直方图 record，原子计数仍存在），3 轮 on/off 交错。

| 指标 | 采样开 on（3轮） | 采样关 off（3轮） | 相对差（on vs off） |
|---|---:|---:|---:|
| Critical fsync samples/轮（均值） | 193.3 | 204.7 | -5.57% |
| Critical fsync p50 (ms, pooled exact) | 19.523 | 17.899 | +9.07% |
| Critical fsync p90 (ms, pooled) | 35.788 | 30.547 | +17.16% |
| Critical fsync p99 (ms, pooled) | 65.010 | 63.740 | +1.99% |
| Critical fsync max (ms, pooled) | 82.022 | 97.142 | -15.56% |
| Critical write p50 (µs, pooled) | 206.20 | 205.60 | +0.29% |
| 后台用户吞吐 (MiB/s, 逐轮均值) | 6.983 | 7.467 | -6.48% |
| Normal fsync p50 (ms, pooled) | 22.615 | 20.340 | +11.18% |

- on 逐轮 samples: 190, 157, 233
- off 逐轮 samples: 227, 188, 199

开关校验：on 日志含 enabled=1 = True；off 日志含 enabled=0 = True；off 日志 block_queue 累计 count 从 before 到 after 变化 = 240→243（关闭后冻结、不再随压力增长）；on 日志最终 block_queue count = 7400。

**结论（谨慎）**：A1 单组 3 轮交替 on/off 的差异为：Critical fsync p50 +9.1%、p90 +17.2%、p99 +2.0%、max −15.6%，后台吞吐 −6.5%，Normal p50 +11.2%。差异并非全部在个位数内且样本量小、宿主有噪声，不能据此断言显著开销，也不能称“低开销”。独立复核：同 wp3 内核另跑 3 轮 **stats off 矩阵**（`results/stats0/matrix_summary.md`）：A1 p50/p99=19.71/64.50ms vs final on 矩阵 18.81/64.02ms（on 反而略低，方向不一致）；A4 off 13.43/22.51 vs on 13.89/24.76；A0 off 10.22/23.78 vs on 11.68/24.21。A1 仍显著差于 A4/A0，主结论对采样状态稳健。对外仍不引用“低开销”作为已证结论；若要做正式开销结论，需要更大样本、固定宿主负载、同时测调度延迟直方图独立基准，并报告置信区间。
