# WP2 / H2：Background 自限流改为睡眠+worker 刷脏（失败尝试，已回退）

- 日期：2026-12-18 晚
- 依据：`mechanism_model_v2.md` §3 H2、H1 结果（`fefb1d96` / `results/h1_lock_wait_summary.md`）
- 内核：`~/wt/qos-eval/wp4/kernel-rv-smp`，sha256 `420dca7c55a5480976eed74910699d0d12e2da790734318fa410cbcc127d09ac`（`raw/wp4/build-rv-smp.log`，在 `37781b67` 的 H1 观测基础上改 `page_cache.rs::throttle_dirty(Background)`）
- 结果：**H2 的预注册收益门未通过 → 机制收益仍未证；改动已 `git checkout -- os/src/fs/page_cache.rs` 回退，未进入最终代码。** 原始 trial 与结果保留作负证据（`results/h2try/`、`raw/exp/h2try-*`）。

## 1. 动机（来自 v2 模型 / H1）

H1 已证实：FIFO 后剩余差异主因是 Ext4 全局 `write_lock` 等待；A1 每轮 `dirty_throttle_background` 约 6170 次（A4 约 29），Background 自限流在用户后台线程上下文同步执行 Ext4 事务是额外锁请求源。v2 H2 假设：若把 Background 超限后的刷脏工作交给 SCHED_BATCH 内核 worker，并让用户后台写者真正**睡眠等待**（不是此前 `wp2btry` 的忙让出），可降低锁请求竞争、改善 Critical fsync，同时要求后台吞吐下降 ≤10%、持续进展。

## 2. 实现（临时，已回退）

在 `page_cache.rs`：

- 新增 `DIRTY_ROOM_WAKE: WaitQueue`。
- `throttle_dirty(Background)` 发现 `dirty_background > limit` 时：`wake_background_writer()` 后在 `DIRTY_ROOM_WAKE` 上 `register_event` + `park_registered(deadline=now+2ms)` 循环睡眠（最多 64 次 ≈128ms），醒来重查；每 4 次重新唤醒 worker。
- worker `background_worker_entry` 每轮 `background_writeback_step(16)` 后 `DIRTY_ROOM_WAKE.wake_all()` 唤醒被限流的写者。
- 若睡眠循环后仍超限，回退原有同步 `writeback_class_some(Background, ...)`，保证不丢进展。

与 `wp2btry` 的失败忙让出相比，本实现确实让后台写者睡眠让出 CPU；QEMU 未死锁且正常退出。

## 3. H2 结果（RV64 QEMU SMP=2、256 MiB、2 MiB/s、72 MiB、warmup 1500ms+测量5000ms；A0/A4/A1 各 3 轮交错）

| 组 | Critical n | Critical fsync p50 [95% CI] | p99 [95% CI] | 后台吞吐 MiB/s | 后台最长无进展 ms |
|---|---:|---:|---:|---:|---:|
| A0 mask=7 | 352 | 11.00 [10.22, 11.60] ms | 20.85 [20.05, 24.36] ms | 13.27 | 364.1 |
| A4 mask=4 | 477 | 11.20 [10.82, 11.66] ms | 21.48 [20.37, 21.71] ms | 13.25 | 372.3 |
| A1 mask=0 | 703 | **12.95 [12.60, 13.15] ms** | **25.37 [22.38, 28.26] ms** | **3.57** | 335.7 |
| 对比 FIFO 前 A1（wp2final，5轮） | 1068 | 18.81 ms | 64.02 ms | 8.03 | 3007.5 |

- H2 相对之前 FIFO A1：p50 18.81→12.95ms（−31%）、p99 64.02→25.37ms（−60%）；说明“减少后台调用线程的同步 Ext4 事务”方向确实能进一步降 Critical 尾部，与 v2 模型一致。
- **但 H2 相对最强局部基线 A4/A0**：A1 p50 仍高约 15.6%/17.7%，p99 仍高约 18.1%/21.7%；**没有达到预注册“至少一个尾部分位数改善 ≥15%”**（方向反而是更差）。
- **总吞吐预注册门失败**：A1 后台用户写入吞吐 3.57 vs A4 13.25 MiB/s（−73%，远超 ≤10% 允许损失）。后台最长无进展 335.7ms 与 A4/A0 相当（进展连续性 OK），但可接受吞吐大幅下降。
- 机制计数：A1 `dirty_throttle_background` 均值约 458/轮（A4 36），background worker 正常刷 Background/Normal/Critical 页（496/130/300 每轮）；H1 探针显示 H2 后 Critical `write_lock` 等待均值 A1 6.53ms ≈ A0 6.83ms、略低于 A4 7.80ms（A4 高值部分来自其全局 dirty throttle 的 `fsync_wait_writeback` 占位；注意分解直方图混合所有任务），`fsync_own_writeback` A1 10.70ms vs A4 11.01ms、A0 9.20ms。剩余 ~1–4ms 差异主要来自调度/设备服务/共享状态噪声，而不是 write_lock 饥饿。
- 结论：H2 是**部分成功但整体失败**：它移除了大部分锁竞争并验证了 v2 的因果方向，但以 73% 后台写入吞吐为代价，且 Critical fsync 仍没有优于 A4/A0。按计划书预注册门与 §2.3（不能用正确性/后台进展换分位、吞吐下降需 ≤10%），H2 不能作为候选机制的收益证明。

## 4. 处理与教训

- 已回退 `page_cache.rs` 的临时 H2 修改（最终代码不含睡眠 handoff）；保留内核构建日志 `raw/wp4/`、trial 原始日志 `raw/exp/h2try-*`、汇总 `results/h2try/` 作为负证据。
- 教训：
  1. 仅把 Background 脏页上限从 D/4=16MiB 收紧并在超限时立即停止后台写者，会让其长期在 16MiB 边界等 worker 清空，后台用户吞吐由落盘速度决定（~3.6MiB/s），相比 dirty-off 基线能用 64MiB 全局预算吸收突发写入（短跑窗口内 13MiB/s）出现巨大瞬时吞吐差。若要公平比较“总吞吐”，必须延长到稳态/同一有效 dirty 预算，或改用进程完成的持久数据量而非用户 write 返回字节；但即便如此，A1 的 Critical p99 仍未优于 A4。
  2. 睡眠/唤醒职责划分：不能用 `suspend_current_and_run_next` 忙让出（wp2btry 退化），需真正的 wait-queue park；但即使正常 park，收益门也要求同时守住吞吐与 A4 基线，H2 不达标。
  3. 继续加调度/tuning 旋钮很可能只是在这两个约束间移动工作点；按计划书应停止扩展功能，按已得证据重定主张与后续最小实验。

## 5. 下一步（按计划书优先级，不再盲调参数）

1. 对“机制收益”按负结果定稿：主创新候选仍需新机制突破（例如去掉/分片 Ext4 全局事务锁，或把 fsync 前台优先与后台回写彻底解耦到无需全局锁的路径）；在未做此前，不宣称跨层分级有收益。
2. 证据收尾（WP3/WP4）：完成相关工作对照表、评估报告、3 张主图更新（已自动生成 `results/charts/*.svg`）、2 分钟演示脚本与 Q&A；把 FIFO 锁公平性、LWW 语义、消融/观测方法作为工程贡献诚实呈现。
3. 若继续研究：先做真正的同 inode fsync 前台优先（H4）或分离 Ext4 事务锁可行性原型（H3）；每次只改一个变量并保持预注册门。
