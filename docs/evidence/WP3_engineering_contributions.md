# WP3：工程贡献整理（旧问题 → 新机制 → 前后对比 → 基线公平性 → 测试/提交）

> 目的：把“工作量”从创新收益中单独拿出来，按计划书 §3.2/§3.3 组织成可核查表；**只有本轮绑定提交重跑的数据作为“本轮已证”，其余旧数字明确标历史/待复核，不进创新主结论。**
> 本轮新增可复核的工程贡献只有两类：① FIFO `SleepMutex` 公平性修复（`25da1ad7`，见 `WP2_fifo_mutex.md`）；② LWW 脏页 owner 语义、逐层消融与等待/机制观测（`a630a571`、`efb…`/`fefb1d96`，见 `mechanism_invariants.md`、`evidence_ledger.md`）。其余为历史记录或工程复现，不作为领域首创或主创新证据。

| 子系统 | 旧问题（设计/历史记录） | 本轮/历史的新机制 | 前后对比（来源） | 基线是否公平 | 测试、提交、状态 |
|---|---|---|---|---|---|
| 同步原语/Ext4 事务锁 | `SleepMutex` 用 try-acquire + wake_one，后台回写循环释放后可抢回；Ext4 `write_lock` 上 Critical fsync 被饥饿（本轮发现） | FIFO ticket `SleepMutex`：ticket 排队、release 推进 serving + wake_all、try_lock 不插队、lock_interruptible 保语义（`crates/hx-sync/src/sleep_mutex.rs`） | 同协议 QEMU 72MiB/2MiB/s/SMP2/256M：A1 Critical fsync p50 103.15→18.81ms、p99 951.99→64.02ms；A4 p50 46.28→13.89；A0 29.09→11.68（`results/a630_pre_fifo/` vs `results/matrix_summary.md`） | **公平**：同一负载、内存、QEMU/盘限速、同协议交错轮次；同一内核只改 SleepMutex | `25da1ad7`；`hx-sync` 13、`hx-sched` 29、宿主 `test_ext4`、QEMU 5 项 + SMP/LOCKDEP QEMU 通过（`raw/wp2/*`）。**本轮已证（工程/公平性）** |
| 脏页记账/回写语义 | 旧“历史最高 class 永不下调”让 Background 覆盖仍占 Critical 预留；无逐类可观测/消融 | LWW owner（按脏周期最近写者）；写净/截断清 owner；`dirty_owner_downgrades` 计数；三计数与配额不变量（`page_cache.rs`） | 宿主不变量测试通过；QEMU 压力下 A1 `dirty_throttle_background` ~6170/轮（A4 ~29），但机制收益负 | 宿主确定性测试；QEMU 分桶压力无公平收益 | `a630a571`；宿主 `ext4_probe`、`test_ext4` 通过；**语义已证（宿主），收益未证/负** |
| 消融与观测 | 无法逐层归因；原 `/proc/fs_latency` 仅四类全局等待 | `qos_ablation` 三位 mask；`qos.rs` 计数；`latency.rs` 9+3 类直方图（含 H1 的 ext4_write_lock 三 class）；`fsync` 等待分解；`fifo`/H1 验证见 `mechanism_invariants.md` | H1：Critical `write_lock` 等待均值 A1 10.96>A4 7.01>A0 4.96ms，块软件排队 0.035–0.038ms；`results/h1_lock_wait_summary.md` | 同协议同内核只加观测；H1 三组各3轮 | `a630a571` + `fefb1d96`；宿主/`vfs_abi` 兼容通过；**已证（可观测/可归因方法）** |
| 观测采样开销（WP1 遗留） | 旧称“低开销/采样可关”但未量化 | 本轮用 `/proc/sys/kernel/sched_latency_stats=0/1` 三组 A1 交替 + stats off 敏感性矩阵 | A1 on/off 3 轮：p50 +9.1%、p90 +17.2%、p99 +2.0%、吞吐 −6.5%；stats0 矩阵 A1 19.71/64.50 vs on 18.81/64.02（方向不一致），A4/A0 仍优于 A1 → **主结论对采样状态稳健**；`results/observation_overhead.md`、`results/stats0/` | A1 on/off 交替；样本小、宿主噪声，不能宣称精确无开销 | **部分证**：采样可关闭且主结论稳健；**不称“低开销”**；需要更大样本/调度独立基准才算正式开销结论 |
| CPU 调度（EEVDF/CBS/RT/组） | 早期主线内核依赖 CFS/cgroup；本项目要轻量单内核内建 | `hx-sched` EEVDF-lite、两级组权重、CBS/准入、RT throttling、亚 tick 抢占 | 历史：nice 权重 8.5–8.9:1、CBS 20%、RT 95% 等；本轮回归 `sched_policy`/`sched_advanced` 通过，旧性能数值未重跑 | 旧数字基线/日志未在本轮全部重核；不能直接进主结论 | 历史工程复现/优化；`hx-sched` 29 项、QEMU sched 回归通过；**不作为独立创新点** |
| 块设备软件队列/异步 VirtIO | 旧块路径同步忙等/单请求；需要弱设备防饿死 | Critical/Normal/Background 三档、streak8 让位、4:1、bg inflight 上限、请求拆分、异步多 inflight、零拷贝 DMA、FLUSH | 本轮 QEMU 见块请求计数；块软件排队均值仅 ~35–58µs；无队列优先收益证明 | 块层开关 A3 vs A1 同档且差于 A4/A0；块层不是瓶颈 | `4526a964`/`3cebba62` 历史；QEMU 回归通过；**工程复现，块层收益未证** |
| 页缓存（16 分片/动态容量/readahead/合并读） | 固定小页缓存易抖动、大缓存挤占内存、扫描污染 | 16 分片 LRU/adaptive、Active/Inactive/refault、256–16384 页动态容量、4 页 readahead、64KiB 合并读、single-flight | 历史记录：热点+扫描 28,672→9,216 扇区（−67.9%）；BusyBox 1,192→239 扇区；本轮只跑 `test_ext4` 结构与持久化回归 | **敏感数字复核**：−67.9% 是动态 16 分片 vs 固定 256 页，两者物理内存额度不同；只能表述为“允许使用更多内存时的收益”，不能证明 adaptive/分片本身在**同容量**下更优（同容量消融未做） | 历史数据待复核；`test_ext4` 本轮通过；**不作为创新收益主表** |
| 低内存物理帧与内核堆 | 旧启动大堆/单一大锁导致可用内存少 | Buddy Order0–10、Per-CPU FrameMagazine、SLUB 11 档、Exact Page、应急帧 | 历史：1GiB 可用帧池 509→1008.8MiB（+98.2%）；本轮未重跑 | 旧日志/环境未复核 | 历史工程贡献（待复核） |
| 按需 ELF / CoW / 共享零页 / 缺页/VMA | 旧 ELF 整体加载、fork 复制全部页、缺页持锁 I/O | 按需 ELF 共享页缓存、只复制驻留页、共享零页可选、两阶段无持锁缺页、VMA O(logV+K)、按叶页表回收/TLB batch | 历史：8MiB ELF 2,124.1→3.3ms（643×，仅首访数据）；fork 153.0→12.2ms；共享零页 4,229→103 帧等；本轮未重跑这些基准 | **口径复核**：按需 ELF 只加载首部分页的冷启动时间不能直接当“完整冷启动”；CoW/零页需确认相同完成标准/内存基线；均属历史待复核 | 历史工程贡献；不作为创新收益主表 |
| 多核/锁序/Lockdep/PostSwitch | 旧 BKL/全局锁导致多核扩展性差 | 每核运行队列/work stealing、PostSwitch 安全切栈、8 级锁序、运行时 Debug Lockdep、定向 TLB | 历史多核数字（8核等）未本轮重跑；本轮 SMP=2 回归 + SMP+LOCKDEP 构建/QEMU 通过 | 旧数字历史；本轮只验证功能回归，不验证吞吐 | 工程贡献；本轮回归通过（`raw/wp2`、`raw/wp3`） |
| 可观测控制面 | 现场无 ftrace/perf；问题难量化 | `/proc/{sched_latency,fs_latency,schedstat,io_qos,page_cache,sched_groups,...}`、可写 sysctl/采样开关 | 本轮 VFS ABI/fs_latency 回归通过；新增字段兼容测试通过 | 历史旧字段保留；新增字段在 512B 旧读取窗口之后 | 工程贡献；观测开销见上，不称“低开销” |
| 工程化/回归 | 手工测试难复现、旧日志分散 | 宿主/QEMU 脚本、evidence ledger、固定提交/哈希、自动 parser/图表 | 本轮 `docs/evidence/` 新增 1.8M 证据包、原始日志、可重跑脚本；基线/前后回归全部留档 | 基线在干净 worktree 重建；同协议公平对照 | **本轮工程贡献（可复核）** |

