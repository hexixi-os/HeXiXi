# G30：Critical fsync 的 metadata-stable 原位数据快速路径
> **Erratum (g31, 2026-12-23):** the matrices in this report were built with a helper passing `make all SMP=2`; `os/Makefile` enables the `smp` feature only for `SMP=1`, so these were single-active-hart results despite QEMU `-smp 2`. Their internal ablations remain valid as UP data, but the SMP=2 label is withdrawn. See `G31_QOS_SMP_REPORT.md` for the corrected true-SMP matrix and root cause of the intermittent boot hang.


g29 已把 A1 的后台吞吐代价从 −66.7% 收回到约 −10%，并把 RV64 Critical fsync
p50/p99 降到 8.511/14.861 ms。g29 的等待分解显示，剩余最大成本不再是设备
排队，而是 Ext4 单 owner 事务队列：A1 的 `ext4_flush_job_wait` 均值
8.53 ms，其中 `fsync_own_writeback` 只有 3.05 ms，约 5.5 ms 在等待 owner
执行作业/切换。

g30 针对这部分等待增加了一个**有边界的 Critical 原位数据写快速路径**，同时
补上两个 ext4 元数据写优化和一个在测试中暴露的 EOF 正确性修复。RV64 的新
5 轮交错矩阵把 A1 p50/p99 降到 **5.051/7.728 ms**，吞吐仍为 **12.14 MiB/s**
（相对 A0/A4 仅 −10.0%）。

## 1. 为什么可以绕过事务 owner

基准 Critical 路径每约 20 ms 原位写已有文件的 256 B 并 fsync，页缓存 flush
时要把一个已分配、已映射、处于当前 EOF 内的 4 KiB 数据块写回：

- 不分配新块，不改 extent、bitmap、superblock、size、sectors 或 inode 校验；
- 数据块只属于这一个 inode，可由该 inode 的页缓存 flush 路径串行化；
- g29 仍把整个 `FlushRange` 作业排入 Ext4 单 owner 队列，因此 Critical
  数据写必须等正在执行的后台 `EvictPages`（2 页批量）完成。

g30 只在这种 **metadata-stable、full-block、already-mapped、inside-size**
的数据 flush 上允许提交任务自己写数据，并且必须通过下面的顺序/回退约束。
任何分配、扩展、未映射/未写 extent、部分页、脏页数超过 8 或存在映射/未同步
non-dirty pin 的情况，都在写任何字节前返回 `false`，回退到原来的事务 owner
`FlushRange` 作业。

## 2. 修改内容

### 2.1 事务队列的内联 flush 预留

`os/src/fs/ext4/txn.rs` 的 `QueueState` 新增 `inline_active: Vec<u32>`。

- `begin_inline_data_flush(ino)` 仅在：同一 inode 没有 active/pending 作业、
  没有全局 barrier、没有该 inode 的 `fast_barriers` 时成功，并记录 inode；
- 成功期间 `select_next` / `has_pending` 暂停 worker 选择新作业，
  `try_fast_device_flush` 也不走内联设备 FLUSH 快速路径；这样后续 barrier
  不会越过正在内联写的数据，worker 也不会同时开始冲突的 inode 任务；
- `end_inline_data_flush(ino)` 清除标记并 `notify_worker()`，恢复原有顺序；
- 仅当 `qos::fsync_priority_enabled() && current_io_class().is_critical()`
  时尝试内联路径。`fsync_priority_enabled()` 在 dirty QoS 被消融
  （A0/A4 的 mask bit 2）或 H4 bit3 被关闭时为 false，因此这是既有
  “fsync foreground priority” 消融语义的一部分，不是给 A1 单独开后门。

### 2.2 页缓存尝试与安全回退

`os/src/fs/page_cache.rs` 新增 `inline_flusher` 回调和
`try_flush_range_inline(start,end)`：

- 只考虑范围内的 dirty 页，且不允许同时存在未清理的 writable_mapping /
  unsynced pin；只接受最多 8 页的批次；
- 复制当前页内容，调用 `inline_flusher`；回调返回 `Ok(false)` 时不做任何
  dirty 清理，直接回退到原 `FlushRange` 作业；
- 写入成功后，仅在页 generation 未变化时移除 dirty 条目并记录原有
  `record_writeback_page`，与批量回写路径保持 generation/last-writer 语义。

### 2.3 Ext4 metadata-stable 预检与数据设备写

`os/src/fs/ext4/write.rs` 新增 `write_file_pages_inplace_locked`。它先对所有
待写页做完整预检（页对齐、4 KiB 整块、`end <= disk.size`、`map_block` 为
`BlockMapping::Physical`），确认没有任何元数据需要变更后才调用一次
`device.write_blocks_batch` 写数据块，并且**不写 inode 元数据**。任一预检
失败都在发起设备写之前返回 `Ok(false)`。

`os/src/fs/ext4/native.rs` 为 Ext4 页缓存安装该 inline flusher；只对
`file_size` 覆盖的完整 4 KiB 页启用，否则回退。

