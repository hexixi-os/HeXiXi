# 延迟分级机制语义、不变量与边界（WP1 执行稿）

- 基线：`feat/fs-io-class` @ `6cc0d88d`（2026-12-18 复核）
- 机制改造提交：`a630a571`（本文件随评估提交一并归档）
- WP2 续篇锁公平性修正：`25da1ad7`（FIFO ticket SleepMutex；契约/API 不变，见 `WP2_fifo_mutex.md`）
- 适用范围：HeXiXi OS 内核 `os/src/fs/qos.rs`、`page_cache.rs`、`ext4/native.rs`、`drivers/block/virtio_blk.rs`、`task/sched.rs`、`fs/latency.rs`

> 本文件是“可判定语义”的定义，不是收益声明。每条都给出代码路径与判定用例；未验证的部分明确标为未证。

## 1. class 的派生与生效时机

- 派生函数：`IoClass::from_sched(policy, latency_nice)`（`os/src/fs/qos.rs`）
  - `SCHED_BATCH(3)` / `SCHED_IDLE(5)` → `Background`
  - `SCHED_FIFO(1)` / `SCHED_RR(2)` / `SCHED_DEADLINE(6)` → `Critical`
  - 其余（含 `SCHED_OTHER(0)`）且 `latency_nice < 0` → `Critical`，否则 `Normal`
- 读取时机：每次 `write_cached_page` / `PageCacheView::mark_dirty` 标脏时，以及每次 `VirtIOBlock::read_blocks/write_blocks` 提交时，调用 `current_io_class()` 读取**当前任务**的调度属性。
- 生效边界：修改调度属性只影响**之后**的标脏/提交，不追溯改写已经记录的脏页 owner，也不改变已经在软件队列里的块请求 class。已经处于 dirty 的页若再次被写，按第 2 节的规则更新 owner。
- 内核 worker 自身：回写 worker 是 `SCHED_BATCH` 的普通内核任务（`page_cache::background_worker_entry`），其自己发起的块请求由它自己的 class 派生；用户线程调用 fsync/节流而同步回写时，块请求的 class 来自调用线程。**脏页记录的 owner class 与最终执行回写的块请求 class 可以不同**：例如 Normal 线程节流时回写 Background 页，页 owner 仍是 Background，但块请求按 Normal 提交。计数器 `writeback_pages_background/normal/critical` 统计按页 owner 完成的回写，不统计块请求 class；块请求 class 看 `/proc/io_qos` 的 `*_requests`。这是当前实现的事实，不做“页 owner 自动决定块请求 class”的过强声明。
- ABI 边界：`latency_nice`（`sched_attr.sched_latency_nice`，`SCHED_FLAG_LATENCY_NICE=0x80`，`SCHED_ATTR_SIZE_VER2`）是本项目自定义 / AOSP 风格的扩展，**不是主线 Linux ABI**；本内核另有自定义 `sched_group`（syscall 1050），同样不属于主线 ABI。主线兼容性只按 Linux 既有策略语义（`SCHED_OTHER/BATCH/IDLE/FIFO/RR/DEADLINE`）评估。

## 2. 脏页 owner class 规则（2026-12-18 修订）

旧规则是“历史最高 class 永不下调”。计划书指出这会让 Background 反复覆盖一个曾由 Critical 写过的脏页时继续占用 Critical 预留，属于旧等级污染。本次改为：

**规则（last-writer-wins，按脏周期）**
1. 一个页的一次“脏周期”从它由 clean 变为 dirty 开始，到写回/截断使其 clean 为止。
2. 脏周期内，每次写入后 owner = **该次标脏写者的 class**；升级、降级都立即生效，并同步调整三个全局计数（`dirty_remove(previous)` / `dirty_add(class)`）。低等级覆盖高等级记一次 `dirty_owner_downgrades`。
3. 页被写回净（`remove_dirty`）或截断/丢弃（`discard_dirty_range` / `truncate_dirty_from` / cache drop）后，脏条目连同 class 一并删除；下一次再写从新写者的 class 重新开始，不继承历史。
4. 并发多写者同页时，owner 由最后完成标脏（进入 `mark_dirty`）的写者决定；不对并发字节归属做逐字节保证（无按字节 provenance）。页内三档计数之和仍等于脏页总数。

