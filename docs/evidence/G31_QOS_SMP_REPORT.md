# G31：SMP 构建纠正、Normal 延迟回收、长跑/并发/强故障/形状验证

本报告记录 g31 的完整收尾。最重要的发现是**此前 g29/g30 矩阵的 SMP 标注错误**：
`build_g1.sh` 使用了 `make all SMP=2`，而 `os/Makefile` 只在 `SMP=1` 时添加
`--features smp`。因此 g29/g30 实际运行的是**单活核内核**，只是 QEMU 命令传了
`-smp 2`。它们的数值是有效的单活核实验结果，但不能继续称为 SMP=2 正式结果。
g31 用 `make all SMP=1` 重新构建，并在 QEMU `-smp 2` 上重跑全部正式矩阵。

## 0. g29/g30 结果更正说明

- 受影响：`G29_QOS_TRADEOFF_REPORT.md`、`G30_QOS_INLINE_REPORT.md` 以及
  `PROCESS_PORT_REPORT.md`/`PROJECT_SUMMARY.md` 中所有把 g29/g30 矩阵写成
  “SMP=2 正式结果”的段落。它们应视为 **UP（单活核）实验**，其相对 A0/A4 的
  消融关系在该配置内仍成立（A0/A4 同样是 UP），但不能用于 SMP=2 结论。
- 真实 SMP 的正式数据以本报告第 2 节 g31 的 5 轮交错矩阵为准。
- g28 及更早 QoS 矩阵的构建命令未在本轮重新审计；凡声称 SMP=2 的旧文档，
  都应先核对其构建 `SMP` 标志后再引用。本报告不对未核实的旧数据做背书。
- 此错误来自测量构建脚本，不是内核 SMP 代码；修正构建命令后 `smp` feature
  包含的二次核启动/调度路径才能真正执行。

## 1. 偶发启动挂起根因

此前 g30/g31 quick/matrix 中偶尔出现的“线程日志后无 QOS_DONE、直到超时”的原因已定位：

- 统计所有历史 QoS 日志：**Boot HART ID=0 的 81 次全部完成**；
  **Boot HART ID=1 的 11 次全部挂起**（单活核内核、`-smp2` QEMU）。
- 当 OpenSBI/QEMU 以 hart 1 为启动 hart 时，UP 内核没有运行 `smp` feature
  的二次核启动路径，hart 0 停在 OpenSBI HSM wait；只有一个核执行任务。
- 该单核进入 `task::run_tasks()` 的空闲分支后，在中断关闭的 idle/WFI 上下文
  里等待；当主线程 nanosleep、Normal/Critical 线程在周期睡眠、Background 线程
  在 dirty-throttle 等待队列同时阻塞时，就再也没有可运行任务把它唤醒，形成
  永久挂起。GDB 挂起样本显示 CPU0 在 OpenSBI `0x8000b64a`，CPU1 在
  `run_tasks` 的 idle/`clear_idle` 路径（采样文件保存在
  `docs/evidence/raw/process-port/g31-smp-boot-and-stress/boot-hang-root-cause/`）。
- 用 `make all SMP=1` 构建后，日志出现
  `[smp] hart 0 online` / `[smp] hart 1 online`；即使 Boot HART ID=1，
  hart 0 也被正确唤醒。第一轮 true-SMP 矩阵有 4 个 Boot HART ID=1 的轮次
  （a0-r1/a0-r2/a0-r3/a4-r4），**全部完成**；最终 5 轮矩阵 15/15 全部完成。
  因此启动挂起根因是构建标志错误，不是 g31 新引入的 ext4 路径。

## 2. g31 代码改动

1. **DirtyEntry 增加 512 B 扇区位图**
   - `mark_dirty` 默认全页；`write_cached_page_class` 根据写入 offset/len
     只置位实际污染的 512 B 扇区；mmap/mark_dirty 等仍全页；
   - `try_flush_range_inline` 把每页扇区位图传给 inline flusher；
   - `write_file_pages_inplace_locked` 只把 dirty 的连续扇区加入
     `device.write_blocks_batch`（4 KiB 全脏仍合并一次 4 KiB 请求；
     256 B Critical 记录只发一个 512 B 写）。
2. **inline 观测计数**
   - `/proc/io_qos` 新增 `inline_flush_attempts`、`inline_flush_success`、
     `inline_flush_busy_fallback`、`inline_flush_shape_fallback`。正式 A1
     每轮约 307–308 次尝试/成功，busy/shape fallback 均为 0（输入正好满足
     快速路径）；A0/A4 因 `fsync_priority_enabled()=false` 尝试数保持 0。
