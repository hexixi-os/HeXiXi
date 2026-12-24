# 从 rCore-Tutorial-v3 到当前 HeXiXi OS：全部工作总结

日期：2026-12-24 送审更新（初稿为 2026-12-22；§5.7 起保留 g31 真 SMP 与后续纠错）
仓库：`feat/fs-io-class` / `/home/rc/wt/wt-fs-io-class`
当前送审基线：`main @ 680f65ecffc8efc2970c32d0022e46f6bd64dc6b`（2026-12-24 14:41:27 +08:00）
最终矩阵归档提交：`222659cb docs(qos): record full RV64 final/baseline and LA64 QoS matrices`

> 本文按时间线汇总从最初 rCore 教学内核适配、HeXiXi OS 工程化、跨层延迟分级研究，
> 到 Ext4 事务 worker J0–J4、ProcessLifecycle Stage 3–18 移植及最终回归的全部工作。
> 详细阶段报告：
> - 历史周工作总结与早期阶段文档：已从当前文档树精简，可从 Git 历史按文件名取回。
> - [`evaluation_report.md`](evaluation_report.md)
> - [`J0_J1_J2_REPORT.md`](J0_J1_J2_REPORT.md)
> - [`J3_J4_REPORT.md`](J3_J4_REPORT.md)
> - [`PROCESS_PORT_REPORT.md`](PROCESS_PORT_REPORT.md)
> - [`ARCH_REFACTOR_NOTES.md`](ARCH_REFACTOR_NOTES.md)

> **阅读口径（2026-12-24 送审）。** 本文按时间累积，§3–§4 与 §6.3–6.4 保留各阶段当时的 HEAD、
> 负结果与待办；这些是研发历史，不是最终状态。最终送审结论取 §5.7–5.10的g31系列、g33/g34及g36/g37最终进程验证：
> RV64 true-SMP 5 轮正式矩阵、LA64 3 轮 pilot与最终 g31 20/20 强故障注入已完成。
> 最终代码`main@680f65ecffc8efc2970c32d0022e46f6bd64dc6b`合入 Ext4 最终同步与事务单执行者约束；严格并发屏障验证为 RV64 SMP2 **9/9**、LA64 SMP2 **3/3**。LA64 SMP=1 LOCKDEP=1进程fork专项 **4/4全量通过**，无锁序/递归报告；LA64普通SMP2 1/1、RV64 LOCKDEP1/1通过。
> g35止于非锁exec超时只是修复中间态，已由g37关闭，不再作为最终边界；主设计报告、提交说明与核对报告为送审入口。

---

## 1. 一句话总览

把一个 **rCore-Tutorial-v3 教学内核** 逐步推进为能跑官方 oscomp 2025 EXT4 原盘 24 组的
**HeXiXi OS**；完成五层模块化架构、去 BKL/多核锁序、按需 ELF/CoW/页缓存/资源管理重构；
随后开展线程级 I/O 延迟分类与 QoS 的机制研究，得到**可复核的负结果、FIFO 锁公平性正结果
和系统观测/消融方法**；再完成 **Ext4 事务 worker J0–J4** 与 **ProcessLifecycle Stage 3–18
到 `ProcessMemory` 架构的完整移植**，最终双架构进程/内存/probe 回归及当前 HEAD 的 VFS、
网络、Ext4/QoS 代表性回归通过。

---

## 2. 时间线

| 时间 | 阶段 | 主要成果 |
|---|---|---|
| 2026-11-16 ~ 11-23 | 从 rCore 从零适配 oscomp | 7 轮迭代、9 个提交，12 组全部 START/END；惰性 mmap、时钟抢占、信号、stat 快路径、动态内核堆 |
| 11-23 ~ 11-25 | 三分支评判与合并 | 合并 official-disk 与 page-cache 分支，解决 9 个冲突文件；fork trap_cx、openat 修复 |
| 11-25 ~ 12-02 | 上游追踪 + 12 组跑分 + A/B 对照 | 五层 Cargo Workspace、去 BKL、PostSwitch、IPv4/LA64/SMP、按需 ELF/CoW/页缓存；发现并回退无效假设 |
| 12-03 | 官方原盘验证 | 24/24 组完成、12 组满分、0 panic；basic musl/glibc 均 102/102 |
| 12-09 ~ 12-18 | 跨层 I/O 延迟分级研究（QoS） | 线程级 IoClass、LWW owner、配额/预约、消融与观测；FIFO SleepMutex 正结果；完整链路负结果与 H1/H2/H4 归因 |
| 12-18 ~ 12-20 | Ext4 事务 worker J0/J1/J2 | 单 owner 有界队列、锁外块 I/O、fsync barrier、异步有序 FLUSH；30/30 易失缓存测试 |
| 12-20 ~ 12-21 | Ext4 事务 worker J3/J4 | 异步 dirty throttle、批量写/连续分配/多 in-flight；强故障注入 15/15、30/30；正式矩阵与 LA64 验证 |
| 12-18 ~ 12-22 | ProcessLifecycle Stage 3–18 移植 | 到当前 `ProcessMemory` 架构的 fork/shared mm/vfork/exec/ImageStack/auto-reap/credentials/probe 等；双架构 process_fork 全通过 |
| 12-22（当前 HEAD） | 最终硬化与代表性回归 | LA64 trap slot、exec 阻塞 sibling 正常退出 trampoline、单一凭据来源；VFS/网络/Ext4/QoS 代表性回归通过 |

---

## 3. 第一阶段：rCore / HeXiXi 适配与架构重构（11 月中旬–12 月初）

### 3.1 从零适配 oscomp：12 组全通

- 7 轮迭代、9 个提交，约 **+2,549 / −271 行**。
- 解决的关键问题包括：
  - 惰性 mmap、缺页补页、内核栈延迟回收，修复主 TCB 在自身内核栈析构导致的 StorePageFault；
  - 时钟抢占、rlimit、虚拟设备，cyclictest 4/4；
  - stat 快路径（overlay 先查）解决 lmbench 2ms 拖慢；
  - SIGCHLD 用户 handler、kill 语义；
  - 通用信号 handler、mmap PROT、mprotect 真实现；
  - 动态内核堆、overlay 精确 reserve、ENOUGH 注入。
- 结果：本地模拟盘 12 组全部 START/END 并正常关机。

### 3.2 三分支评判与合并

