# 架构级重构工作记录（2026-12-20 起）

> 本文件记录按已定路线推进中的失败实验与下一阶段约束，避免重复无效修法。**仓库最终源码/主结果仍是提交 `4ee4d4c5` 的状态；本文件记录的 v2–v5 修复尝试均未合入，fsync 掉电持久性仍未修，跨层机制收益仍未证。**

## 已确认的前提

- 易失写缓存注入（`WP2B_powerloss_sim.md`）发现：最终 wp3 约 1/8 轮、基线约 1/8–1/12 轮出现 fsync ACK 后数据丢失；不是 journal 恢复问题（无 journal ext4 仍 3/20 FAIL）。正控制证明 shim 确实丢弃未 FLUSH 写。
- 原 wp3 A1（dirty 开）Critical fsync p50≈15ms；任何修复必须保持这一点，不能引入秒级 head-of-line。

## 失败修复尝试（全部未合入，二进制/log 仅在临时区，已从最终仓库清理）

### v2：Flush 等所有 software queues 排空（先 flushing 再 pump）

- 易失写缓存 20/20 PASS；五功能回归通过。
- 但 wp6 A0/A4/A1 3轮敏感性：A1 仅 5 个 Critical 样本，p50≈1.17s、max≈14.65s；A1 后台吞吐看似13.87MiB/s（Critical被长时间拖住）。**不可接受**。

### v3：允许 service_queue 在 flushing 时继续 pump

- `page_cache_reclaim` 回归通过；A1 5秒窗口仅 2个Critical样本。
- 观察：`fsync_own_writeback`≈333ms，其中 Critical 等 `ext4_write_lock`≈313ms；**锁持有的写者在 flushing 期间被挂起 → 头阻塞**。

### v4：块请求顺序号/FLUSH 屏障（phase1 不设 flushing，只等 cutoff<旧请求；phase2 再停新提交）

- wp8 A1 5秒窗口仅 2个样本；Critical pwrite 出现 8.76s、Normal pwrite 12.81s；
- `fsync_wait_writeback`≈8.76s 成为主项（写者持有 inode writeback reservation 等待块 I/O/FLUSH）。**仍不可接受**。

### v5：Ext4 层有序 FLUSH（给 `sync_device` 包 `write_lock`，`sync_device_ordered`）

- wp9 A1 5秒窗口仅 2个样本；Critical pwrite 7.7s、Normal 12.1s；
- `fsync_wait_writeback`最大≈6.5s，`sync_device`等待锁/设备≈1.2s，`ext4_write_lock`等待也达秒级。
- **把设备 FLUSH 放全局 `write_lock` 下会把所有 Ext4 写者/ reservation 持有者一起锁死。**

所有 v4/v5 实验改动已 `git checkout` 回退；无新 commit，最终 HEAD `4ee4d4c5` 保持干净。

### v6：本地 fork virtio-drivers + 异步有序 FLUSH（wp10）

- 把 `virtio-drivers 0.7.0` 通过 `[patch.crates-io]` 本地 fork，增加 `flush_blocks_nb` / `complete_flush_blocks`，在 `os` 队列中把 FLUSH 当作带顺序号的普通请求：先 FIFO 排空 order<F 的旧请求（忽略 class share/background limit），再提交 FLUSH，新请求（order>F）在软件队列等 FLUSH 完成；不再使用原同步 `driver.flush()` 独占 driver、不设置 `flushing`。
- 编译成功（wp10 内核 `534bf4a2…f78014`）；A1 5秒窗口仍只有 **2 个 Critical 样本**：Critical pwrite **8.74s**、Normal **12.83s**，`fsync_wait_writeback`≈8.73s；`block_software_queue`仅0.32s、`block_device_service`均值~0.8ms——不是块队列 FLUSH 卡住，而是写者在持有 inode writeback reservation 时被卡住，导致 reservation 等待再次秒级。
- 结论：**仅改块层 FLUSH 顺序即使做到异步有序请求，也不够**；`InodePageCache::writeback.reserve()` 的持有范围（跨 `writeback_page`→块提交/完成）必须先拆分/释放，且它与 Ext4 全局锁的嵌套也要同时改。vendor/fork 改动已全部回退，未合入。