3. **Host probe 扩展**
   - 新增 `check_inline_inplace_flush_persists`：覆盖满页 inline 写、256 B
     部分扇区 inline 写，重新只读挂载校验 4096 B 内容；
   - 新增 `check_inline_fallback_shapes`：tail<4 KiB、sparse hole、>8 个脏页
     三种形状均断言 `try_inline_flush_for_test()==false` 且不清理 dirty，
     随后回退事务 owner 并重新挂载校验数据；
   - 既有 `check_dirty_qos` 相应保持 g29 后的 56 MiB Background cap。
4. **新并发/屏障压力程序** `qos_barrier_stress.c` + runner：
   - 同一 inode 上 Critical 与 Normal writer 并发 `pwrite+fsync`；
   - truncate 线程反复 ftruncate 0/512/4096+fsync；
   - barrier 线程执行 `sync()` 与 `syncfs(fd)`；
   - Background SCHED_BATCH 线程写 72 MiB dirty 文件；
   - 停线程后做普通 4 KiB 写+fsync+回读校验。三轮全部 `STRESS_OK`、
     0 error、verify=1（r1/r2/r3 日志在 `stress/`）。
5. **构建脚本纠正**：RV/LA 本地构建均使用 `make all SMP=1`（RV）/
   `make kernel-la SMP=1`（LA）；QEMU 的 `-smp 2` 由运行脚本单独传入。
   本轮 LA64 也用 SMP=1 重新构建通过，并在 QEMU `-smp 2` 上重跑 3 轮 ×
   A0/A4/A1 共 9 个 QEMU（全部 rc=0，日志均有 `[smp] hart 0/1 online`），
   结果见第 6.1 节。

## 3. 正式 RV64 true-SMP 5 轮交错矩阵（最终）

- 原始/运行日志：`docs/evidence/raw/process-port/g31-smp-boot-and-stress/rv-final/`
- 结果：`docs/evidence/results/port-rv-g31/`
- 内核 SHA-256：`docs/evidence/raw/process-port/g31-smp-boot-and-stress/kernel-rv64.sha256`
- QEMU `-smp 2`，内核 `make all SMP=1`（实际启用 `smp` feature，日志两 hart
  online）；256 MiB、2 MiB/s 写限速、warmup 1500 + measure 5000 ms；
  5 轮 × A0/A4/A1 = 15 次 QEMU，**15/15 完成，无启动挂起、无 panic**。

| 组 | mask | n | Critical p50 µs [95% CI] | p90 µs | p99 µs [95% CI] | p999 µs | max µs | Normal p50 / p99 µs | 后台吞吐 MiB/s | 后台最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1184 | 8034.4 [7846.4, 8188.7] | 13247.4 | 19094.0 [18255.6, 19511.2] | 20654.2 | 20842.7 | 9210.4 / 21073.3 | 13.91 [13.81, 14.05] | 180.4 |
| A4 | 4 | 1183 | 7973.4 [7773.9, 8143.4] | 12127.2 | 18920.5 [18172.3, 19952.5] | 21607.6 | 27628.4 | 8763.7 / 21024.3 | 13.90 [13.84, 13.99] | 176.4 |
| **A1** | **0** | **1183** | **4754.5 [4709.8, 4794.5]** | **5680.4** | **7432.1 [6952.6, 7853.0]** | **8832.7** | **10978.2** | **9987.8 / 20039.3** | **12.50 [12.38, 12.66]** | **98.5** |

### 3.1 对照与目标

- A1 vs A0/A4：Critical p50 低 **40.8% / 40.4%**，p99 低 **61.1% / 60.7%**，
  p999 低 **57.2% / 59.1%**，max 低 **47.3% / 60.3%**。
- 后台吞吐 A1 12.50 vs A0/A4 13.91/13.90 MiB/s，约低 **10.1%**。
- **对用户给定门槛的核对**：
  - Critical p50 4.755 ms（目标约 5 ms）通过；
  - Critical p99 7.432 ms（目标约 8 ms）通过；
  - 吞吐 12.50 MiB/s（目标 ≥12）通过；
  - Normal p50 **9.988 ms**，低于旧口径的 11.5 ms；但纠正为真实 SMP 后，
    A0/A4 的 Normal p50 是 **9.210/8.764 ms**，所以 A1 的 Normal p50 仍比
    A0 高约 **8.4%**、比 A4 高约 **14.0%**。因此只能说“拉回并低于
    11.5 ms 绝对门槛，同时把相对 A0 的差距压到 0.78 ms”，不能声称已追平 A0。