**判定用例**（宿主 `tools/oscomp/tests/ext4_probe.rs::check_dirty_qos`，`bash tools/oscomp/test_ext4.sh`）
- Background → Normal → Background → Critical → Normal → Background 连续覆盖同一页，计数每次随之迁移，最终 Background=1；3 次降级被计数。
- flush 清脏后再次 Normal 写入，只增加 Normal，不继承旧 Critical/Background。
- 升级/降级/清脏的既有配额、驱逐顺序断言全部继续通过。

## 3. 配额定义与节流规则

设 `D = dirty_budget = max(dynamic_capacity(), 64)` 页（`page_cache.rs`；动态容量按空闲帧计算，QEMU 256M 下实测 `D=16384` 页、`bg_limit=4096` 页、`reserve=2048` 页）。

- `background_limit = max(D/4, 1)`
- `critical_reserve = D/8`
- `noncritical_limit = D - critical_reserve`
- 三个计数：`dirty_background`、`dirty_foreground`（Normal）、`dirty_critical`。页写净/截断时精确减一；`Drop for InodePageCache` 清空其所有脏条目的计数。

规则（`throttle_dirty`）：
- **Background**：当 `dirty_background > background_limit` 时只回写 Background 页，最多 8 轮、每轮取超量 `min(16)`；永不回写 Normal/Critical 页。
- **Normal**：当 `dirty_background + dirty_foreground > noncritical_limit` 时，先回写 Background 页，再回写 Normal 页；**绝不回写 Critical 页**。
- **Critical**：当 `dirty_total > D` 时，按 Background → Normal → Critical 的顺序回写，优先牺牲低等级页，尽量保留关键页。
- 写入顺序是“先标脏、再节流”：单次写入调用可能瞬时多 1 页，节流循环最多 16 轮；若回写失败或 `try_reserve_background` 让位，调用返回时仍可能超限。因此这些是**软上限/配额不变量**，不是严格硬上限。宿主测试断言了 Normal 写后 `dirty_total = noncritical_limit + 1` 的这一行为（回写 1 页后仍超 1 页）。
- 后台回写 worker：`background_writeback_step(16)` → `writeback_some`，启用时按 Background、Normal、Critical 三趟；每轮最多 16 页，之后 `suspend_current_and_run_next()` 让出 CPU；无脏页时 park 50ms（有脏页但无进展时 2ms 重试）。
- 每条触发路径都计数：`dirty_throttle_background/normal/critical` 为实际超限并进入节流的调用数；`critical_over_budget` 记录 Critical 超总预算次数；`/proc/fs_latency` 的 `dirty_throttle` 直方图只在确实超限时记录耗时。

**正反用例**：`check_dirty_qos` 覆盖 Background 自限流不碰 Critical、Normal 限流先驱逐 Background 且不动 Critical、Critical 超限驱逐顺序、纯 Critical 溢出、Background worker 三趟顺序；矩阵实验确认 `dirty_throttle_background > 0` 在压力下真实触发（见 `results/matrix_runs.csv`）。

## 4. 回写预约、fsync 前台优先与版本

结构：每个 `InodePageCache` 有一个 `Writeback { active: AtomicBool, foreground_waiters: AtomicUsize, waiters: WaitQueue }`，同一 inode 同时只有一个回写持有者。

- **启用（mask bit2=0）**：
  - 后台回写（worker 或 `foreground_priority=false` 的批量回写）在**每一页**前调用 `try_reserve_background()`：若 `foreground_waiters != 0` 则记 `reservation_background_yields` 并返回 None，当前批立即结束；否则 CAS 取得预约并记 `reservation_background_taken`，一页写完 RAII `Drop` 置 `active=false` 并 `wake_all`。
  - 前台（fsync 的 `flush_range`，或 Normal/Critical 节流回写）调用 `reserve()`：先 `foreground_waiters += 1`，尝试立即 CAS；成功记 `reservation_foreground_immediate`；失败记 `reservation_foreground_waits` 并等待，等待耗时记入 `fsync_wait_writeback` 直方图；被唤醒/成功后 `foreground_waiters -= 1` 并持有预约。
  - 因此：**前台 fsync 最多等待后台当前正在写的一页**（在有界条件下）即可取得 inode 回写权；后台在一页边界检查 waiter 让位。`reservation_*` 四个计数在压力下应变化。