## 关键公平性/口径复核（对应计划书 WP3 敏感数字）

1. **页缓存 −67.9%**：原比较对象是固定 256 页 `lru`（28,672 扇区）vs adaptive 动态 16 分片（9,216 扇区，0 miss）；二者可用物理内存额度不同。**不得用此数字证明 adaptive/分片算法本身的新颖性或同内存优势**；若要保留，只能改为“在允许使用更多内存时的收益”，或另做相同物理内存额度的同容量消融（本轮未做）。BusyBox 启动 1,192→239 扇区同理需要复核缓存额度与热身口径。
2. **按需 ELF 643×**：原始“冷启动 3.3ms”只加载首访页/少量扇区，**不能把延迟降低等同于完整启动完成**；需比较相同完成标准（如程序运行到相同里程碑）下的总工作与延迟。共享零页/CoW 也需相同内存与完成标准基线。
3. **微基准附录**：getpid、缺页、malloc、唤醒次数等旧微基准只是工程优化历史，不能单独证明创新；本轮未重跑，保留在 `项目创新.md` 历史章节并标待复核。
4. **改造历史**：关键设计文档（`docs/文件系统延迟分级设计方案.md` 等）、提交链、`6cc0d88d`/`a630a571`/`25da1ad7`/`fefb1d96`、风险与修正（LWW 语义修订、FIFO 锁修正、H2 失败回退）均可在仓库 `git log` 与 `docs/evidence/` 查到。**已修正的 bug（如 sync_range 溢出、SleepMutex barging）是正确性/工程质量，不作为性能创新。**