- 三分支：`oscomp-adaptation`（基线）、`feat/official-disk`、`feat/oscomp-ext4-mmap-page-cache`。
- 实测：official-disk 99/102 与基线相当；page-cache 93/102 但 unixbench 约 2×、fork+execve
  3846→1346µs；手工解决 9 个冲突文件合并。
- 合并后额外修复 fork 复制完整 trap_cx、`open_direct` 的 `O_DIRECTORY` 解析，basic 93→99。
- 合并结果后被上游接收；fork+execve 3846→1346µs，写带宽 66→290 MB/s。

### 3.3 上游追踪与五层架构

- 上游依次引入 LoongArch64/SMP/动态 ELF/线程 ABI、IPv4/tmpfs/LTP 修复、五层 VFS、
  移除 BKL/可写 EXT4/外中断等。
- **五层 Cargo Workspace**：

| 层 | Crate | 职责 |
|---|---|---|
| L4 | `os` | 装配入口/启动/oscomp runner |
| L3 | Linux syscall 层 | 系统调用 ABI |
| L2 | mm/task/fs/net/drivers/ipc | 核心子系统 |
| L1 | `hx-arch`、`hx-sync` | HAL、锁/WaitQueue/PerCpu |
| L0 | `hx-abi`、`hx-mm-types`、`hx-driver-core`、`hx-vfs-core` | 纯契约/算法，`#![forbid(unsafe_code)]`，host 测试 |

- 已落地 6 个基座 crate；L0 host 测试 46/46；内核代码约 4.8 万行（当时统计）。

### 3.4 去 BKL 与关键工程机制

- **PostSwitch**：把入队/唤醒/析构延迟到切离旧内核栈之后，解决去 BKL 后的旧栈 UAF。
- **八级全局锁序**：进程树/PID → VFS → 地址空间 → PageCache → 文件/信号/凭据 →
  Pipe/Socket → WaitQueue/调度 → 叶子锁。
- **按需资源观**：ELF 按需页缓存加载、CoW 只复制驻留页、共享零页、两阶段无锁 I/O 缺页、
  VMA O(logV+K)、按叶页表回收/TLB batch。
- **阻塞观**：I/O 对象统一 `Pollable`/`WakeCallback`，接 epoll/ppoll；双核 Pipe 调度派发
  历史记录 207,792→43 次。
- 历史上记录的性能数字（如 ELF 643×、fork 12.5×、页缓存 −67.9%）在后续评估中都被要求
  复核口径；不能把旧数字直接当作当前 HEAD 已证。当前 QoS 报告里已做部分重采说明。

### 3.5 官方 2025 原盘 24 组验证（12-03）

- 下载官方 `sdcard-rv.img`，使用官方参数 `oscomp.legacy=1`。
- 结果：**24/24 组完成、12 组满分、0 panic、正常关机**。
  - musl 满分 7 组：basic 102/102、lua 9/9、busybox 55/55、libctest 217/217、
    cyclictest 4/4、iperf 6/6、netperf 5/5。
  - glibc 满分 5 组：basic 102/102、lua 9/9、busybox 55/55、cyclictest 4/4、iperf 6/6。
  - 其余：ltp-musl TPASS 3912、ltp-glibc TPASS 3564；unixbench/iozone/libcbench 通过；
    glibc libctest 176/217；netperf-glibc 0/5（缺动态重定位支持）。
- 重要自我纠错：最初误报 basic not found 是内核问题，实际是漏传 `oscomp.legacy=1`；
  为此做过的 `open_executable_path` 改动已回退并证明完全多余。
- 早期遗留：SMP=2 libcbench pthread 卡死；glibc netperf/libctest 失败；LA64 当时未验证。

---

## 4. 第二阶段：跨层 I/O 延迟分级 / QoS 研究（12-09 ~ 12-18）

### 4.1 机制实现

- **线程级 IoClass**：Critical/Normal/Background 由调度属性进入块设备队列、脏页配额/
  回写与 fsync 预约。
- **LWW 脏页 owner**：按最近写者 class 记录每页 owner，清脏/截断清除；三档配额不变量。
- **WP1 改造成果**：`a630a571` LWW owner、逐层消融 mask、等待分解和机制计数；
  `/proc/fs_latency` 9+3 类直方图、`/proc/io_qos` 等可观测接口。
- **FIFO SleepMutex**（`25da1ad7`）：修复 try-acquire+wake_one 的 barging，使 Ext4 全局
  `write_lock` 按 ticket FIFO 交接；修复后同协议 A1 Critical fsync p50 103.15→18.81ms
  （−81.8%）、p99 951.99→64.02ms（−93.3%），是明确的工程/公平性正结果。
- 观测/消融方法：`qos_ablation` 三位 mask、可关闭延迟采样、逐层等待分解；H1 增加
  `ext4_write_lock` 分 class 等待直方图。

### 4.2 正式结果与负结论

- 最终 FIFO 内核 RV64 SMP2、72MiB background、2MiB/s 写限速、每组 10 轮：

| 组 | Critical fsync p50 | p99 | p999 | 后台吞吐 MiB/s | 后台最长无进展 |
|---|---:|---:|---:|---:|---:|
| A0 全关 | 9.41 ms | 22.53 ms | 113.06 ms | 13.27 | 352 ms |
| A4 去 dirty | 10.43 ms | 24.01 ms | 37.19 ms | 13.28 | 355 ms |
| A1 完整 | 15.42 ms | 63.72 ms | 200.03 ms | 8.80 | 3008 ms |

- 完整跨层链路相对最强局部基线仍为负：A1 p50/p99 显著差于 A0/A4，后台吞吐下降约 33.7%。
- **H1 归因**：A1 Critical `write_lock` 等待均值 10.96ms > A4 7.01ms > A0 4.96ms；
  块软件排队仅 35–38µs；`dirty_throttle` 次数 A1 21868 vs A4 206/A0 376。v2 模型预测通过。
- **H2 睡眠 handoff**：A1 p99 25.37ms、后台吞吐 3.57MiB/s，未过预注册门槛，代码已回退。
- **H4 同 inode fsync 前台优先**：full msync p99 1833.75ms 远差于 priooff 176.28ms；
  tail 恶化，作为负结果保留在独立消融 bit3。