- **关闭（mask bit2=1，消融）**：后台批处理在**整批开始**时尝试取得一次预约（仍检查 foreground_waiters，批间让位，避免饿死）；前台 fsync 需等后台整批结束后才能进入（复现“无前台优先”）。仍保证前进，不允许无限饥饿（2026-12-18 压测发现原先完全忽略 waiter 会饿死退出清理，已改为批间检查）。
- **版本校验**（防丢脏）：`writeback_page` 在读取任何字节**之前**快照 `DirtyEntry.generation`；拷贝快照到 scratch、调用 flusher 落盘；完成后再取锁，只有当 generation 仍相同才删除脏条目。写回窗口内任何新写都会 `dirty_gen += 1`，旧写回不清脏，下一轮重写。宿主 `check_redirty_during_writeback` 对 `flush_dirty_batch` 与 `flush_range` 两条路径都验证“写回中再写不丢脏”。
- **fsync 持久性范围**：`Ext4Inode::sync_range(0,usize::MAX)` / `sync_data` 调 `cache.flush_range`（脏页 + 可写 MAP_SHARED/unsynced 页），然后 `storage.sync_device()`（VirtIO `FLUSH`）。`flush_range` 串行 `writeback_page` 逐页完成（`submit_and_wait` 只有设备完成才返回），之后才发 FLUSH；所以**本线程 fsync 覆盖的脏数据在 FLUSH 前已到硬件完成**。`VirtIOBlock::flush()` 置 `flushing=true` 阻止新提交/软件队列 pump，等待 `pending==0`（硬件在途）后独占驱动发 FLUSH，**不等待仍在软件队列的其他请求**——这依赖“该 fsync 所需数据已由串行页写回提交并完成”的前提；若存在仅排入软件队列、尚未提交的、属于该 inode/范围的数据，其持久性不在本实现保障内。矩阵中临界 fsync 的 `fsync_own_writeback` 含 `Ext4Storage::write_lock` 等待，见边界。
- **未验证**：真实掉电/强制断电后重挂载核对已返回 fsync 记录尚未做；仅有宿主 ext4 重挂载、真实 ext4 镜像 fsync 回归、QEMU 正常退出。`fsync` 前台优先的**独立增量**尚未由同 inode 压力实验证明（主矩阵使用分离 inode，避免 POSIX fsync 刷整个 inode 的语义混淆）；标为“候选、待专门实验”。

## 5. 块设备软件队列

（`os/src/drivers/block/virtio_blk.rs`）
- 三个软件队列：`pending_critical`、`pending_front`（Normal）、`pending_back`（Background）；硬件 FIFO 之前由 `pump_locked` 选类。
- Critical 优先，但连续派发达到 `MAX_CRITICAL_STREAK=8` 且存在低等级等待时 `critical_yield` 让一次；非 Critical 之间每派发 `FRONT_PER_BACK=4` 个 Normal 后（若有 Background 可派）派发 1 个 Background；Background 在途上限 `clamp(queue_size/4,1,8)`，达到时 `record_background_throttled()` 且不派发 Background。
- 单请求上限：Critical/Normal `64 KiB`，Background `16 KiB`；`read_blocks/write_blocks` 按上限循环拆分（`submit_and_wait` 同步完成）。Background 在途上限与请求拆分在 `background_throttled` 计数和块层统计中可观测。
- FLUSH 语义不因 class/消融改变：见第 4 节；`flush()` 只等硬件在途，不等软件队列。
- 观测：`/proc/io_qos` 仍按**调用线程派生 class** 记 `foreground_requests/background_requests/critical_requests`、`background_throttled`、`background_worker_passes` 等（消融时 Accounting 仍记派生 class，调度改用 Normal）；新增分解直方图 `block_software_queue`（入软件队列→实际提交硬件）与 `block_device_service`（提交硬件→used ring 完成），以及总计 `block_queue`。