## 2026-12-19 重采更新（取代上表“未重跑”的旧状态）

- 详见 `results/pagecache_remeasure.md`、`results/historical_remeasure.md`。
- **页缓存**：固定256页 lru mixed128 28680 → 动态16分片 adaptive 9224，**−67.8%**（复现原−67.9%；旧绝对28672→9216，本轮各+8 sectors首部计数）。**同容量公平对照本轮已做**：fixed256 adaptive mixed128 23976 vs fixed256 lru 28680 = **−16.4%**（mixed32 21672 vs25608 = −15.4%），所以 adaptive 扫描旁路本身在同容量下确有收益；但 dynamic lru 与 dynamic adaptive 均9224，−67.8%的额外大头来自动态容量（15126–15183页 vs 256页），仍不能归因于分片/adaptive算法创新。BusyBox旧239/1192过时：本轮 fixed lru/adaptive/dyn=150，fixed none=1098。
- **低内存**：当前 wp5 1GiB boot `free_frames`=257059页=**1004.14MiB**（旧文档1008.8；差−4.69MiB），旧509MiB基线未重建；`page_cache_reclaim`当前 warm_cap15126/warm_res2099/active2018/after_cap276/direct_reclaims4，旧具体数字已过时。
- **ELF/CoW**：当前侧重采 ELF first_call 264帧/18扇区/7.23ms（旧当前268/28/3.3ms，帧扇区近似、时间差约2.2×）；fork-cow-leaf fork中位9.90ms、extra_peak_frames293、total_copies1（旧当前“1页/+1.1MiB/12.2ms”基本复现：1.14MiB、fork_us9.9ms；fork_exec_us26.4ms）。旧优化前基线未重建，**643×/12.5×/509→1008.8旧delta不重新认证**。
- 新增正确性发现：易失写缓存故障注入显示既有 fsync/FLUSH 持久性缺陷（wp3 2/16、基线1/8 FAIL），详见 `WP2B_powerloss_sim.md`；与性能工程贡献分开列报，不得用旧 fsync 持久性通过项背书。