## 得到的硬约束（下一轮设计必须同时满足）

1. **FLUSH 不得等整条 Background software queue**（v2/v3 失败）。
2. **不得在持有 inode writeback reservation 时等待块 I/O/flush 完成**（v4 失败；原 wp3 已有此问题，只是 H1 中不显著）。
3. **不得在持有 Ext4 全局 `write_lock` 时发设备 FLUSH 或等长时间块 I/O**（v5 失败；也是 H1 锁等待的根源）。
4. FLUSH 只应等待**屏障之前已接受的写请求**（顺序号/队列屏障思路正确），但必须与 2/3 的锁/release 解耦同步改，不能单独改块层。

## 下一步（第一阶段联合重构，先于收益实验）

- 重新审视 `Ext4Storage::write_file_range` / `write_file_at_locked`：目前 `_guard = lock_write()` 覆盖整个 `write_file_at_locked`，其中 `write_at`→`VirtIOBlock::submit_and_wait` 同步等待块 I/O。需要把“事务数据/元数据修改”和“等待块完成”分段：引入 per-inode/extent 锁或显式事务两阶段/完成队列，让等待块 I/O/flush 时不持有全局锁与 inode reservation。
- 页缓存 `InodePageCache::flush_range` 当前先 `writeback.reserve()` 后逐页 `writeback_page`（flusher 内部又取全局锁）；需改为按页/范围 reservation，并在提交块写后释放 reservation 再完成设备 FLUSH（或让写完成回调释放）。
- 在这两项解耦后，再接 v4 的顺序号屏障：有序 FLUSH 可等 barrier-before 请求，但不再阻塞持锁/持 reservation 的新提交；也不得让 FLUSH 等待整条 Background 队列。
- 验收门：易失写缓存 ≥20–30 轮 PASS；A1 fsync p50 回到 ~15ms 量级（不劣化为数十/数百ms）；全部功能回归通过。之后再谈 dirty 异步 worker/配额、per-inode/range reservation，最后预注册完整复验。

### v7：v6 + 前台 throttle 不再阻塞等 inode reservation（wp11）

- 在 v6 基础上，`flush_dirty_batch_for(foreground_priority=true)` 改用不等待的 `try_reserve_foreground`：Critical/Normal 因超 dirty 预算做驱逐时，若 inode 的 writeback reservation 正被占用就直接放弃本轮同步驱逐，留给后台 writer，不再调用阻塞 `reserve()`。
- 编译成功（wp11 内核 `4393a595…39d9b`）；A1 5秒窗口仅 **5 个 Critical 样本**（pwrite 常见 1.45–1.57s，fsync约97ms），仍远差于 wp3（每5秒约200样本/fsync p50约15ms）。
- `fsync_wait_writeback` 已降到0（说明该等待确实被消除），但等待转移到 **Ext4 全局 `write_lock`**：ext4_write_lock_critical 合计4.44s/max1.08s、normal4.66s/max1.17s。说明前台 throttle 即使不再等 reservation，只要还执行同步 `writeback_class_some`（其 flusher 取全局 write_lock），仍会在全局锁上阻塞秒级。
- 结论：**必须去掉前台调用线程的同步 throttle 驱逐（改异步 worker+有界队列/配额），并同时拆 Ext4 全局锁；仅把 reserve 改成非阻塞不够。** 改动已全部回退（vendor/fork/Cargo/page_cache/virtio 均恢复），未合入；本轮无代码级正结果。

### v8：v6 + 前台 throttle 完全异步（只 wake worker，不再同步驱逐）（wp12）

