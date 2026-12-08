# 统一内存压力感知与动态分片 Adaptive 页缓存设计文档（PR-36）

## 1. 模块定位与边界

- **所属架构层级**：
  - `os/src/mm/frame_allocator.rs`（物理页帧分配与水位线压力感知）
  - `os/src/fs/page_cache.rs`（16 分片动态容量 Active/Inactive + Adaptive 页缓存与脏页回写）
  - `os/src/fs/mod.rs`、`os/src/fs/procfs.rs`（`/proc/page_cache` 与 `/proc/meminfo` 实时观测接口）
- **负责范围（In Scope）**：
  - 维护 `TOTAL_FRAMES` / `FREE_FRAMES` 无锁原子统计与三级物理内存水位线（`WMARK_MIN` / `WMARK_LOW` / `WMARK_HIGH`）。
  - 在 `frame_alloc()` 低于 `WMARK_LOW` 或分配失败时，触发带每核防递归守卫的非阻塞批量直接回收 `reclaim_batch()`。
  - 将全局单一 `CACHE` 拆分为 16 个独立分片（`NUM_SHARDS = 16`），每分片持有独立 Level 3 `IrqSpinLock<Option<CacheShard>>`，降低多核文件访问锁竞争。
  - 按空闲物理帧水位弹性计算 `dynamic_capacity()`（支持 `page_cache_fixed_256` 编译特性以复现历史 256 页基线对照）。
  - 在分片内结合 Active/Inactive 两级晋升与 Adaptive 抗顺序扫描污染（`ReadStream` + 幽灵历史 `History`），回收优先驱逐 Inactive 尾部干净页（`Arc::strong_count == 1`）。
- **明确不负责范围（Out of Scope）**：
  - 匿名页交换分区（Swap）与后台内核回写线程（当前脏页回写仍在锁外按脏页水位同步/批量触发）。
  - 跨节点 NUMA 策略。

---

## 2. 核心数据结构与水位联动

```mermaid
flowchart LR
    FA["BitmapFrameAllocator\nTOTAL_FRAMES / FREE_FRAMES (AtomicUsize)\nWMARK_MIN / WMARK_LOW / WMARK_HIGH"]
    FA -- "free < WMARK_LOW (PerCpu 防递归)" --> Reclaim["page_cache::reclaim_batch(n)\n轮询 16 分片 try_lock() 驱逐干净页"]
    FA -- "dynamic_capacity() 弹性容量" --> Shards["SHARDS[16] (Level 3 IrqSpinLock)\n(fs, inode, index) 哈希分片"]
    Shards --> Evict["Active / Inactive + Adaptive\n优先驱逐 Inactive 尾部未固定页\n顺序扫描旁路防污染"]
    Shards -- "dirty_pages >= dirty_watermark()" --> WB["writeback_some / flush_dirty_batch\n释放所有分片锁后刷盘"]
```

- **三级水位线**：
  - `WMARK_MIN = max(64, total * 2%)`
  - `WMARK_LOW = max(192, total * 6%)`
  - `WMARK_HIGH = max(384, total * 12%)`
- **动态容量曲线（`dynamic_capacity()`）**：
  - `free <= WMARK_MIN`：收缩至 128 页，主动让出物理帧给匿名页与进程栈；
  - `free < WMARK_LOW`：保持 256 页；
  - `WMARK_LOW <= free < WMARK_HIGH`：在 256 页与 `max_cap / 2` 间线性过渡；
  - `free >= WMARK_HIGH`：在 `[256, min(total / 2, 16384)]` 内随可用余量自动扩容（1 GiB RAM 下最高 64 MiB）。

---

## 3. 并发模型与锁序

严格遵守 [ARCHITECTURE.md](../ARCHITECTURE.md) §4 的全局 8 级锁序：

| 锁对象 | 锁类型 | 所属级别 | 关键不变量 |
|---|---|---|---|
| `SHARDS[0..16]` | `IrqSpinLock<Option<CacheShard>>` | **Level 3** | 按 `(fs, inode, index)` 哈希独立加锁；`get_or_load` 在 `frame_alloc()`、磁盘读与 `writeback_some()` 之前释放分片锁 |
| `DIRTY_CACHES` | `IrqSpinLock<Vec<Weak<InodePageCache>>>` | **Level 3** | 仅拷贝 `Arc` 快照后立即释放，锁外逐个 `flush_dirty_batch` |
| `FRAME_ALLOCATOR` | `IrqSpinLock<BitmapFrameAllocator>` | **Level 7（叶子锁）** | `frame_alloc()` 必须在**不持有 `FRAME_ALLOCATOR` 锁**时调用 `reclaim_batch()` |

### 无死锁直接回收保障
1. **每核防递归守卫（`RECLAIMING: PerCpu<AtomicBool>`）**：防止 `frame_alloc() → reclaim_batch() → ... → frame_alloc()` 在同一核重入。
2. **全路径非阻塞 `try_lock()`**：`reclaim_batch()` 轮询 16 个分片时只调用 `SHARDS[idx].try_lock()`，跳过已被占用的分片，彻底杜绝从持有 Level 2~6 锁的路径进入 `frame_alloc()` 时的锁序反转或自死锁。
3. **回收路径零磁盘 I/O**：`reclaim_batch()` 只驱逐 `Arc::strong_count == 1` 的干净未固定页，绝不在回收路径中调用 `SleepMutex` 或块设备写盘。

---

## 4. 关键机制与边界条件

- **Active / Inactive 晋升与幽灵历史**：首次加载页进入 Inactive（`active = false`），再次命中 `touch()` 或从 `History` 幽灵队列重入（refault）时晋升 Active（`active = true`）；淘汰优先扫 Inactive 尾部，保护热工作集不被一次性冷读驱逐。
- **Adaptive 抗顺序扫描污染**：`ReadStream` 连续跨 8 页判定为顺序扫描；当分片达到当前 `shard_capacity()` 且目标页不在幽灵历史中时直接旁路缓存，避免大文件顺序读冲刷热点页。
- **动态收缩**：当内存压力升高导致 `shard_capacity()` 下降时，`admit()` 自动裁剪超出新容量的多余缓存页。

---

## 5. 验证与回归门禁

- **宿主机单测**：`cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs`
- **四套内核零告警构建**：`make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1`
- **功能与压力回归**：`test_page_cache_policy.sh`（含 `PAGE_CACHE_FIXED_256=1` 与动态模式对照）、`test_ext4.sh`、`test_overlay_fs.sh`、`test_persistent_fs.sh`、`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_smp_scale.sh`（2/4/8 核）及低内存直接回收压测。