## 6. 逐层消融开关（仅实验用）

接口：`/proc/sys/kernel/qos_ablation`，十进制整数位掩码，默认 `0`；需 euid 0 或 CAP_SYS_NICE；写入 0..=7，非法值 EINVAL。实现 `os/src/fs/qos.rs`（原子 `ABLATION_MASK`），仅用于归因实验，不是稳定用户 ABI。每次写入后 `/proc/io_qos` 回显 `ablation_mask` 与三个 `*_enabled`。

| bit | 关闭层 | 作用边界（只关本层，不改变 class 派生本身） |
|---:|---|---|
| 0 (1) | CPU 调度提示 | `task/sched.rs::slice_ns` 忽略 `latency_nice`、`sched_runtime`、BATCH 的 20ms 片：所有 fair 任务统一 10ms 片；`SCHED_IDLE` 权重、RT/DEADLINE/FIFO/RR 语义保留；`IoClass::from_sched` 仍读原属性，块/脏层仍可分级 |
| 1 (2) | 块层分级/限额 | `block_sched_class` 把所有请求按 Normal 入 `pending_front`；关闭 Critical 优先/streak、4:1、Background 在途限额；`max_request_bytes` 统一 64 KiB；FLUSH/持久化语义不变；`/proc/io_qos` 仍按派生 class 记账（请求实际按 Normal 调度） |
| 2 (4) | 脏页预留/回写优先 | 三类脏页计数仍记录；取消 `bg_limit/reserve/noncritical_limit` 分桶节流，改为**全局 `dirty_budget` 软上限**：任何写者超总预算时按页序（BTree page index）跨 class 回写；`writeback_some` 不再按 class 三趟而按页序；后台回写整批持有一个 inode 预约，前台需等整批（但批间让位，不会无限饥饿）；Critical fsync 的普通块 class 优先级仍由 bit1 决定 |

**判定用例**：宿主 `ext4_probe::check_qos_ablation` 验证非法 mask 拒绝、仅 bit2 时 Background 可超过 `bg_limit` 但仍受全局 `dirty_budget` 约束、禁用 bit2 后 worker 按页号 10(N)、30(C)、50(B) 回写而启用时按 50(B)、10(N)、30(C) 回写、bit1 将 Critical 调度类映射为 Normal 且 Background 请求上限变 64KiB、恢复 0 后行为还原。QEMU 压测用 `matrix-a0..` 证明各 mask 有效。

## 7. 等待分解观测（`os/src/fs/latency.rs`）

`/proc/fs_latency` 保留原 4 类摘要与 `enabled=/buckets=` 在原位置（旧 `vfs_abi_test` 用 512 B 缓冲读取前 512 字节，故分解项放在其后），新增 5 类，全部 64 桶 2 的幂下界估计（`bucket(ns)=floor(log2(ns))+1`，返回值 `1<<(b-1)` 即桶下界，不是精确分位；精确值以实验 raw samples 为准）：

| 名称 | 起点 → 终点 | 归属 |
|---|---|---|
| `block_queue`（原） | `submit_and_wait` 入口 → 请求 result 可用（含软件排队+硬件服务） | 每请求总计 |
| `block_software_queue`（新） | 放入 Pending → pump 成功提交到硬件 ring | 块软件排队 |
| `block_device_service`（新） | 提交硬件 → used ring 完成处理 | 设备/后端服务 |
| `fsync`（原） | `Ext4Inode::sync_data/sync_range` 全程 | 总计 |
| `fsync_wait_writeback`（新） | `Writeback::reserve` 尝试 CAS 失败后等待至取得预约 | 后台正在回写页（inode 预约） |
| `fsync_own_writeback`（新） | `flush_range` 取得预约后 → 完成全部脏页/映射页同步回写；含 flusher 内部 `Ext4Storage::write_lock` 等待与块请求 | 自身同步回写及 ext4 全局写锁等待 |
| `fsync_device_flush`（新） | `sync_device()` 调用耗时（含元数据写入+FLUSH） | 设备/元数据屏障 |
| `dirty_throttle`（原） | `throttle_dirty` 确实超限时全程 | 限流阻塞 |

