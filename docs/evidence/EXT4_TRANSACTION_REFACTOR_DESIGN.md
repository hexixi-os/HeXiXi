# Ext4 事务/锁重构设计草案（2026-12-20，v1）

> **实现状态（2026-12-21）**：J0–J4 已落地并验证，完整报告见
> [`J0_J1_J2_REPORT.md`](J0_J1_J2_REPORT.md) 与 [`J3_J4_REPORT.md`](J3_J4_REPORT.md)。
> - J0/J1/J2：单 owner 事务 worker + 有界队列，`write.rs` §6 全部变更入口迁移，移除
>   `write_lock` 临界区，per-inode/全局 barrier + 有序异步 FLUSH；host/LOCKDEP、
>   QEMU 回归、易失写缓存 30/30 与正式矩阵通过。
> - J3：page-cache flush/eviction/truncate 通过 `CacheTxnOps` 入队 worker；Ext4 路径以
>   `reserve=false` 运行且 FFI 不再由调用线程执行回写；dirty throttle 只唤醒后台 worker
>   并在阈值 WaitQueue 上睡眠。修复了 truncate 发布 `live_size` 与后台 EvictPages 的竞态。
> - J4：批量 EvictPages job（异步提交整批句柄）、批量页 flusher（单次 inode 加载/写回）、
>   连续块分配一次更新 bitmap/descriptor/superblock、VirtIO 多 in-flight `write_blocks_batch`。
> - 新增更强故障注入（原位覆盖/同 inode 并发写/truncate 循环/目录 rename）15 轮、易失写
>   缓存 30 轮；LA64 构建与 vfs_abi/persistent_fs/Ext4 pressure 通过；最终 RV64 与同时间
>   基线矩阵见 `docs/evidence/results/j3final/`、`j3base/`。
> - 未纳入：物理真机/真实掉电、按 inode 分片多 worker、完整 range reservation。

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

## 6. J0 调用路径清单（待迁移为 Ext4Job）

`os/src/fs/ext4/write.rs` 中当前取全局 `write_lock` 的入口（每个都要有对应 job 类型；不得漏改直接子路径）：

| 入口 | 当前关键动作 | 建议 job |
|---|---|---|
| `write_file_range`（page-cache flusher / 整页回退） | 取 `write_lock` → `write_file_at_locked`（逐块 alloc/extent/data write/inode write） | `DataWrite(ino, offset, bytes)` 或按页子 job；J0 先包原函数 |
| `truncate_inode` | 取锁 → `truncate_blocks_locked` / `write_inode_locked` | `Truncate(ino, size)` |
| `update_inode_meta` | 取锁 → 修改 inode 元数据 → `write_inode_locked` | `UpdateMeta(ino, patch)` |
| `fallocate_inode` | 取锁 → 分配/映射/写 inode | `Fallocate(ino, ...)` |
| `create_child` | 取锁 → 分配 inode/目录项/写 inode；可能写目录块 | `Create(dir, name, spec)` |
| `create_symlink` | 取锁 → 分配 inode/目录项 + 直接 `write_file_at_locked(child,0,target)` | `CreateSymlink`（内部子写必须同为 job 顺序） |
| `link_entry` / `unlink_entry` | 取锁 → 修改目录项/inode link_count → 元数据写 | `Link/Unlink(dir,name)` |
| `rename_entry` | 取锁 → `exchange_entries_locked` 等多块目录写 | `Rename(...)` |
| `reclaim_unlinked_inode` | 取锁 → `free_inode_locked` | `ReclaimInode(ino)` |
| `InodePageCache::flush_range` / `flush_dirty_batch_for`（page_cache.rs） | `writeback.reserve()` + 逐页 `writeback_page` → flusher → `write_file_range` | J1/J2：`FlushRange(ino, start,end)` + `Barrier(ino)` job；调用线程只提交等待 |
| `throttle_dirty(Normal/Critical/Background)`（page_cache.rs） | 调用线程同步 `writeback_class_some`（会取 reservation + write_lock） | J3：`EvictPages(class, budget)` job + 有界配额；调用线程不执行回写 |

### J0 顺序/线性化规则