- **A5 ioprio**：内核未实现 ioprio_set/get，QEMU ENOSYS，未做对照，不能宣称优。
- **LA64 QoS 3 轮 pilot**：方向与 RV64 一致负结果（A1 p50 16.76ms 差于 A0 9.20ms）。
- **观测开销**：采样开/关小样本 p50 +9.1%、p99 +2.0%、吞吐 −6.5%，不称“低开销”。
- **模式/结论定位**：主要创新从“跨层延迟分级收益”修正为**条件性/负机制研究 + 工程贡献
  （FIFO 锁公平性、LWW 语义、可观测与消融方法）**；不能声称 A1 已降低尾延迟。

> **阶段边界（12-22 更新）**：以上负结论是 **J0–J4 事务 worker 重构之前**的 QoS 专项内核结果，保留为研究演进与失败证据。最终集成快照 `17731704` 已重新跑完整 RV64/LA64 消融矩阵，尾延迟方向发生变化，必须与本节分开阅读，见 §5.7。

### 4.3 持久性发现与后续演化

- WP2B 用 LD_PRELOAD 易失写缓存故障注入发现既有 fsync/FLUSH 顺序缺陷：
  wp3 2/16 FAIL、基线 1/8 FAIL；尝试的 v2–v11 FLUSH/锁拆分修复均因回归或严重停顿被回退
  （详见 `ARCH_REFACTOR_NOTES.md`）。
- 这一缺陷随后成为 **Ext4 事务 worker J0–J4** 的起点：J0/J1/J2 的事务 worker、锁外 I/O、
  有序异步 FLUSH，以及 J3/J4 对写回/截断/元数据竞态的修复，最终在较早 J3/J4 内核上通过
  30 轮易失测试和 15 轮更强故障注入（见第 5 节）。

### 4.4 QoS 证据与文档

- `WP0_baseline.md`、`WP2_fifo_mutex.md`、`WP2_H2_sleep_handoff.md`、`WP2B_durability.md`、
  `WP2B_powerloss_sim.md`、`A5_ioprio_scope.md`、`H4_same_inode.md`、
  `WP3_la64_pressure.md`、`mechanism_model_v2.md`、`evaluation_report.md`、
  `WP3_engineering_contributions.md`、`evidence_ledger.md`、`mechanism_invariants.md`、
  `related_work.md`、`demo_2min.md`。
- 原始日志：`docs/evidence/raw/{baseline-6cc0d88d,wp1,wp2,wp2b,wp3,wp4,wp5,wp6,exp}`；
  结果：`docs/evidence/results/`（matrix_summary、h1、h2try、stats0、la64、charts 等）。

---

## 5. 第三阶段：Ext4 事务 worker J0–J4（12-18 ~ 12-21）

### 5.1 J0：单 owner 事务 worker + 有界队列

- 新增 `os/src/fs/ext4/txn.rs`：`Ext4Job`/`JobKind`/`JobResult`/`TxnQueue`（队列容量 64）。
- 单 worker 由 `spawn_kernel_worker` 启动；全量写入口迁为 job：`WriteRange`、`Truncate`、
  `UpdateMeta`、`Fallocate`、`Create`、`CreateSymlink`、`Link`、`Unlink`、`Rename`、
  `ReclaimInode`。
- 队列按 Critical→Normal→Background，带背景防饥饿上限；worker 内用 `txn_job_active`
  识别，避免嵌套自锁；启动无 TCB 时协作 `run_one()` 排空。

### 5.2 J1：锁外块 I/O

- 删除 write.rs 全部 10 处 `lock_write()` 临界区；worker 成为唯一 Ext4 变更执行者。
- 修复 `Ext4Inode::write_at` 先发布 `live_size`/inode size 再标脏，解决易失缓存测试暴露的
  页写满边界丢记录竞态。

### 5.3 J2：fsync barrier + 异步有序 FLUSH

- `sync_data/sync_range/sync_all_inodes` 走 `sync_device_barrier`；同 inode 无旧 job 用快路径
  FLUSH，有旧 job 入队 Barrier。
- 本地 fork `virtio-drivers` 增加 `flush_blocks_nb`/`complete_flush_blocks`；按请求顺序号保证
  FLUSH 覆盖更早写，后续写等待 FLUSH。
- 修复后 30 轮易失写缓存测试 30/30；host Ext4 测试（lru/adaptive/none）PASS。

### 5.4 J3：异步 dirty throttle

- `InodePageCache` 增加 `CacheTxnOps` 抽象；Ext4 `Ext4CacheOps` 将 flush/evict/truncate
  提交 job，调用者不持 reservation、不做同步块 I/O。
- dirty throttle 只检查阈值→唤醒后台 worker→等待阈值回落；dirty 配额严格有界。
- 修复 truncate 的 live_size/inode size 发布竞态；`link_count==0` 写非零 i_dtime，重用清零。

### 5.5 J4：批写/连续分配/多 in-flight

- Ext4 `write_file_pages_batch_locked` 最多 8 页共享一次 inode 加载与写回。
- 后台 eviction 4 页批量 job；新增 `alloc_blocks_contiguous_locked` 连续分配、一次 bitmap/
  group descriptor/superblock 更新、跳过新块同步清零。
- `BlockDevice::write_blocks_batch`；VirtIOBlock 多请求同时入 virtqueue 再逐个等待，保持
  class/顺序号/FLUSH 语义。

### 5.6 J0–J4 验证

- Host：`test_ext4.sh`（lru/adaptive/none）PASS；LOCKDEP PASS；`hx-sched` 9+4、
  `hx-sync` 13 PASS；`test_exec_files_host.sh` 4/4 PASS（恢复 ExecFiles 规划 API）。
- RV64 易失写缓存：**30/30 PASS**；更强故障注入（覆盖/并发/截断/重命名元数据）：
  **15/15 PASS**，e2fsck 后 clean。
- RV64 正式性能矩阵（J3/J4 最终内核、SMP2、256MiB、2MiB/s、5 轮/组）：

| 组 | Critical p50 µs | p99 µs | max µs | 后台吞吐 MiB/s | 后台最长间隔 ms |
|---|---:|---:|---:|---:|---:|
| A0 (mask7) | 11084.7 | 23816.2 | 34120.3 | 14.24 | 113.7 |
| A4 (mask4) | 11079.8 | 23908.6 | 25701.8 | 14.27 | 123.0 |
| A1 (mask0) | 11117.1 | 17607.0 | 20562.0 | 4.82 | 68.7 |

- A1 p99 对比同时间基线 A1 **17.61ms vs 49.93ms（−64.7%）**；严格 dirty cap 的吞吐权衡
  4.82 vs A0/A4 14.2 MiB/s 为有意结果，报告如实记录。
