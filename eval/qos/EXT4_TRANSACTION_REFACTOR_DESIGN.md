# Ext4 事务/锁重构设计草案（2026-12-20，v1）

> 背景：v2–v11（见 `ARCH_REFACTOR_NOTES.md`）证明，在“调用线程持 Ext4 全局 `write_lock` 或 inode writeback reservation 等块 I/O/FLUSH”的现有结构上，局部替换块层或拆一条 inode 锁都会把等待转移到别处，甚至制造秒级等待环。任何新方案必须先满足下列不变量，再写内核代码。

## 1. 现有结构的问题（已实测）

- `Ext4Storage::write_file_range`：`lock_write()` 覆盖整个 `write_file_at_locked`，其中 `write_block` 同步等 VirtIO 完成；`write_inode_locked`、分配器/块组描述符/位图/扩展树块写也在同一把锁内。
- `InodePageCache::flush_range`：先 `writeback.reserve()`，再逐页 `writeback_page` → flusher `write_file_range` 取全局锁并等块完成；整个过程 reservation 被持有。
- `throttle_dirty(Critical/Normal/Background)`：调用线程同步进入 `writeback_class_some` → 取 inode reservation → flusher 取全局锁 → 等块完成。
- 于是任何“FLUSH 等旧请求/等 software queue”的改动都会通过锁/reservation 传播为头阻塞（v2–v9 已逐一实测：2–5 样本/5s、pwrite 1–15s）。
- 最小 inode stripe 锁实验（v10/v11）因未覆盖全部 inode 修改路径、未定义 reservation↔stripe↔write_lock 锁序，出现 `fsync_wait_writeback` 9.8s，不能作为基座。

## 2. 必须满足的不变量（验收前置）

1. **无 I/O 持锁**：任何任务不得在持有 Ext4 元数据全局锁、inode 锁或 inode writeback reservation 时等待块设备请求/设备 FLUSH 完成。
2. **无等待环**：锁/队列/预留的获取顺序固定并文档化；等待队列任务不持有任何会被其他等待者需要的锁。
3. **fsync 线性化**：fsync 返回成功 ⇒ 其文件的所有数据+元数据写入位于设备 FLUSH 之前且已完成；FLUSH 只等待屏障前已接受的请求，不等待后续或无关 Background 工作。
4. **内存有界**：dirty 页/待提交事务有界配额；不能让异步化变成无界队列或 H2 式后台吞吐崩坏。
5. **同 inode 一致性**：同一 inode 的 data、truncate、update meta、page-cache flusher、background worker 互斥/有序规则明确；不同 inode 的数据写入可并行。
6. **可验证**：宿主确定性顺序测试 + 易失写缓存故障注入 ≥20–30 轮 + A1 p50 回到 ~15ms 量级；之后才跑性能矩阵。

## 3. 建议方案：Ext4 单 owner 事务 worker + 有界命令队列（先降风险，再细粒度并行）

不直接把现有全局锁拆成多个锁（锁序复杂且 v10/v11 已显示容易制造等待环），先改为**所有 Ext4 变更由一个（或按 inode hash 分片的少量）事务 worker 执行**：

- 用户任务（`write_file_range`、truncate、create/unlink、fsync 的 flush 页面工作、dirty throttle 驱逐）不再自己取 `write_lock`/reservation/块 I/O，而是：
  1. 生成一个小的 `Ext4Job`（数据页写、元数据更新、flush/fsync-barrier、eviction 等）并入有界队列；
  2. 在 `WaitQueue` 上睡眠等 job 完成；**等待时不持有任何锁/reservation**。
- worker 是唯一持有 `write_lock` 与 inode reservation 的任务；它按 job 类型：
  - 先短临界区取元数据/分配块；把数据块 I/O 提交后**释放锁**再等完成（或分阶段执行，数据 I/O 完成后才写 inode 表）；
  - 由 worker 内部串行保证一致性；数据块可后续再细粒度并行，但先不引入多 owner 锁序。
- **fsync 顺序**：fsync 插入一个 `Barrier(ino)` job，队列/worker 保证所有先于 barrier 的数据/元数据 job 完成后再发设备 FLUSH；FLUSH 之后的新 job 不等待。块层可接回 v6 的异步有序 FLUSH，但 worker 本身已是 FIFO 顺序，barrier 只需覆盖 Ext4 jobs。
- **优先级**：队列按 class/priority（Critical 先于 Normal 先于 Background）并在 Background 内限制连续批次数，避免 Critical 被大后台事务饿死；Critical barrier 不能被后续 Background job 插队。
- **dirty 限流异步化**：`throttle_dirty` 只入队 `EvictPage` job 或唤醒 worker，调用线程不执行回写；worker 以有界批处理执行，避免 H2“简单 park”的吞吐崩坏（可保留 background job 配额与前进保证）。
- **reservation**：先由 worker 统一持有/释放，用户等待不持有；后续再重做为按 inode/range 的 reservation。

### 实施阶段

1. **J0（只建队列/worker 骨架，不改变行为）**：定义 `Ext4Job`/队列/worker、WaitQueue 结果、所有 job 当前由 worker 调原 `write_file_at_locked`（仍持全局锁，但锁只在 worker 内部，调用者不持锁）；原调用方改为 submit+wait。宿主/QEMU 回归通过、性能不低于原版；无持久性变化。
2. **J1（去持锁 I/O）**：worker 内拆分数据写/元数据写阶段，先让数据 `write_block` 在释放元数据锁后执行（worker 单 owner 时无需 inode stripe 锁）；确保等块 I/O 时无 `write_lock`/reservation。
3. **J2（fsync barrier + 异步有序 FLUSH）**：插入 `Barrier` job；接 v6 的异步有序块 FLUSH；易失写缓存 ≥20–30 轮。
4. **J3（异步 dirty throttle 配额）**：所有 class 的 throttle 改入队/唤醒，不阻塞调用者；加有界 quota/backpressure（只让背景等待，不阻塞 Critical fsync）。
5. **J4（必要时细粒度并行）**：worker 内部把数据块 I/O 改为异步/多 inflight 或按 inode 分片 worker；再加入 range reservation。

## 4. 验证清单（J0 起每阶段）

- 宿主：`cargo test -p hx-sched/hx-sync`、`test_ext4.sh`（含 LWW/配额/代际/消融边界）；新增队列顺序/barrier/锁序不变量宿主测试。
- QEMU RV64：`fs_latency`、`vfs_abi`(SMP2)、`sched_policy/advanced`、`page_cache_reclaim`、`fork_cow/mmap/overlay/pipe_wait/elf_demand`、`test_persistent_fs`。
- 性能：A1 5秒窗口采样数应与 wp3 同量级（约200），fsync p50≈15ms；A0/A4 不显著回归。
- 持久性：`volatile_cache.so` 20–30 轮 PASS（ACK→重启校验无丢失、e2fsck rc0）。
- 最后才重跑正式 RV64 五组矩阵、LA64 pilot、H1/H4；保持负结果口径直到预注册门槛通过。

## 5. 设计风险

- 单 worker 可能把 Ext4 吞吐限制在单线程；用有界批处理/异步块提交缓解，必要时按 inode hash 分片（但需保证 allocator/group descriptor/inode table 元数据共享仍由一个 metadata worker 串行）。
- 所有调用路径都需迁移到 job API，漏改路径（create/unlink/truncate/update meta/fallocate）会破坏一致性；J0 要逐项枚举并加测试。
- barrier/优先级必须防 Background 饥饿且防 Critical 被 Background 大批次头阻塞；宿主顺序测试 + QEMU 矩阵共同验证。