- 单一 job 队列保留全局接受顺序 `order: u64`；worker 普通执行按优先级（Critical→Normal→Background，Background 有连续批/配额限制），但 `Barrier(ino)` 必须按 order 等待其之前所有已接受 job 完成；barrier 之后的新 job 不等待/不插队。
- user job 的缓冲区生命周期：数据必须复制/钉住到 job 拥有；不能借用调用者栈并在调用者被调度走后失效。
- job 结果通过每 job 的 `WaitQueue` 返回（仿 VirtIO `Request`），调用者在等待时不持任何 Ext4 锁/reservation；取消/中断路径只能标记 job 结果，不能在 worker 仍访问缓冲区时释放。
- 同 inode 所有 job 由 worker 顺序执行；J0 暂不并行，因此不需要 stripe 锁（v10/v11 的错误就是过早引入 stripe）。

### J0 验收用例（最小）

1. `DataWrite` + `Barrier`：barrier 返回前所有先前数据 job 已完成；barrier 后提交的 job 不阻塞 barrier。
2. Critical `Barrier` 不被后续 Normal/Background 大批 job 越过（连续批上限测试）。
3. 同一 inode 顺序写/truncate/update meta 交替提交：结果与串行参考模型一致。
4. `create_child` 等目录/分配器 job 与数据写并发提交压力下宿主 `e2fsck`/重挂载一致；worker 持锁期间调用者不持锁（assert 计数）。
## 7. J0 Rust 结构草案（下一步编码入口）

```rust
enum JobKind {
    WriteRange { ino: u32, offset: u64, data: alloc::boxed::Box<[u8]> },
    Truncate { ino: u32, size: u64 },
    UpdateMeta { ino: u32, patch: MetaPatch },
    Create { dir: u32, name: String, spec: CreateSpec },
    // ... 其余入口按 §6 清单
    Barrier { ino: u32 },
}
struct Ext4Job {
    order: u64,
    class: IoClass,
    kind: JobKind,
    result: Arc<JobResult>,
}
struct JobResult {
    result: IrqSpinLock<Option<SysResult<()>>>,
    waiters: WaitQueue,
}
// submit(): 分配 order/JobResult → 入队 → 唤醒 worker → 在 JobResult.waiters 上等待；
// worker 取出 job 后执行完成，写 result，wake_all；调用者等待区间不持任何 Ext4 锁/reservation。
```

首批迁移只选 `WriteRange`（由 `write_file_range` 调用点提交）并保持其余路径 J0 暂走原直接调用；验证“等待期间调用者不持锁”与行为一致后再逐个迁移 §6 其余入口。worker 启动方式需复用内核现有 `kthread`/background task 机制（实现前先确认其 API 与退出/抢占/锁序级别）。

J0 的宿主测试可在 `tools/oscomp/tests/ext4_probe.rs` 增加对队列顺序/结果唤醒/重复完成/barriers 的确定性测试；内核集成验证需 QEMU `test_ext4.sh`、`fs_latency`、`vfs_abi`、`page_cache_reclaim` 与 A1 压力。
## 8. J0 worker 启动点确认

- `os/src/fs/mod.rs::start_background_worker()` 已用 `crate::task::spawn_kernel_worker(crate::task::INITPROC.clone(), entry)` 启动页缓存 background worker；`spawn_kernel_worker` 用 `TaskControlBlock::new_kernel_thread` 创建内核线程并加入 `KERNEL_WORKERS`/运行队列。
- J0 可在同一启动阶段再启动一个 `ext4_txn_worker_entry`，或让现有 background worker 主循环在两次 writeback pass 之间调用 `ext4::txn::run_one()`；优先选择独立 worker（避免页缓存回写阻塞 Ext4 job 队列，但需确保两 worker 间锁序/锁持有仍满足 §2）。
- `Ext4Storage` 内队列可用 `IrqSpinLock<VecDeque<Arc<Ext4Job>>>`（短临界区只改队列，不持锁等待 I/O），`WaitQueue` 用于 worker/提交者等待；job 完成后 `wake_all`。`spawn_kernel_worker` 是安全启动入口，先例见 `page_cache::background_worker_entry`。