- 在 v6 基础上，将 `throttle_dirty(Normal/Critical)` 的同步 `writeback_class_some` 驱逐循环全部移除；超预算时仅 `wake_background_writer()` 并记 `dirty_throttle_*`，由后台 worker 处理。Background 仍保留同步 self-throttle（尚未改）。
- 编译成功（wp12 内核 `a0192fc2…818d4`）；A1 5秒窗口仍只有 **5 个 Critical 样本 / 4 个 Normal 样本**，与 v7 相同，远差于 wp3（约200样本）。
- 说明即使去掉前台同步驱逐，**Background 调用线程的同步 dirty self-throttle 仍会持有 Ext4 全局 `write_lock` 做回写**，把 Critical/Normal 的小 `pwrite/fsync` 阻塞在全局锁上（v7 已见 Critical/Normal 锁等待数秒；前台不再驱逐后仍是同一全局锁争用）。因此下一步必须同时把 **Background 的 dirty throttle 也改成异步 worker/有界队列+配额**（不能简单永远 park——H2 已证吞吐崩坏），并在此基础上拆 `write_lock`；单独做前台异步不够。
- 改动全部回退，未合入。

### v9：v6 + 所有 class 的 dirty throttle 都改为异步 wake worker（wp13）

- 在 v8 基础上再把 Background 的同步 self-throttle 也移除：三个 class 超预算时都只 `wake_background_writer()`，不再在调用线程同步 `writeback_class_some`；Background 只受 worker 回写推进。
- 编译成功（wp13 内核 `b08d0565…f6266`）；A1 5秒窗口仍只有 **4 个 Critical / 4 个 Normal 样本**，仍远差于 wp3 的约200样本。说明即使调用线程不做 dirty 同步回写，**后台回写 worker 本身仍通过全局 Ext4 `write_lock` 与 Critical/Normal 小文件 fsync 争用**（与 H1 根因一致）；必须真正拆 Ext4 全局写锁才能继续。
- 本轮全部回退，未合入；无代码级正结果。

### v10：v6 + 64-stripe inode data-write locks（wp14）

- 保持 `write_lock` 作为元数据/分配器全局锁；在 `Ext4Storage` 增加 64 个 `inode_write_locks: SleepMutex<()>`；
- `write_file_range` 改为：持有 inode stripe 锁 → 每个数据块只用全局 `write_lock` 做 `ensure_block_mapped_locked`（alloc/extent/bitmap）→ **释放全局锁后做 4KiB `write_block`** → 最后短持全局锁 `write_inode_locked`；
- 目标是至少把后台 worker 的文件数据块写入从全局 `write_lock` 关键区移出（数据块写是此前 H1 的主要等待持有段）。
- 编译成功（wp14 内核 `89f55459…20e503`）；A1 5秒窗口仍只有 **2 个 Critical / 1 个 Normal 样本**，没有改善。
- 说明仅移出 4KiB 数据块还不够：`ensure_block_mapped_locked`（分配器/块组描述符/位图/扩展树块元数据）与 `write_inode_locked` 仍在全局锁下同步写块，且 inode stripe 锁与 kernel writeback worker/foreground throttle 的 nested reservation 也仍可能产生等待；需要继续把 allocator/metadata block I/O 也从全局锁临界区拆出（或用独立 metadata lock + 细粒度分配器锁），并检查 inode reservation 的等待环。改动全部回退，未合入。

### v11 对照：v10 锁拆分单独使用（不接 v6 异步 FLUSH）（wp15）

- 目的：隔离 v10 锁拆分本身对 A1 性能的影响；其余均为 HEAD 原版（原同步 VirtIO FLUSH）。
- 结果：wp15 A1 5秒窗口仍只有 **2 个 Critical / 2 个 Normal 样本**；Critical pwrite **14.70s**、Normal 9.81s；`fsync_wait_writeback`≈9.77s（这不是 v6 引入的等待，原 wp3 下同数值通常为毫秒级）。`fsync_device_flush`仅43ms、`ext4_write_lock`等待也不是主项。
- 说明我们的最小 inode stripe 锁拆分本身在不完整语义下**恶化了 inode reservation 的等待环**（后台 worker / 前台 throttle 与 write_file_range 的 stripe 锁+reservation 嵌套；未做完整锁序/所有 inode 变更路径覆盖）。这不是可继续叠加的基座。必须先把“谁持有 inode reservation、谁调用 write_file_range、stripe lock 顺序、后台 worker 是否与前台同 inode”梳理清楚并做完整事务设计，不能以局部替换 write_file_range 作为锁拆分第一步。
- wp15 改动已全部回退；最终源码/HEAD 仍为 `f4997833` 注释提交状态（行为同 `4ee4d4c5`）。