- 机制计数：最终 A0/A4/A1 四类 reservation 计数（foreground_immediate/foreground_waits/
  background_taken/background_yields）全部为 0；基线 A1 为 2322/18/3051/1393。
- LA64：构建成功，Ext4 压力 PASS，C 工具链补齐，`fs_latency`、`page_cache_reclaim`、
  `vfs_abi`、`persistent_fs` PASS。
- 详细内容/日志：`docs/evidence/J0_J1_J2_REPORT.md`、`J3_J4_REPORT.md`，
  `docs/evidence/raw/j2/`、`j3/`、`j3-strong/`、`results/j2final/`、`j3final/`。

---

### 5.7 最终集成快照的 RV64 与 LA64 全矩阵复跑（2026-12-22）

- 代码快照仍为 `17731704`；本轮仅重新测量与归档，不改内核功能。结果、逐轮 CSV/JSON、原始 QEMU 日志在
  `docs/evidence/results/port-rv-final/`、`port-rv-base/`、`port-la64-final/` 与
  `docs/evidence/raw/process-port/g28-full-matrix/`，提交 `222659cb`。摘要：
  `docs/evidence/PROCESS_PORT_REPORT.md` 的 “Full QoS matrices rerun (current HEAD)”。
- RV64：当前最终内核与旧 `wp3` 基线交错；5 轮/组，SMP=2、256 MiB、2 MiB/s。正式最终矩阵每轮均 OK。
  导出一轮 `port-rv-final-a1-r1` 曾触发 110 s 瞬态超时；保留失败日志后以 180 s 重跑成功，解析采用成功轮。

当前最终快照的 RV64 结果（每组 5 轮合并原始样本；p50/p99 单位 ms）：

| 组 | mask | n | p50 [95% CI] | p99 [95% CI] | p999 | max | 后台 MiB/s | 后台最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1167 | 12.449 [12.053, 12.799] | 24.229 [23.603, 24.984] | 26.054 | 27.053 | 13.84 | 171.8 |
| A4 | 4 | 1158 | 12.245 [11.960, 12.491] | 25.230 [24.070, 26.129] | 34.918 | 35.210 | 13.83 | 214.4 |
| A1 | 0 | 1186 | **11.487 [11.222, 11.681]** | **17.983 [17.650, 18.562]** | **20.403** | **21.168** | **4.61** | **87.5** |

- **最终快照上的新结论**：相对同内核 A0/A4，A1 的 p50 分别低约 7.7%/6.2%，p99 分别低约
  25.8%/28.7%，p999 也更低；p50/p99 的 bootstrap 95% 区间不重叠。尾延迟目标在最终集成实现上出现了
  **有条件的正向结果**，不再是 J0–J4 前“A1 三项都差于基线”的形态。
- **代价同样明确**：A1 后台吞吐 4.61 MiB/s，相对 A0/A4 的 13.84/13.83 低约 66.7%；
  A1 的 `dirty_throttle_background` 均值约 448/轮，A0/A4 为 0。A1 回写页以 Background 限额内的
  1886/130/301（B/N/C）为主。结论应表述为“尾延迟改善与配额/吞吐代价并存”，不能写成免费加速或综合净收益。
- **相对旧基线 A1**：旧 `wp3` A1 p50/p99 为 11.600/51.691 ms（n=1010，p99 区间约
  [48.263, 52.271] ms，且有 1055 ms 的 p999 与 1.578 s 最大离群），当前 A1 为 11.487/17.983 ms，
  即 p50 基本持平（约 $-1.0\%$）、p99 约 $-65.2\%$；当前吞吐 4.61 对旧基线 9.18 MiB/s（旧基线各轮
  5.14–13.06 波动且部分轮越过配额，不能把它当作配额语义相同的吞吐目标）。