- 覆盖：`fsync total ≈ fsync_wait_writeback + fsync_own_writeback + fsync_device_flush + 残差（元数据 truncate_inode/调度等）`；`block_queue ≈ block_software_queue + block_device_service + 残差`。各段存在嵌套（own 含块软件/设备等），文档不把它们当作可简单相加的互斥项。
- 采样开销（部分测量，2026-12-18 晚）：`/proc/sys/kernel/sched_latency_stats` 仍一键关闭所有直方图 record（启用计数为 0 时直接返回；off 时 `block_queue` 累计计数冻结）。A1 on/off 3 轮交替：p50 +9.1%、p90 +17.2%、p99 +2.0%、吞吐 −6.5%、Normal p50 +11.2%；独立 stats-off 3 轮矩阵中 A1 p50/p99=19.71/64.50ms 仍差于 A4 13.43/22.51、A0 10.22/23.78（与 on 矩阵的 A1 18.81/64.02、A4 13.89/24.76、A0 11.68/24.21 对比方向一致）。样本小/宿主噪声，**不能据此宣称低开销，也不报精确开销上界**；主结论对采样状态稳健。见 `results/observation_overhead.md`、`results/stats0/`。
- 所有机制计数（qos.rs）为原子计数，不依赖采样开关，压力下会变化；2026-12-18 QEMU 矩阵已验证 `dirty_throttle_background`、`reservation_*`、`writeback_pages_*`、`*_requests` 等非零/增长。

## 8. 不变量与正反用例清单

| # | 不变量 | 正例/反例测试 | 本次状态 |
|---|---|---|---|
| I1 | class 派生映射唯一且确定 | host `ext4_probe::check_dirty_qos`、QEMU `/proc/<tid>/sched` 与 `critical_requests>0` | 已证（QEMU 矩阵/基线回归） |
| I2 | 每次 dirty 变化三计数之和等于总脏页；清脏/截断/drop 精确减一 | host `check_dirty_qos` 各阶段计数断言、`check_background_writeback_persists` 结束为 0 | 已证（host） |
| I3 | LWW：低 class 覆盖必须迁移计数并清除旧预留资格；清脏后不继承 | host `check_dirty_qos`（本次新增断言）、`dirty_owner_downgrades` 计数 | 已证（host）；内核 QEMU 未专门单测 |
| I4 | Background 不驱逐 Normal/Critical；Normal 限流不驱逐 Critical；Critical 超限按 B→N→C | host `check_dirty_qos` 多段配额/驱逐断言 | 已证（host）；QEMU 压力 `dirty_throttle_background>0` 且 Critical/Normal 并发完成 |
| I5 | 写回窗口内新写不被误清脏 | host `check_redirty_during_writeback` 两条路径 | 已证（host） |
| I6 | 同一 inode 同时至多一个写回预约持有者；前台等待有界（启用时至多当前后台页）；RAII 释放 | 代码审视 + host 并发压力（矩阵 `reservation_foreground_waits` 非零时无挂死）+ QEMU 矩阵 | 部分证：QEMU 前台 wait 次数/完成；缺专门确定性调度测试与 lockdep 长跑 |
| I7 | Background 持续前进，不被 Critical 无限饿死 | QEMU 矩阵后台字节与最长无进展间隔（见 results/matrix_summary.md）；A0/A4 无分级与 A1 对比 | 部分证：短跑 QEMU 有进展；无硬实时上界证明；后台最大间隔有秒级样本 |
| I8 | fsync 返回前其覆盖数据已完成设备持久化 | host `check_fsync_full_range_persists`、`check_background_writeback_persists`、QEMU fsync 回归；掉电/强制重置未做 | 未完全证：缺真实掉电注入 |
| I9 | 消融只关闭本层、不改变 IoClass 派生；关闭 dirty 仍保留全局预算与前进 | host `check_qos_ablation`；QEMU matrix mask 7/4/0 三组计数器 | 已证（host）+ QEMU 行为趋势 |
| I10 | `/proc/fs_latency` 旧字段兼容（前 512B 含旧 4 类+enabled）；`/proc/io_qos` 旧字段兼容 | QEMU `vfs_abi_smp2`、`fs_latency` 回归通过 | 已证（QEMU） |