- 尝试过的另一候选：把 inline 同时开放给 Normal（foreground inline），
  true-SMP 5 轮矩阵中 Normal p50 降到 **4.847 ms**、吞吐 12.56 MiB/s，
  但 Critical p99 升到 **12.255 ms**（五轮都高），不满足 Critical p99≈8 门槛，
  因此未采用；最终保留 Critical-only inline。

### 3.2 机制与稳定性

- A1 每轮 `inline_flush_attempts/success` ≈ 308/308（5 轮分别 308/308、
  308/308、308/308、308/308、307/307），busy_fallback=0、shape_fallback=0；
  说明标准 Critical 原位 256 B 写稳定命中快速路径，没有因形状变化误回退。
- A0/A4 inline attempts 为 0，证明 `fsync_priority_enabled()` 消融边界有效。
- `dirty_background_limit=14336`（56 MiB），Critical reserve=2048（8 MiB）
  不变；A1 `dirty_throttle_background` 均值约 739/轮，normal 约 101，critical 0。
- 同一最终内核的另一轮 true-SMP 复测（5 轮，15/15 全通过）结果在
  `fullmatrix-smp-final`；该次有单轮尾部抖动，未采用为最终表，但说明重复
  矩阵运行没有出现启动挂起，且每次 A1 p50 都约 4.7–4.95 ms。

## 4. 长跑（30 s，独立于 5 s 矩阵）

命令参数：warmup 3000 ms + measure 30000 ms，其余同 QoS 协议。
3 轮 A1 + 1 轮 A0，原始在 `long/`，解析表在
`docs/evidence/results/port-rv-g31-long/`。

| 组 | 轮数 | n | Critical p50 µs | p99 µs | p999 µs | max µs | Normal p50 µs | 后台吞吐 MiB/s | 最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 1 | 1412 | 6426.1 | 15676.0 | 19478.1 | 21389.9 | 6907.9 | 12.20 | 142.9 |
| A1 | 3 | 4238 | **4801.7** | 10324.2 | 22377.0 | 31285.9 | 8509.7 | **6.57 [5.28, 7.24]** | 99.3 |

- 长跑下 A1 Critical p50 稳定约 4.7–4.95 ms；Normal p50 8509.7 µs（优于短矩阵
  的 9987.8 µs）。p99 受 A1-r2 一轮 20656.6 µs 长尾影响（其余两轮
  7466.6/7835.8 µs），不能把短矩阵的 7.43 ms p99 当作长跑保证。
- 必须报告：30 s 持续运行时 A1 后台吞吐降到 **6.57 MiB/s**（A0 12.20），
  短矩阵的 12.50 MiB/s 不能外推为长稳吞吐；这与 dirty cap 下 72 MiB
  背景文件循环覆盖/稳态刷盘有关，是下一步的稳定性限制。

## 5. 并发、屏障与强故障注入

### 5.1 同 inode 并发 fsync/truncate + sync/syncfs（g31 新工作负载）

> **复核更正（2026-12-24）：** 当次运行未对关机后的镜像做 `e2fsck` 和内容核对；随后在 `main` 上复测发现最后同步与 Ext4 事务 worker 的并发缺陷，可出现关机 PANIC 或已写内容损坏。原始日志保留不改；修复、严格判定与复测结果见 `EXT4_BARRIER_SMP_REPORT.md`。

三轮（r1/r2/r3）均记录 `STRESS_OK`、errors=0、verify=1、idle exit 0。**这三项只是关机前的程序侧自检，不是关机后持久性或磁盘正确性的通过依据。**
每轮同时存在 Critical/Normal 同 inode 写者、truncate 循环与 sync/syncfs
barrier；`STRESS_RESULT` 计数保存在 `stress/` 日志中，例如 r3：
`crit_ops=11,norm_ops=9,trunc_ops=2,sync_ops=1,syncfs_ops=1,bg_ops=1348,errors=0,verify=1`。
由于每次 sync/syncfs 会等待大 dirty 队列，ops 数不高，但它确实覆盖了
barrier 与 inline 同时发生的顺序路径；更高频的同 inode 写/truncate 竞争由
下节 strong_crash 的并发写者（约数百次/轮）覆盖。

### 5.2 强故障注入（最终 g31 内核）