- **LA64 pilot**：当前最终内核 3 轮/组、SMP=2、256 MiB，全部 rc=0。A0/A4/A1 的 n=218/313/326，
  p50=10.896/13.561/**5.941** ms，p99=24.617/30.502/**8.434** ms，后台吞吐
  14.57/14.51/**4.96** MiB/s。方向与 RV64 一致（A1 尾延迟较低、吞吐约低 66%），但只有 3 轮、
  每组 n<1000，不报 p999，也没有同时间 LA64 基线 A/B，故只作跨架构 pilot 支持，不作正式等效结论。
- 证据边界：本轮完成了最终快照的 **性能/消融矩阵**；最终快照上的 30/30、15/15 强故障注入仍未重跑，
  它们仍绑定较早 J3/J4 专用内核。也不能仅凭 A1 与 A0/A4 的相关差异声称全部改善只来自某一层；
  消融提供了方向性证据，H1/H2/H4 是旧 QoS 内核上的独立机制证据。


> **更正（g31，2026-12-23）**：§5.8/§5.9 中标注 SMP=2 的 g29/g30 矩阵实际用 `make all SMP=2` 构建，而 `os/Makefile` 只在 `SMP=1` 时启用 `smp` feature；它们是有效的单活核（UP）结果，SMP=2 标签撤回。g31 已用 `make all SMP=1` 重新构建并重跑真实 SMP 矩阵，详见 §5.10 与 `docs/evidence/G31_QOS_SMP_REPORT.md`。

### 5.8 G29：QoS 吞吐代价回收与 fsync 写放大优化（2026-12-23）

g28 的 A1 虽比 A0/A4 尾延迟低，但后台吞吐只有 4.61 MiB/s（−66.7%），代价过大。
g29 做了三项修改：Background dirty cap 由总预算的 1/4（16 MiB）提高到完整
non-Critical 预算 56 MiB，仍保留 8 MiB Critical 保留区；Ext4 `EvictPages`
作业由 4 页缩短为 2 页以降低 Critical flush 的队首阻塞；原位覆盖且 inode
元数据未变时省略 inode 表扇区读改写。另新增 `ext4_flush_job_wait` 等待分解。

- 正式 RV64 矩阵：5 轮 × A0/A4/A1 = 15 次 QEMU，全部 rc=0、无超时、无 panic，
  结果在 `docs/evidence/results/port-rv-g29/`，原始日志和回归在
  `docs/evidence/raw/process-port/g29-qos-tradeoff/`，详情见
  `docs/evidence/G29_QOS_TRADEOFF_REPORT.md`。

| 组 | mask | n | Critical p50 µs [95% CI] | p99 µs [95% CI] | p999 µs | max µs | 后台 MiB/s | 最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1171 | 9370.2 [9137.6, 9595.9] | 20318.2 [19582.6, 21880.2] | 25019.4 | 31433.1 | 13.51 | 221.2 |
| A4 | 4 | 1177 | 9019.5 [8803.7, 9295.9] | 20767.2 [19835.2, 22659.6] | 30448.5 | 32567.1 | 13.52 | 233.6 |
| A1 | 0 | 1186 | **8510.7 [8225.0, 8724.3]** | **14860.5 [13714.7, 16232.3]** | **19229.3** | **19506.1** | **12.12** | **126.8** |

- 相对同内核 A0/A4，A1 的 p50 低 9.2%/5.6%、p99 低 26.9%/28.4%；
  后台吞吐只低 **10.3%/10.4%**（g28 为 −66.7%）。相对 g28 A1 自身，
  p50 从 11.487 降到 **8.511 ms（−25.9%）**，p99 从 17.983 降到
  **14.861 ms（−17.4%）**，吞吐从 4.61 回升到 **12.12 MiB/s（+162.9%）**。
  g28 旧数据仍归档于 `docs/evidence/results/port-rv-final/` 与
  `docs/evidence/raw/process-port/g28-full-matrix/`，不删除。
- 同期 A0/A4 的 p50 也下降到 9.370/9.020 ms，说明 inode 写放大优化对三组都有效；
  g29 的改进是绝对延迟与吞吐代价的改善，不等于全部差异只由 QoS 子层产生。
- 机制与分解：A1 `dirty_background_limit=14336` 页（56 MiB），Critical reserve
  2048 页不变；dirty throttle B/N/C 均值 563/105/0，reservation 计数仍全为 0。
  `fsync_own_writeback` 均值由 g28 的 4.88 ms 降到 3.05 ms（A0/A4 同降到
  3.22/3.27 ms）；G29 A1 `fsync` 均值 11.13 ms 中，`ext4_flush_job_wait`
  8.53 ms（含 own writeback 3.05 ms）、`fsync_device_flush` 2.59 ms。
  仍然存在约 5.5 ms 的 Ext4 单 owner 队列/作业切换等待，是下一步目标。
- RV64 回归：VFS ABI、fs_latency、page_cache_reclaim、host ext4_probe 全通过。
- LA64 同代码 3 轮 pilot：9/9 rc=0；A1 p50/p99=5.754/12.314 ms，吞吐 12.57 MiB/s，
  相对同轮 A0/A4 p99 更低、吞吐只低约 11%；但该 pilot n<301、p99 CI 很宽，
  且 p99 高于旧 LA64 快照的 8.43 ms，不能宣称 LA64 绝对 p99 改进。结果在
  `docs/evidence/results/port-la64-g29/` 和
  `docs/evidence/raw/process-port/g29-qos-tradeoff/la64-final/`。

### 5.9 G30：Critical fsync inline 原位数据快速路径（2026-12-23）

g29 的等待分解显示剩余主耗时是 Ext4 单 owner 队列等待。g30 在
`fsync_priority_enabled()` 的完整 QoS 层中，对 Critical metadata-stable 原位
覆盖增加有边界的快速路径：只接受最多 8 个 full-block、already-mapped、
inside-size 的 dirty 页，先在提交任务内完成全部预检，再直接写数据块，不入
Ext4 worker 队列；不满足条件则在写任何字节前回退原 `FlushRange` 作业。
`TxnQueue::inline_active` 在快速路径期间暂停 worker 选择新作业和 fast
barrier，保证 FLUSH/barrier 顺序。另增加只写 bitmap 变更扇区的
`write_block_changes`，并修复 contiguous-hole 批量路径未发布满页 EOF 的 bug。

- 正式 RV64 矩阵：5 轮 × A0/A4/A1 = 15 个有效 QEMU 轮次。A1 全部一次通过；
  A4-r2 首次在 boot 后线程创建前偶发挂起，保留超时日志并以 240 s 重跑成功。
- 结果在 `docs/evidence/results/port-rv-g30/`，原始日志/回归在
  `docs/evidence/raw/process-port/g30-qos-inline-priority/`，详情
  `docs/evidence/G30_QOS_INLINE_REPORT.md`。

| 组 | mask | n | Critical p50 µs [95% CI] | p99 µs [95% CI] | p999 µs | max µs | Normal p50 µs | 后台 MiB/s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1168 | 9786.8 [9518.9, 10026.6] | 21928.8 [20127.8, 22974.2] | 24292.9 | 24858.1 | 11486.0 | 13.49 |
| A4 | 4 | 1176 | 9312.7 [9115.6, 9548.5] | 21223.1 [20821.2, 22261.5] | 24437.0 | 32011.6 | 11341.5 | 13.49 |
| A1 | 0 | 1184 | **5051.5 [5016.7, 5090.5]** | **7728.2 [7265.3, 8986.3]** | **12272.1** | **14058.4** | 12865.8 | **12.14** |

- 相对同内核 A0/A4：A1 p50 低 **48.4%/45.8%**、p99 低 **64.8%/63.6%**、
  p999 低 **49.5%/49.8%**，后台吞吐仅低 **10.0%/10.0%**（13.49→12.14 MiB/s）。
- 相对 g29 A1：p50 8510.7→**5051.5 µs（−40.6%）**，p99
  14860.5→**7728.2 µs（−48.0%）**，p999 −36.2%，吞吐 12.12→12.14 基本
  持平。g30 A1 `fsync` 均值从 11.13 降到 8.20 ms，
  `ext4_flush_job_wait` 均值从 8.53 降到 5.07 ms；`fsync_device_flush` 均值
  2.59→3.12 ms，剩余成本转到设备 FLUSH 等待之前已入队的后台写。
- **代价**：A1 Normal fsync p50 g30 为 **12865.8 µs**，
  g29 为 10470.9 µs（+22.9%），高于 A0/A4 的 11486.0/11341.5 µs；Normal p99
  19.16 ms 仍低于 A0/A4 的 24.74/23.43 ms。inline Critical 期间暂停 worker
  选择新作业会拖慢部分 Normal 作业；g30 明确是以 Normal 中位延迟为代价的
  Critical 优先配置，不是所有类别同时受益。
- RV64 回归：VFS ABI、fs_latency、page_cache_reclaim、host ext4_probe
  （含新增 inline 4096-byte 重挂载持久化与 EOF bug 回归）全部通过。
- LA64 同代码 3 轮 pilot（9/9 rc=0）：A1 p50/p99 4554.0/16534.8 µs，
  吞吐 12.92 MiB/s，对同轮 A0 7911.8/16610.8 µs@14.50、A4
  11173.3/37754.9 µs@14.42：p50 与吞吐方向一致，但 p99 与 A0 基本持平且
  有一轮离群，n<400，不宣称 LA64 p99 显著改善。


### 5.10 G31：真实 SMP 正式矩阵、长跑/并发/强故障验证（2026-12-23）

真实 SMP 构建纠正：`os/Makefile` 仅 `SMP=1` 添加 `--features smp`，此前 g29/g30
的 `make all SMP=2` 结果是单活核（UP）而非 SMP=2，旧标签撤回。偶发启动挂起根因
是 OpenSBI `Boot HART ID=1` 时 UP 内核只有 boot hart 运行，所有任务同时阻塞后
单核 idle 无法唤醒；正确启用 `smp` feature 后，即使 boot hart=1，hart0 也
online，最终矩阵 15/15 全部完成无挂起。

g31 改动：页缓存 `DirtyEntry` 增加 512 B 扇区位图，Critical inline 只写 dirty
扇区；`/proc/io_qos` 增加 inline attempt/success/busy/shape 计数；host probe
增加满页/256 B 部分扇区 inline 持久化、tail/hole/>8 页回退形状；新增同 inode
并发 fsync/truncate + `sync()/syncfs()` barrier 压力程序。

最终 RV64 true-SMP 5 轮交错矩阵（15/15 QEMU 完成）：

| 组 | mask | n | Critical p50 µs | Critical p99 µs | p999 µs | Normal p50 µs | 后台 MiB/s |
|---|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1184 | 8034.4 | 19094.0 | 20654.2 | 9210.4 | 13.91 |
| A4 | 4 | 1183 | 7973.4 | 18920.5 | 21607.6 | 8763.7 | 13.90 |
| A1 | 0 | 1183 | **4754.5** | **7432.1** | **8832.7** | **9987.8** | **12.50** |

- A1 vs A0/A4：Critical p50 −40.8%/−40.4%、p99 −61.1%/−60.7%、吞吐 −10.1%。
  按给定绝对门槛：Critical p50≈5 ms、p99≈8 ms、吞吐≥12、Normal p50≤11.5 ms
  均达到；但真实 SMP 的 A0/A4 Normal p50 为 9.21/8.76 ms，A1 Normal 仍高
  8.4%/14.0%。尝试 Normal 也 inline 可将 Normal p50 降到 4.85 ms，却使
  Critical p99 升到 12.26 ms，因不满足 Critical 门槛而拒绝。
- 标准 A1 每轮 inline attempts/success 307–308，busy/shape fallback=0；
  A0/A4 attempts=0。host probe 证明 tail/hole/>8 页在写前返回 false 并由
  worker 回退持久化；256 B 部分扇区写正确只落脏扇区。
- **长跑**（30 s，3×A1+1×A0）：A1 Critical p50 4801.7 µs、p99 10324.2 µs
  （一轮离群 20656.6）、Normal p50 8509.7 µs；但 A1 后台稳态吞吐仅
  **6.57 MiB/s**（A0 12.20），短矩阵 12.50 不可外推为长稳态保证。
- **强故障注入**：最终 g31 内核 20/20 PASS（易失写缓存 + 同 inode 并发
  writer/truncate/rename + 8 s SIGKILL + 重启 ACK 校验 + e2fsck clean）。
  同 inode/barrier 压力三轮记录 `STRESS_OK`、errors=0、verify=1；该结果仅覆盖关机前程序自检，不能作为最终正确性通过依据，见 `EXT4_BARRIER_SMP_REPORT.md`。
- 回归：host ext4_probe、VFS ABI、fs_latency、page_cache_reclaim 全通过。
  结果 `docs/evidence/results/port-rv-g31/`、`docs/evidence/results/port-rv-g31-long/`，
  原始 `docs/evidence/raw/process-port/g31-smp-boot-and-stress/`，详情
  `docs/evidence/G31_QOS_SMP_REPORT.md`。LA64 也用 `SMP=1` 重新构建并在真 SMP
  QEMU 上完成 3 轮 pilot（9/9 rc=0，双 hart online）：A1 Critical
  p50/p99=5055.1/9890.7 µs、Normal p50 8671.9 µs、吞吐 13.12 MiB/s；
  A0 6666.6/13857.2 µs@14.57、A4 7216.3/14421.8 µs@14.56；A1 p50 低
  24.2%/30.0%、p99 低 28.6%/31.4%、吞吐约低 10%。结果在
  `docs/evidence/results/port-la64-g31/` 与
  `docs/evidence/raw/process-port/g31-smp-boot-and-stress/la64-final/`；
  仍为 3 轮 n<700 pilot，不作正式等效/旧错误口径绝对比较。
---

## 6. 第四阶段：ProcessLifecycle Stage 3–18 → ProcessMemory 移植

> 原 `feat/process-lifecycle`（旧 `Mm`/旧地址空间接口）已实现 Stage 1–18 并测试通过；
> `6cc0d88d` 合并后当前 `feat/fs-io-class` 的 `ProcessMemory` 重构使这些内核模块未接线。
> 本阶段把 Stage 3–18 重新移植到当前 `ProcessMemory` 架构。Stage 1–18 文档在
> `docs/PROCESS_*.md`，移植计划 `docs/PROCESS_LIFECYCLE_PORT_PLAN.md`、`MERGE_PROCESS_LIFECYCLE_20261218.md`。

### 6.1 主要功能落地

- **Stage 3 caller-context fork**：从调用线程复制 trap/FPU/TLS/signal mask/alt stack/
  affinity/sched/files/fs；非 leader / 有 sibling 的 caller 可 fork；CoW-safe parent TID
  copyout。
- **Stage 4 Arc shared mm**：`ProcessControlBlock.memory_set` 改 Arc；跨组 CLONE_VM 支持；
  共享子进程退出不回收父地址空间；exec 重新绑定本 PCB 的地址空间 Arc，不原地修改共享
  MemorySet；shared shm 仅在独占时 detach。
- **Stage 5 vfork**：per-clone `VforkCompletion`、register-before-child-publish、完成与
  wake permit 协调、termination-only 取消；raw/clone3 vfork + sibling 场景通过。
- **Stage 6A/B/C exec handoff**：
  - 坏 ELF 可逆准备、错误顺序修复；
  - 存活 sibling 收敛：`exec_terminate` 安全点、trap_return/park 检查；
  - 阻塞 sibling 改走 kernel retire trampoline，自行执行正常退出清理与 PostSwitch recycle，
    不再跨 CPU 直接丢弃 TCB；
  - caller leader slot 提升、旧 TID 释放、TID0 防重复释放；
  - convergence races、exec detach、shared files、one winner 全部通过。
- **Stage 6 ImageStack**：`VmaBacking::ImageStack` + `prepare_image_stack`，保留完整栈 VMA、
  预缺页顶部工作集，load/mremap/replace guard。
- **Stage 10 auto-reap/过继**：SIGCHLD `SIG_IGN` / `SA_NOCLDWAIT` 自动回收、不发布 wait
  事件、init 过继、已保留僵尸在过继时按 init 策略处理、reaped PID 过滤、并发 waiter claim。
- **Stage 11/12 clone exit**：legacy clone exit signal、flags 校验、exec reset SIGCHLD 并
  wake parent。
- **Stage 14 probe**：`process_probe` feature、Task probe 身份、syscall 1099、5 个 failpoint
  （STACK/CONTEXT/PUBLISH/PAIR/INSTALL）、fail/install/cancel/wait/spawn/exit/exec trace。
- **Stage 15 credentials**：per-task `Credentials` 单一来源；删除 legacy uid/gid/caps/
  groups/keepcaps/no_new_privs 字段及 leader 字段同步；权限检查迁移到 current_credentials()
  或 leader_cred；procfs `/proc/self` 与 `/proc/thread-self` 按 leader/task 快照显示。
- **Stage 16–18 / 其他**：FP/FPU、FD、spawn 等由原测试与完整 `process_fork_abi` 覆盖通过；
  `ExecFiles` 规划 API、FileBinding installed/draft、detach_into 等恢复；host exec files 4/4。
- **LA64 专属**：
  - `TaskUserRes.trap_slot` 与进程内 TID 解耦；
  - 共享 mm 任务使用独立 trap slot；共享 slot 可回收池，release 时归还；
  - exec launch-TID trap 页不进入共享 slot 池；
  - 缺失 trap slot 页懒创建，解决私有 fork/共享 exec 过渡；
  - `ptr::addr_of!` + `ptr::replace` 通过 LA64 Rust 1.98 lint。

### 6.2 关键提交（Stage 3–18 移植与硬化）

`e8bd096f` ImageStack；`2d2cbdd9` clone exit；`7ffb7079` caller fork；`ca6b4356` shared mm；
`7064d87c` shared mm exit；`13041e26` exec prep；`90986252` exec convergence/detach；
`7cdbeb0f` vfork；`bf316a5e` credentials；`3c204474` legacy permission compatibility；
`61881e46` Stage10 auto-reap；`8c67c72f` Stage14 probe；`d12ab3e6`/`91be097e`/`fbfcf9ba`
exec sibling 退休；`94450666`/`fdb6f210`/`a1162101` LA64 trap；`074df17b` slot recycle；
`779647c6` retire trampoline；`e4f788e2` 移除 legacy credential mirror；
`8bcf96e2`/`5b883c75` 最终日志；`17731704` 当前 HEAD 代表性回归。

### 6.3 阶段快照17731704的进程/内存验证（历史；随后由g31系列补强）

当时阶段 HEAD `17731704`（后续已由 g31 真 SMP/20-20 证据超越）；该阶段内核与哈希：

| 内核 | 路径 | sha256 |
|---|---|---|
| RV64 默认 | `/home/rc/wt/qos-eval/port/kernel-g1` | `d9b68399d0f64d4774b260ddf7821a46871936f9fbd44ab85638c471263d5ec8` |
| RV64 PROCESS_PROBE=1 | `/home/rc/wt/qos-eval/port/kernel-probe` | `f7c971feaacca5583f02932ee97a1ab81507016e0e3c3976e17896b95c37ed5a` |
| LA64 默认 | `/home/rc/wt/qos-eval/port/kernel-la` | `64be28819727d0f90a42ac10f9a1dfeea36ddad7887bf9a3153f5af976990e23` |
| LA64 PROCESS_PROBE=1 | `/home/rc/wt/qos-eval/port/kernel-probe-la` | `ac07143d3320c2fffe0591da658159fa935b2f7b4b7ea505c610fe467da95578` |

全部 PASS：

- RV64 + LA64 `process_fork_abi`（所有 marker）
- RV64 + LA64 `PROCESS_PROBE=1 process_probe`
- RV64 + LA64 `fork_cow`
- RV64 + LA64 `mmap_vma`

最近日志：`docs/evidence/raw/process-port/g24-final/`、`g25-credentials-single/`、`g26-final-green/`。

### 6.4 阶段快照的代表性跨子系统回归（g33/g34已在后续补齐LA64）

为确认后期凭据/进程改动未破坏其他子系统，当时快照重跑如下；后续 g33 网络 SMP2、g34 LA64 fs_latency/reclaim 的最终结果见 §5.10/6.4后段与各专项报告：

- **VFS ABI**：RV64 PASS、LA64 PASS
- **Network ABI**：RV64 SMP2 10/10 PASS（含 10/10 VirtIO 宿主 TCP echo）、
  LA64 SMP2 10/10 PASS（loopback ABI；宿主 LA QEMU 无 user-net 后端，不做宿主 echo）；
  双架构 SMP2+LOCKDEP 各 3/3 PASS；日志 `docs/evidence/raw/process-port/g33-net-smp/`。
- **Ext4 host probe**：PASS（txn queue bounds/priority/barrier/wakeup/duplicate completion、
  sparse/unwritten/extent 读取）
- **RV64 fs_latency**：PASS（dirty_throttle count=0 采样但整体通过）
- **LA64 fs_latency**：PASS（SMP=2，QEMU 双 hart online；`fs-latency-ok`）
- **RV64 page_cache_reclaim**：PASS
- **LA64 page_cache_reclaim**：PASS（SMP=4；`page-cache-reclaim-ok`）
- LA64 日志：`docs/evidence/raw/process-port/g34-fs-la64/`

日志：`docs/evidence/raw/process-port/g27-vfs-net-ext4-rep/` 为较早阶段；后续 g33/g34 网络/文件系统与g36/g37最终进程验证见专项报告，g35只作中间历史。
边界：较早 J3/J4 的 30/30、15/15 绑定专用内核；**最终 g31 已另做 20/20 强故障注入与 3/3 压力并通过**，不再称“最终未重跑”。g35的LA64 LOCKDEP超时是中间态，g36/g37最终全量通过，见 PROCESS_EXEC_FINAL_FIX.md。

---

## 7. 最终送审状态（2026-12-24；含最终g36/g37收尾）

### 7.1 已交付/已证

- **工程与兼容性底座**：rCore 教学基线经适配、五层 Workspace、去 BKL/锁序、按需内存/页缓存、VFS/Ext4/Overlay、网络与双架构 HAL，形成可构建内核；历史官方盘24/24组完成、12组满分、0panic仅RV64单核 f5bf893e，不是最终g31重跑。
- **QoS机制与FIFO**：早期完整组合为负、H1归因、H2/H4失败均保留；FIFO SleepMutex独立前后对照p99 951.99→64.02ms为正。最终g31 true-SMP RV64 5轮矩阵：A1 Critical p50/p99 4.755/7.432ms，对A0/A4降低；后台短窗12.50 vs13.91/13.90MiB/s。团队以可接受的Normal延迟与长跑后台吞吐下降换取Critical尾延迟明显提升，是面向关键I/O优先目标的必要牺牲；具体实验数据见g31报告，不写成全类别/长期稳态均获益。
- **Ext4事务worker**：单owner队列/锁外I/O/inode barrier/有序FLUSH/异步throttle/批写/连续分配已合入。最终g31内核软件易失缓存下20/20强注入通过；最终并发屏障按严格判据验证 RV64 9/9、LA64 3/3，见 `EXT4_BARRIER_SMP_REPORT.md`。旧J3/J4专用内核30/30、15/15为历史。非journal、非真机/物理掉电认证。
- **ProcessMemory与最终g37验证**：普通功能双架构通过；g33双核Network普通各10/10、LOCKDEP各3/3（LA64仅loopback无宿主echo）；g34 LA64 fs_latency/reclaim通过；g36修复LA64 exec-terminate trap入口CPU状态清理，g37以one-shot CAS仲裁并发exec winner并改为阻塞准备式clock cold copyout。最终`main@86bc56fa`：LA64 SMP=1 LOCKDEP=1进程fork专项 **4/4全量通过**，无锁逆序/递归报告；LA64普通SMP2 1/1、RV64 LOCKDEP1/1通过。g35超时只是中间态，不是最终结论。
- **送审材料**：21页设计文档（不含AI声明页）、25页答辩PPT、过程性资料、证据索引、独立验证版本与哈希、独立AI声明PDF、核对报告；最终main重跑宿主基座测试83 passed/0 failed并成功构建RV64/LA64内核。

### 7.2 未完成 / 仍需注意

1. **Normal/长跑取舍**：详细数值见g31报告；收益属于Critical优先、短窗有条件的明显提升，不宣称全类别或长期稳态无代价获益。
2. **外部有效性**：仅QEMU RV64/LA64；未上真机、未做受控物理掉电/弱存储；LA64性能仅三轮pilot，无同时间旧基线A/B、n<700、不报p999，不等同RV64正式矩阵。
3. **其它边界**：Probe计数/注入较旧分支简化；长期资源回收/真机压力仍需观测；g31持久性结论限软件易失缓存模型；最终main未重跑历史24组整盘，也未在g37后重跑全部最大配置性能矩阵（g37新增的是最终进程/锁/exec/copyout功能验证）。
4. **编译警告**：2026-12-24 后续已清理 RV64 `make all SMP=1` 的 35 条警告（未使用导入/变量、dead code 诊断），并修正 LA64 的函数项转整数、第三方 `virtio-drivers` 生命周期标注及本机 Cargo 废弃配置提示。RV64 `make all SMP=1` 与 LA64 `make kernel-la`（默认及 `SMP=1`）重编均退出 0、warning 为 0；历史证据目录中的旧编译日志保留原样，不作为当前 warning 数。
5. **发布动作**：仓库`main`已公开；g36/g37代码修复与送审材料已推送；平台表单/队伍ID等人工字段由团队账号完成。

### 7.3 关键文档/日志索引

- 送审入口：根目录 `TwinTailOS设计文档.pdf`、`TwinTail-OS-答辩.pptx`、`过程性资料.pdf`、`TwinTailOS-AI辅助工具使用声明.pdf`，以及 `submission/README.md`、`submission/代码与证据索引.md`、`submission/验证版本与内核哈希.md`、`docs/review/送审核对报告-20261224.md`。
- 最终性能/持久性：`docs/evidence/G31_QOS_SMP_REPORT.md`、`NET_SMP_CERTIFICATION.md`；`results/port-rv-g31/`、`port-rv-g31-long/`、`port-la64-g31/`；`raw/process-port/g31-smp-boot-and-stress/`、`g33-net-smp/`、`g34-fs-la64/`。
- 最终进程/锁/exec验证：`docs/evidence/PROCESS_EXEC_FINAL_FIX.md`、`PROCESS_LOCKFIX_REPORT.md`§Final resolution、`raw/process-port/g37-exec-final/`（`g35`只作中间历史）。
- 历史阶段：`docs/evidence/evaluation_report.md`、`J0_J1_J2_REPORT.md`、`J3_J4_REPORT.md`、`G29_QOS_TRADEOFF_REPORT.md`、`G30_QOS_INLINE_REPORT.md`、`docs/OFFICIAL_IMAGE_TEST_1203.md`。

---

## 8. 结论

**rCore教学内核适配 → 官方盘历史24组底座 → 五层架构/多核/按需资源 → QoS负结果、FIFO独立正结果 → Ext4事务重构 → ProcessMemory移植与硬化 → g31 true-SMP性能矩阵、20/20强注入与代表性回归 → g36/g37最终进程/锁/exec/copyout全量通过。**

送审最准确的总结是：**g31真实SMP上A1组合整体以可接受的Normal/长跑后台吞吐下降换取Critical尾延迟明显提升，是面向关键I/O优先的必要牺牲；最终g37 LA64 LOCKDEP进程fork4/4及LA64普通SMP2、RV64 LOCKDEP验证全量通过；软件易失缓存20/20强注入通过，但不是真机或物理掉电认证。** 早期负结果、g29/g30误标、g35中间失败与A4/A2别名等均保留纠错记录；后续重点是降低Normal/长跑代价、扩大LA64性能样本并扩展到真机/弱存储。
