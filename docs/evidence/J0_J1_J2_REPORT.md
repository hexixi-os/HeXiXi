# Ext4 事务 worker 重构 J0/J1/J2 交付报告（2026-12-20）

> 后续 J3/J4、更强故障注入与 LA64 验证见 [`J3_J4_REPORT.md`](J3_J4_REPORT.md)。

> 实现源码、测试日志与结果均在仓库内。最终内核构建：`/home/rc/wt/qos-eval/j0/kernel-rv-smp`，
> sha256 `ecead24582d96646d49d38d688222d3e0da742f72891c43f3e842a55b3e86db2`（RV64 SMP=1 构建）。
> 原始日志：`docs/evidence/raw/j2/`；正式矩阵：`docs/evidence/results/j2final/`，同轮基线 `docs/evidence/results/j2base/`。

## 1. 实现内容

### J0：单 owner Ext4 事务 worker + 有界队列

- 新增 `os/src/fs/ext4/txn.rs`：
  - `Ext4Job`、`JobKind`、`JobResult`（含 `WaitQueue` 等待者）、有界 `TxnQueue`
    （容量 64 个待执行 job；满队列时提交者睡眠在 `space_waiters`，不持有队列自旋锁等待）。
  - 每个 job 自己拥有 `Box<[u8]>`/名字/参数，调用者在 `src/fs/ext4/write.rs` 提交后等待
    自己的 `JobResult`，不再在调用线程持有 Ext4 全局 `write_lock`。
  - 单 worker `ext4_txn_worker_entry` 通过
    `crate::task::spawn_kernel_worker(crate::task::INITPROC.clone(), ...)` 与页缓存 worker
    一起在 `fs::start_background_worker()` 启动；工作队列由 per-storage `TxnQueue` 注册。
  - 启动阶段（`init_runtime_dirs`，此时 boot 线程还没有 TCB/current task）提交的元数据
    job 采用协作式 `run_one()` 排空，避免在无调度任务时 WaitQueue park 死锁。
  - `IoClass` 由提交时捕获；worker 执行 job 时通过 TCB 上的 `AtomicU8 io_class_override`
    临时恢复该 job 的块层 class，避免迁移后所有 write 都被算成 worker 的 Background。
  - 队列按 class 优先级（Critical→Normal→Background）调度，并加入了防饥饿上限：
    Background 最多被连续越过 4 次，Critical 连续 4 次后给 Normal 让路；host 测试覆盖
    容量边界、优先级、barrier、单次结果唤醒、重复完成不覆盖。
- 首批仅迁移 `write_file_range`（`WriteRange` job），验证通过后按设计文档 §6 逐个迁移了
  `write.rs` 中全部取全局锁的变更入口：
  `Truncate`、`UpdateMeta`、`Fallocate`、`Create`、`CreateSymlink`、`Link`、`Unlink`、
  `Rename`、`ReclaimInode`（`WriteRange` 为初始项）。至此所有 Ext4 变更 job 都由同一个
  事务 worker 顺序执行，调用者等待时不再持有 Ext4 写锁/ inode 锁。

### J1：锁外块 I/O

- 迁移完成后，worker 是唯一的 Ext4 变更执行者；删除了 `write.rs` 全部 10 处
  `lock_write()` 临界区获取（`write_lock` 字段保留为兼容/诊断的休眠字段）。因此 worker
  执行数据块、inode/bitmap/group descriptor/extent 等任何块 I/O 时都不持有旧全局写锁。
- 修复了 30 轮易失缓存测试暴露的既有竞态：`Ext4Inode::write_at` 现在先发布
  `live_size`/inode size，再把页标脏唤醒后台回写。否则当写入刚好填满一页时，后台 worker
  可能读到旧 size 只写旧前缀、随后清 dirty，导致 fsync 后页尾记录丢失（失败样本恰好是
  每页最后一条记录的 `bad_at`）。

### J2：fsync barrier + 异步有序 FLUSH

- `sync_data` / `sync_range` / `sync_all_inodes` 改走 `sync_device_barrier(ino)`：
  - 常见快路径：对本 inode 无已排队/正在执行的旧 job 时，调用者在队列状态里预留
    per-inode barrier order（阻塞后续同 inode job），直接发起有序块设备 FLUSH，避免额外
    worker 唤醒/调度往返；实测这消除了约 6–9 ms/fsync 的握手延迟。
  - 有同 inode 旧工作时，回退入队真正的 `Barrier { storage, ino }` job，worker 排空该
    inode 的旧 job 后再 FLUSH；`ino=0` / `storage=None` 仍保持全局 barrier 语义。
- 接回 v6 的异步有序 FLUSH：本地 fork `third_party/virtio-drivers` 增加
  `flush_blocks_nb` / `complete_flush_blocks`，`virtio_blk.rs` 给请求分配顺序号，FLUSH
  排空所有更早的写请求（读请求不参与 durability 顺序，不再阻塞 FLUSH）、等待更早的
  in-flight 写完成后提交 FLUSH，后续写请求在软件队列等待 FLUSH 完成。