### 2.4 其他 ext4 数据路径修正

- **只写变化的 bitmap 扇区**：`write_block_changes` 在分配/释放 inode 或
  数据块的 bitmap 修改后，只把发生变化的 512 B 扇区写入设备，而不是重写
  整个 4 KiB bitmap；分配/释放块、inode 的五处 bitmap 写均使用它。
- **修复满页批量写 EOF**：g29 的 contiguous-hole 批量分支写完数据块后没有
  更新 `disk.size`，当文件从 0 字节开始且恰好按整页写满时，inode 仍可能以
  size=0 落盘（后续有部分页的测试曾偶然掩盖）。g30 在数据写成功后把
  `disk.size` 更新为 batch 覆盖的最大 EOF，再由既有 metadata 比较决定是否写
  inode。host probe 新增的 4096 字节 inline 持久化测试直接暴露了该 bug，
  修复后通过。
- host probe `check_inline_inplace_flush_persists` 直接走 inline flusher，
  重新挂载只读 EXT4 后校验 4096 字节内容确实持久化，且 inode size 正确。

## 3. RV64 正式矩阵（5 轮/组，全部有效）

协议与 g28/g29 一致：QEMU RV64 SMP=2、256 MiB、virtio-blk `bps-write=2097152`，
warmup 1500 ms + 测量 5000 ms；Critical 每约 20 ms 写 256 B 并 fsync，
Normal 每约 50 ms，Background 1 个 SCHED_BATCH 线程覆盖 72 MiB 文件。
5 轮 × A0/A4/A1 = 15 个有效 QEMU 轮次，**A1 5 轮全部一次通过**。

- 原始/运行日志：`docs/evidence/raw/process-port/g30-qos-inline-priority/`
- 解析结果：`docs/evidence/results/port-rv-g30/`
- 最终 RV64 内核 SHA-256：见 `kernel-rv64.sha256`

| 组 | mask | n | Critical p50 µs [95% CI] | p90 µs | p99 µs [95% CI] | p999 µs | max µs | Normal p50 / p99 µs | 后台吞吐 MiB/s | 最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1168 | 9786.8 [9518.9, 10026.6] | 13432.3 | 21928.8 [20127.8, 22974.2] | 24292.9 | 24858.1 | 11486.0 / 24744.1 | 13.49 [13.44, 13.51] | 231.8 |
| A4 | 4 | 1176 | 9312.7 [9115.6, 9548.5] | 14318.6 | 21223.1 [20821.2, 22261.5] | 24437.0 | 32011.6 | 11341.5 / 23429.6 | 13.49 [13.47, 13.50] | 257.4 |
| **A1** | **0** | **1184** | **5051.5 [5016.7, 5090.5]** | **5991.7** | **7728.2 [7265.3, 8986.3]** | **12272.1** | **14058.4** | **12865.8 / 19159.9** | **12.14 [12.09, 12.21]** | **110.4** |

### 3.1 相对同一个 g30 内核的 A0/A4

- Critical p50 低 **48.4% / 45.8%**
- Critical p99 低 **64.8% / 63.6%**
- Critical p999 低 **49.5% / 49.8%**
- Critical max 低 **43.4% / 56.1%**
- 后台吞吐 13.49/13.49 → 12.14 MiB/s，仅低 **10.0% / 10.0%**
- 后台最长无进展 110.4 ms，优于 A0/A4 的 231.8/257.4 ms

A1 p50/p99 的 95% CI 与 A0、A4 均不重叠。p50 已不是 g29 那种约 5–9% 的
相对小改进，而是接近减半。

### 3.2 相对 g29 A1 的绝对变化

| 指标 | g29 A1 | g30 A1 | 变化 |
|---|---:|---:|---:|
| Critical fsync p50 | 8510.7 µs | **5051.5 µs** | **−40.6%** |
| Critical fsync p99 | 14860.5 µs | **7728.2 µs** | **−48.0%** |
| Critical fsync p999 | 19229.3 µs | **12272.1 µs** | −36.2% |
| Critical max | 19506.1 µs | **14058.4 µs** | −27.9% |
| 后台吞吐 | 12.12 MiB/s | **12.14 MiB/s** | 基本持平（+0.2%） |
| 相对 A0/A4 的吞吐差额 | −10.3%/−10.4% | **−10.0%/−10.0%** | 保持 |

A0/A4 在 g30 上的 p50 9.787/9.313 ms、p99 21.929/21.223 ms 与 g29 的
9.370/9.020、20.318/20.767 ms 同量级（运行间波动），因为关键 inline
Critical 路径按既有 `fsync_priority_enabled()` 只在完整 QoS 配置 A1 启用。

### 3.3 等待分解与机制计数

- g30 A1 的 `/proc/fs_latency` 全体 fsync 均值 `fsync` 从 g29 的 11.13 ms
  降到 **8.20 ms**；`ext4_flush_job_wait` 均值从 8.53 ms 降到 **5.07 ms**。
