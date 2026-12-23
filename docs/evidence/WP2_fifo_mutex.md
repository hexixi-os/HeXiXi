# WP2 续篇：Ext4 全局写锁的 SleepMutex 抢锁饥饿定位与 FIFO 修正

- 前序证据：`WP0_baseline.md`、`evidence_ledger.md`、`results/a630_pre_fifo/`
- 新代码提交：`25da1ad781359363fa48ff810bb5ae730361ad1c`（`fix(sync): make SleepMutex blocking acquisition FIFO (ticket lock) to stop write_lock barging`）
- 最终实验内核：`~/wt/qos-eval/wp2/kernel-rv-smp`，sha256 `050a00645e22e142e8ec140807fad1066d63b06ffd819119a03618d01cb3d88c`（RV64 SMP=1，`raw/wp2/build-rv-smp.log`）
- SMP+LOCKDEP 内核：sha256 `016e88406a86c5d6fb262883191dc329c0d9f1e4df788d562d177223692445d9`（`raw/wp2/build-rv-smp-lockdep.log`）

## 1. 上一轮负结果的关键线索

在 `a630a571` 上，`fsync_own_writeback`（取得 per-inode 回写预约后、flush_range 自身的同步回写时间）占 Critical fsync 的绝大部分；块软件排队与设备服务仅占很小一部分。`fsync` 典型 100 ms 级，而 `block_software_queue` 仅约 0.03 ms p50。

读 `crates/hx-sync/src/sleep_mutex.rs` 发现：`SleepMutex::lock()` 用 `try_acquire_flag` + `WaitQueue::wake_one`，没有所有权交接保护（handoff）。A 释放锁时置 `locked=false` 并只唤醒一个 waiter；正在运行（或被调度）的 B 线程（例如 Ext4 后台回写循环在写完一页后立即再次 `lock()`）可在被唤醒的 Critical fsync 真正运行前用 `try_acquire` 抢走锁。Ext4 用一把全局 `Ext4Storage::write_lock: SleepMutex<()>` 串行化全部 `write_file_range`/`truncate_inode`/元数据事务，因此后台回写线程的连续抢锁会把 Critical fsync 饥饿数十到数百 ms。之前 A1 比 A0/A4 更差，dirty 层开启导致后台频繁同步写回，放大了这个既有锁公平性缺陷。

## 2. 修正（25da1ad7）

`SleepMutex` 改为纯 ticket FIFO 锁：

- 字段：`next_ticket: AtomicUsize`、`serving: AtomicUsize`、`waiters: WaitQueue`；去掉 `IrqSpinLock<bool>`。
- `lock()`：`ticket = next_ticket.fetch_add(1, Relaxed)`；若 `serving != ticket` 则 `wait_until_uninterruptible(|| serving == ticket)`；满足后获得临界区并执行原 lockdep `acquired` 钩子（`check` 在排队前执行）。
- `Drop`：`serving.fetch_add(1, Release)`，并 `waiters.wake_all(IN|OUT)`。必须 wake_all：WaitQueue 注册顺序不保证等于 ticket 顺序；只有拿到新 `serving` 的那个 ticket 能进入，其余重新注册等待。这样新来的锁请求不能插队；每个 waiter 最多等前面已排队的人数。
- `try_lock()`：仅当 `next_ticket == serving` 且 CAS `next_ticket` 成功时获得，不阻塞、不插队。
- `lock_interruptible()`：同样取 ticket；若等待期间被信号中断，仍等到轮到自己，先 drop guard 释放再返回 `EINTR`（不留下 ticket 空洞死锁）。当前内核没有调用者，但保留 API 语义。
- 对外 API/Guard 类型未变；所有 SleepMutex 使用者（Ext4 write_lock、其他文件系统/进程锁）自动受益。`try_acquire_flag` 删除。

### 验证
- `cargo test -p hx-sync`：13 passed（`raw/wp2/cargo-test-hx-sync.log`）
- `cargo test -p hx-sched`：29 passed；宿主 `test_ext4.sh`：exit 0（`raw/wp2/test_ext4.log`）
- RV64 QEMU（SMP=2）普通内核：`fs_latency`、`sched_policy`、`sched_advanced`、`vfs_abi_smp2`、`basic_abi` 全部通过（`raw/wp2/*.qemu.log`）
- RV64 SMP=1 `LOCKDEP=1` 构建成功；QEMU SMP=2 LOCKDEP 内核 `vfs_abi`、`sched_advanced`、`fs_latency` 全部通过（`raw/wp2/lockdep_*.log`）

## 3. 同协议前后对比（RV64 QEMU SMP=2、256 MiB、盘写限速 2 MiB/s、72 MiB 后台文件、5 轮交错，A0/A4/A1 各 5 轮）