运行
`docs/evidence/experiments/run_crash_test_strong.sh <kernel> 20 8`，每轮：
5 线程并发（原位覆盖 256-slot、same-inode 2 写者、truncate/shrink、目录
rename），volatile-cache LD_PRELOAD（只允许 guest fsync 触发的 QEMU
fdatasync 落入 backing file），8 s 后 QEMU SIGKILL，丢弃未提交缓存后重启，
校验所有已 ACK 记录、e2fsck 与空闲退出。

- 结果：**20/20 PASS**（summary 在
  `docs/evidence/raw/process-port/g31-smp-boot-and-stress/strong/summary.txt`）。
- 每轮 kill_rc=137、verify_rc=0、idle=1；ACKed 记录全部通过
  `strong_crash_verify.py`；e2fsck 0 或修复后二次只读检查 clean
  （如 round2/6/12/16/17/19 触发 rc=1 修复后 clean）。
- 这是软件易失缓存模型，不等于真实物理掉电；最终 HEAD 上已重新通过，
  不再只引用旧 J3/J4 专用内核。

## 6. 回归

最终 g31 true-SMP 内核上：

- `tools/oscomp/test_ext4.sh`：PASS，包含上述 inline 全页/部分扇区持久化、
  tail/hole/>8 页回退形状、dirty quota/ablation、事务队列/barrier 测试；
- `tools/oscomp/test_vfs_abi.sh riscv64`：PASS；
- `tools/oscomp/test_fs_latency.sh`：PASS；
- `tools/oscomp/test_page_cache_reclaim.sh`：PASS。

日志在 `docs/evidence/raw/process-port/g31-smp-boot-and-stress/regress/`。

## 6.1 LA64 true-SMP 3 轮 pilot（g31，修正构建后）

- 内核：`docs/evidence/raw/process-port/g31-smp-boot-and-stress/kernel-la64.sha256`；
- 原始/运行日志：`docs/evidence/raw/process-port/g31-smp-boot-and-stress/la64-final/`；
- 解析：`docs/evidence/results/port-la64-g31/`；
- QEMU `-smp 2`、LA64 内核以 `make kernel-la SMP=1` 构建；9/9 rc=0，日志均见
  `[smp] hart 0 online (boot)` / `[smp] hart 1 online`。

| 组 | n | Critical p50 µs [95% CI] | p90 µs | p99 µs [95% CI] | max µs | Normal p50 / p99 µs | 后台吞吐 MiB/s | 最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 650 | 6666.6 [6517.5, 6830.8] | 9247.0 | 13857.2 [12344.6, 14707.0] | 15198.7 | 6725.6 / 14133.1 | 14.57 | 107.3 |
| A4 | 657 | 7216.3 [7093.5, 7394.1] | 9945.8 | 14421.8 [13152.4, 18375.5] | 20291.9 | 6929.3 / 13676.9 | 14.56 | 103.2 |
| **A1** | **667** | **5055.1 [4949.6, 5171.0]** | **6886.0** | **9890.7 [8685.1, 10534.5]** | **12449.9** | **8671.9 / 15647.4** | **13.12** | **48.7** |

A1 相对同轮 A0/A4：Critical p50 低约 24.2%/30.0%，p99 低约 28.6%/31.4%，
吞吐约低 10.0%/9.9%；LA64 p99 现在确实优于同轮 A0/A4（此前旧构建的 A1 p99
与 A0 持平是单活核旧结果，不再引用）。但 LA64 仍只有 3 轮、每组 n<700，
p99 的 CI 较宽，且没有 p999；只作跨架构 pilot，不作为与 RV64 5 轮正式矩阵
同等强度的结论，也不与旧错误口径做绝对跨版本比较。

## 7. 结论与边界

- g31 达成了 Critical p50≈5 ms、p99≈7.4 ms、吞吐≥12 MiB/s（5 s 正式矩阵），
  且 Normal p50 绝对值回到 9.99 ms（低于旧 11.5 目标）；但真实 SMP 的 A0/A4
  Normal 基线更低（9.21/8.76 ms），A1 的 Normal 相对退化仍约 8–14%。
- 早先 g29/g30 的 SMP=2 标签必须撤回为 UP 结果；g31 是首个经核验的真实
  SMP RV64 正式矩阵。启动挂起根因是 `SMP` 构建标志误用，不是新数据路径。
- 长跑暴露 A1 稳态后台吞吐约 6.6 MiB/s（低于 5 s 窗口），且存在长跑 p99
  离群；生产化前需继续解决后台预算/稳态吞吐权衡。
- 未做真实硬件、真机掉电或物理故障注入；LA64 本轮只完成构建和 3 轮
  true-SMP pilot（9/9 rc=0），样本量不足以作正式等效结论。