- g30 A1 `fsync_own_writeback` 只在仍走 worker 的 Normal/回退路径记录，
  日志均值约 3.02 ms（A1 的临界块改为内联写，故计数从 g29 的 2180 量级
  降到约 658；不能用这一项的均值单独比较 g29/g30 的 Critical 成本）。
- `fsync_device_flush` 均值从 2.59 ms 升到 3.12 ms：Critical 数据写现在
  由提交任务直接发出，随后设备 FLUSH 仍需按持久化顺序等待此前已经进入块层
  的 Background 写。这是下一步可继续优化的设备 FLUSH 边界，但它已不再是
  Ext4 owner 队列的主等待。
- A1 仍为 `dirty_background_limit=14336` 页（56 MiB）、Critical reserve
  2048 页、`dirty_throttle_background` 均值约 567、`dirty_throttle_normal`
  约 104、Critical throttle 0、`critical_over_budget` 0；四类旧 writeback
  reservation 计数仍全部为 0。
- 回写页 A1 均值 B/N/C 约 1248/129/305；分类归属未被 inline 路径更改。

### 3.4 必须如实报告的代价

g30 A1 的 **Normal p50 12.866 ms** 相比 g29 的 10.471 ms 变差约 **22.9%**，
也高于同轮 A0/A4 的 11.486/11.342 ms；Normal p99 19.160 ms 略差于 g29
18.076 ms，但仍优于 A0/A4 的 24.744/23.430 ms。原因是 inline Critical
在持有 `inline_active` 时暂停 worker 选择新作业（保证 FLUSH/barrier 顺序），
Normal 的 Ext4 jobs 有时需要多等一小段。这个 Tradeoff 不被隐瞒：g30 是
**以 Normal 中位延迟为代价优先保障 Critical 尾延迟**的配置，而不是所有类别
同时免费改善。后续可研究只暂停冲突 inode 与全局 barrier、不暂停无关作业
的安全调度（本次曾实现并比较过该变体，但短轮未带来稳定收益，先保留更简单
可验证的暂停 worker 版本）。

## 4. 回归与错误注入边界

最终 g30 RV64 内核上通过：

- `tools/oscomp/test_ext4.sh`：host probe 全部通过，包括新的
  `metadata-stable inline in-place flush persisted (4096 bytes)`，以及
  满页 batched EOF 修复、页缓存 dirty 配额/消融、队列优先级/barrier 测试；
- `tools/oscomp/test_vfs_abi.sh riscv64`：PASS；
- `tools/oscomp/test_fs_latency.sh`：PASS，`/proc/fs_latency` 正常；
- `tools/oscomp/test_page_cache_reclaim.sh`：PASS（首次 boot 在用户程序
  启动前超时，重跑 180 s 成功，不是测试断言失败）。

正式矩阵 15 个有效轮次中，`port-rv-g30-a4-r2` 第一次在 180 s 预算下于
线程创建后、QOS_START 前发生既有的偶发启动挂起（保留了 `timeout-180s`
日志）；同一 tag 用 240 s 重跑成功并纳入解析。A1 5 轮全部一次成功。

**边界**：g30 未做真实/模拟掉电或易失写缓存下的强故障注入；测试覆盖的是
原位覆盖数据经 inline 写后重新挂载可读、普通 host ext4 probe 与上述 QEMU
回归。不要把它写成“已完成真机/物理掉电认证”。

## 5. LA64 同代码 pilot

同一 g30 代码构建 LA64 内核成功，按同一协议跑 3 轮 × A0/A4/A1 = 9 个 QEMU，
全部 rc=0。原始/解析在
`docs/evidence/raw/process-port/g30-qos-inline-priority/la64-final/` 与
`docs/evidence/results/port-la64-g30/`。

| 组 | n | Critical p50 µs | Critical p99 µs | max µs | 后台吞吐 MiB/s |
|---|---:|---:|---:|---:|---:|
| A0 | 201 | 7911.8 | 16610.8 | 24499.8 | 14.50 |
| A4 | 286 | 11173.3 | 37754.9 | 43801.8 | 14.42 |
| A1 | 372 | **4554.0** | 16534.8 | 31353.7 | **12.92** |

LA64 的 A1 p50 相对同轮 A0/A4 低约 42.4%/59.2%，吞吐代价约 10.9%/10.4%；
但 A1 p99 16.535 ms 与 A0 16.611 ms 几乎持平（仅低 0.46%），且 A1 的三轮
样本中有一轮 25.54 ms p99 / 31.35 ms max 的离群，n<400、CI 很宽。因此
LA64 只作跨架构 pilot：**不支持宣称 LA64 p99 已显著改善**，也不与旧 LA64
快照做绝对等效比较。该 pilot 至少确认 g30 代码在 LA64 上构建并通过压力回归，
吞吐代价方向一致。