- 额外新增 `ext4_sync_device_worker` 延迟分解观测（J2 调试用），不改变既有计数器。

## 2. 验证结果（最终内核）

### 宿主

- `bash tools/oscomp/test_ext4.sh`：PASS（lru / adaptive / none 三种页缓存策略构建均通过；
  含新增 txn queue 测试及 Ext4 持久化、fsync、background writeback、QoS 回归）。
- `LOCKDEP=1 bash tools/oscomp/test_ext4.sh`：PASS（lockdep 未报错）。
- `cargo test -p hx-sched`：9 + 4 passed；`cargo test -p hx-sync`：13 passed。
- 新增 host 确定性测试覆盖：有界队列满拒绝、Critical 优先级、Background 防饥饿、
  全局/按 inode barrier 顺序、结果 WaitQueue 唤醒、重复 completion 不覆盖结果；
  `host_check_write_submission` 断言调用者提交后 `write_lock` 空闲。

### QEMU RV64（最终内核，SMP=2，日志 `docs/evidence/raw/j2/regress/`）

全部 PASS：
`fs_latency`、`vfs_abi`、`sched_policy`、`sched_advanced`、`page_cache_reclaim`、
`fork_cow`、`mmap_vma`、`overlay_fs`、`pipe_wait`、`elf_demand`、`persistent_fs`。

### 易失写缓存耐久性（最终内核）

`KERNEL=/home/rc/wt/qos-eval/j0/kernel-rv-smp bash docs/evidence/experiments/run_crash_test_vol.sh <kernel> 30 8`

- 结果：**30/30 PASS**（`docs/evidence/raw/j2/powerloss-30/summary.txt`）。
- 每轮：guest 逐条 pwrite + fsync、fsync 返回后才打印 `CRASH_ACK`；宿主 8s SIGKILL QEMU，
  重启同一镜像验证所有 ACK 记录、运行 `e2fsck -fy`（所有轮 rc=0）。
- 30 轮最终内核验证：`verified_valid >= acked_max` 全部成立（部分轮多 1 条为未 ACK 但已被
  FLUSH 的合法边界）。
- 过程中保留负结果：修复 live_size 竞态前 30 轮出现 2 轮 FAIL（`docs/evidence/raw/j2/powerloss-before-live-size-fix/`）；
  修复后、性能优化前 30/30；最终快路径版再次 30/30。

### 正式性能矩阵（RV64 QEMU SMP=2、256MiB、2MiB/s 写在限、5 轮交错）

最终内核：`docs/evidence/results/j2final/matrix_summary.md`；同时间基线（wp3）：`docs/evidence/results/j2base/matrix_summary.md`。

| 组 | 内核 | Critical n | Critical fsync p50 µs | p99 µs | 后台吞吐 MiB/s |
|---|---|---:|---:|---:|---:|
| A0（mask7） | final | 453 | 11569.8 | 40375.9 | 13.15 |
| A0（mask7） | baseline | 597 | 15561.7 | 65584.9 | 13.11 |
| A4（mask4） | final | 432 | 12889.6 | 46699.9 | 13.15 |
| A4（mask4） | baseline | 628 | 13988.8 | 68679.7 | 13.13 |
| A1（mask0） | final | 1003 | 16845.0 | 71309.1 | 9.20 |
| A1（mask0） | baseline | 732 | 27725.9 | 80105.7 | 9.51 |

- A1 Critical fsync p50 **16.85 ms**（设计验收目标约 15 ms 量级；基线 27.73 ms），
  p50/p99 均改善，样本数 1003 高于基线 732，后台吞吐 9.20 vs 9.51 MiB/s（同范围波动）。
- A0/A4 的 Critical p50/p99 与后台吞吐均不高于同时间基线（无退化）。
- 说明：早期仅修 J0/J1/J2 但未做快路径 barrier 时，A1 p50 曾退化到约 26.8 ms；
  上述最终结果是在修复 per-inode barrier / 快路径 / 忽略旧读阻塞后才重跑的正式矩阵。

## 3. 未纳入本轮的后续（设计 §3 阶段）

- J3：`throttle_dirty` 异步 EvictPage/配额化（本轮未改调用线程的 dirty throttle 行为）。
- J4：worker 内多 inflight/分片 worker、按 range reservation 的进一步并行。
- 仍保留的边界：本实现以单事务 worker 串行化全部 Ext4 元数据/数据变更；page-cache
  `writeback.reserve()` 既有模型未在 J1/J2 中重构为按页/范围 reservation（J3 范围）。
- 这是 QEMU RV64 与软件易失缓存注入验证，不等价于真机/物理掉电证明。
