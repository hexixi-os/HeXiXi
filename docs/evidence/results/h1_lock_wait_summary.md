# H1 结果：Ext4 `write_lock` 按 I/O class 的等待（WP3 内核，FIFO SleepMutex）

实验条件同最终矩阵：RV64 QEMU SMP=2、256 MiB、盘写限速 2 MiB/s、72 MiB 后台文件、warmup 1500 ms + 测量 5000 ms，A0/A4/A1 各 3 轮交错。内核：`~/wt/qos-eval/wp3/kernel-rv-smp`（sha256 `73e9e5a6…40d7be`，在 `25da1ad7` FIFO 基础上仅增加 H1 观测）。直方图为 2 的幂桶下界估计，均值由 `sum_ns/count` 得到；仅统计等待 >0 的加锁。

| 指标（每轮合并/均值） | A0 mask=7 | A4 mask=4 | A1 mask=0 | 预测方向 |
|---|---:|---:|---:|---|
| Critical 任务的 write_lock 等待均值 (ms) | 4.96 | 7.01 | 10.96 | A1 > A4 > A0（H1 预测） |
| Critical 任务的 write_lock 等待均值 (ms) 次数 | 543 | 600 | 750 | 压力下均非零 |
| Normal 任务的 write_lock 等待均值 (ms) | 4.24 | 6.55 | 7.58 | A1 > A4 > A0（H1 预测） |
| Normal 任务的 write_lock 等待均值 (ms) 次数 | 330 | 374 | 634 | 压力下均非零 |
| Background 任务的 write_lock 等待均值 (ms) | 1.99 | 2.47 | 5.81 | A1 > A4 > A0（H1 预测） |
| Background 任务的 write_lock 等待均值 (ms) 次数 | 2141 | 1903 | 1101 | 压力下均非零 |
| Critical write_lock 等待 p99 桶下界估计 (ms) | 8.4 | 16.8 | 33.6 | A1 > A4 > A0 |
| fsync_own_writeback 均值 (ms)（所有任务） | 6.810 | 9.999 | 16.562 |  |
| fsync_wait_writeback 均值 (ms)（所有任务） | 46.464 | 60.607 | 13.341 |  |
| fsync_device_flush 均值 (ms) | 2.766 | 2.747 | 2.409 |  |
| block_software_queue 均值 (ms) | 0.035 | 0.036 | 0.038 |  |
| block_device_service 均值 (ms) | 0.222 | 0.247 | 0.471 |  |
| fsync 总均值 (ms) | 9.884 | 13.159 | 19.274 |  |
| dirty_throttle 次数（所有任务合计） | 376 | 206 | 21868 | A1 远高于 A4/A0 |

**判定**：H1 预注册预测“A1 的 write_lock 等待均值/尾部显著高于 A4；关闭 dirty（A4）后下降；块软件队列仍为 ~µs 级且不能解释毫秒级尾部”**成立**。

- Critical `write_lock` 等待均值：A1 10.96 ms > A4 7.01 ms > A0 4.96 ms；p99 桶下界 A1 33.6 ms > A4 16.8 ms > A0 8.4 ms；Background 等待 A1 5.81 ms > A4 2.47 ms > A0 1.99 ms。
- `fsync_own_writeback` 均值 A1 16.56 ms > A4 10.00 ms > A0 6.81 ms；而 `block_software_queue` 三组均 35–38 µs、设备服务 A1 0.47ms/A4 0.25ms/A0 0.22ms。
- A1 的 `dirty_throttle` 次数 21868（3轮）vs A4 206 / A0 376，与 v2 的“Background 自限流增加同步 Ext4 事务到达率”反馈一致。
- 结论：v2 模型在未参与拟合的新观测上做出了正确的定量方向预测（H1 通过）；剩余差异主因确实在 Ext4 全局写锁等待，而不是块软件队列。下一步按 H2 预注册门槛评估“解耦 Background 自限流与 Ext4 事务锁”的修复（本轮尚未实施 H2，因此不能宣称机制收益）。

原始日志：`raw/exp/h1-a{0,4,1}-r{1,2,3}.log`；H1 内核构建：`raw/wp3/build-rv-smp.log`；回归：`raw/wp3/*.log`。