## 9. 已发现边界与风险（必须随结论一起报告）

1. **Ext4 全局 `Ext4Storage::write_lock: SleepMutex`**：所有 ext4 写/元数据事务（含后台回写 flusher 的每页 `write_file_range`）串行化。QEMU 压力中 `fsync_own_writeback` 占主导，而块软件排队只占很小一部分（<0.2ms 级）。这块全局锁等待不在现有跨层优先级覆盖范围，可能吞掉脏页/块层带来的收益；见 `results/matrix_summary.md` 与原始日志。
   - **2026-12-18 续篇修复**：原 `SleepMutex` 的 try-acquire + `wake_one` 没有 handoff 保护，后台回写循环释放后立即重新 `lock()` 可以从被唤醒的 Critical fsync 手中抢锁（barging），将 fsync 饥饿到 100ms 级。`25da1ad7` 改为 FIFO ticket lock（`next_ticket`/`serving`、blocking 取票按序进入、`try_lock` 不插队、释放 `serving+=1` + `wake_all`；`lock_interruptible` 被中断后等到轮次、drop guard 再返回 EINTR）。契约/API 不变，所有 SleepMutex 使用者生效。同协议 QEMU：A1 Critical fsync p50 103.15→18.81ms、p99 951.99→64.02ms；A4 p50 46.28→13.89ms、A0 29.09→11.68ms。但完整机制 A1 仍差于 A4/A0（p99 64.02 vs 24.76/24.21ms），核心负结果未变。
   - **剩余代价**：FIFO 后 dirty 开启的 A1/A2/A3 仍比 dirty 关闭的 A4/A0 差约 35% p50 / 150%+ p99，且 A1 每轮 `dirty_throttle_background` ~6170 次（A4 ~29 次），Background 自限流在调用线程内同步执行 Ext4 事务仍是主要额外锁竞争者。尝试把 Background 自限流借忙让出 handoff 给 worker 导致严重退化（A1 仅7样本、p50≈2.55s），已回退；`results/wp2btry/`、`WP2_fifo_mutex.md` §4。
2. **fsync 刷新语义**：`flush_range(0,MAX)` 刷整个 inode 的所有脏页。把后台大文件与 Critical 小记录放同一 inode 时，每次 fsync 按 POSIX 语义会刷后台全部脏页（本次校准 calib-a1 中出现 68 s）；主矩阵因此用分离 inode。fsync 前台优先只解决“等后台预约”的问题，不能绕过全 inode 刷脏的语义。
3. **owner class 是最近写者而非 CPU 时间的确定性 owner**：并发同页时按最后标脏顺序，属于可接受的近似；不提供按字节归属。Block 请求 class 与页 owner 可能不同（见 §1）。
4. **配额是软上限**：先标脏后节流、回写失败/让位可能超限；不能宣称硬上限或硬实时保证。
5. **没有真机、没有掉电测试、没有 LA64 QEMU 复跑**（本次时间预算内只做 RV64 QEMU；基线 LA64 回归未重跑），相关主张继续标“未证/待做”。
6. **观测开销仅部分测量**：见 §7；on/off 有若干百分点差异但样本小且方向不一致，仍不使用“低开销”作为已证结论。
7. **压测 teardown 发现**：当后台大文件的 inode 最后引用由用户线程 close 触发同步刷脏、同时内核回写 worker 仍在写时，退出清理可能长时间不返回。实验程序在 main 持有 fd 并在结束显式 unlink/close 后退出规避（见 `experiments/qos_pressure.c`）；根因与是否存在于基线提交未定，标为已观察待修问题。