| 组 | 版本 | Critical n | fsync p50 ms | fsync p99 ms | max ms | 后台吞吐 MiB/s（均值） | 后台最长无进展 ms |
|---|---|---:|---:|---:|---:|---:|---:|
| A0 mask=7 | a630 前序 | 331 | 29.09 | 270.95 | 601.0 | 13.30 | 375.9 |
| A0 mask=7 | FIFO 后 | 550 | **11.68** | **24.21** | 115.8 | 13.20 | 352.4 |
| A4 mask=4 | a630 前序 | 287 | 46.28 | 276.56 | 437.8 | 13.26 | 453.9 |
| A4 mask=4 | FIFO 后 | 685 | **13.89** | **24.76** | 37.2 | 13.18 | 355.0 |
| A1 mask=0 | a630 前序 | 151 | 103.15 | 951.99 | 964.5 | 9.25 | 1840.2 |
| A1 mask=0 | FIFO 后 | 1068 | **18.81** | **64.02** | 70.6 | 8.03 | 3007.5 |

- 修正让所有组的绝对延迟大幅下降：A1 p50 103.15→18.81 ms（−81.8%）、p99 951.99→64.02 ms（−93.3%）；A4 p50 −70.0%、A0 p50 −59.8%。A1 样本数 1068 ≥1000（p999 字段见 `results/matrix_summary.json`，其他组 n<1000 不报 p999）。
- **但核心负结果未变**：FIFO 后 A1 相对最强局部基线 A4 的 Critical fsync p50 高约 35%、p99 高约 159%，后台吞吐低约 39%，后台最长无进展 3.0 s vs 0.36 s；相对 A0 也显著更差。A2/A3 在同次 10 轮 final 矩阵中为 13.48/15.02 ms p50、69.86/59.07 ms p99、748.83/1081.88 ms p999（A1/A2/A3 均 dirty 开启），A4/A0（dirty 关闭）仍明显更好。故“完整跨层机制有收益”仍**未证/负结果**；FIFO 修正只是移除了一个既有锁公平性缺陷，是必要的工程修复。
- 剩余差异的线索：A1 每轮 `dirty_throttle_background` 均值约 6170（A0/A4 仅 29–45），Background 自限流在用户后台线程上下文里做同步 Ext4 事务，仍是额外锁竞争者；`fsync_own_writeback` 仍显著高于 A4/A0。
- **正式 10 轮扩样（2026-12-19 追加）**：A0/A4/A1 各10轮交错（内核同 wp3 `73e9…40d7be`），n=1377/1465/2078 均≥1000：A1 Critical fsync p50/p99/p999=15.42/63.72/200.03 ms，A4=10.43/24.01/37.19 ms，A0=9.41/22.53/113.06 ms；A1 后台吞吐 8.80 vs A4 13.28/A0 13.27 MiB/s，最长无进展 3008 vs 355/352 ms。与 5 轮中间结果方向一致：**FIFO 修复的绝对改善成立，但 A1 仍显著差于 A4/A0（p50 +47.8%、p99 +165.4%、p999 +438% vs A4），核心负结果不变**。5轮中间结果见 `results/fifo5round/`，正式结果 `results/matrix_summary.md`、`raw/exp/wp2final-*-r6..10.log`。

## 4. 尝试过但失败的下一步（已回退，保留负证据）

在 `page_cache.rs::throttle_dirty(Background)` 中尝试把超限刷脏交给内核 worker：背景线程 `wake_background_writer()` 后循环 `suspend_current_and_run_next()` 让出，最多 256 次再回退同步回写（构建内核 sha256 `b0d99d69…`，`raw/wp2b/`）。3 轮 trial（`wp2btry-*`，结果 `results/wp2btry/`）A1 退化到仅 7 个 Critical 样本、p50≈2.55 s、后台 3.33 MiB/s；说明该 handoff 方式导致 worker/后台线程调度不正常（或让出循环反而抢占 worker），**已用 git checkout 回退，未进入最终代码**。该实验不改变最终内核/结论。

## 5. 后续建议（按收益/风险排序）

1. 继续分析 dirty 开启时 Background 自限流为何使 `fsync_own_writeback` 比 A4 高约 35%：优先检查 `throttle_dirty(Background)` 的同步回写是否应与 worker 合并/让 Background writer 睡眠等待（不能用上述忙让出），或增大其批大小而降锁频率；改动前先加 `fsync_own_writeback` 按 class、Ext4 write_lock 等待计数以便归因。
2. 在修复后再跑 ≥1000 次 fsync/组 × ≥5 轮 + 真机弱存储；当前只到 1068 个 A1 样本，A0/A4 仍 550/685。
3. 本次 FIFO 修改影响所有 SleepMutex 使用者，建议后续在 LOCKDEP 下跑 SMP 长压（page cache reclaim、VFS ABI、scheduler）与多核回归，确认唤醒开销（wake_all）与锁序无副作用。
