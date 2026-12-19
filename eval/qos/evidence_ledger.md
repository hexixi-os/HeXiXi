# 证据账本（声明 → 代码 → 测试 → 原始数据 → 结论）

- 绑定基线：`6cc0d88d9a99484434fb81464dd546015cc7b5ac`（`feat/fs-io-class`）
- 绑定机制改造：`a630a57158b0648f816caa2b020ea3e0d1c27305`
- WP2 续篇（SleepMutex FIFO 修正）：`25da1ad781359363fa48ff810bb5ae730361ad1c`
- H1 验证探针（按 IoClass 记录 Ext4 write_lock 等待）：`fefb1d963662fc6e4734caa37b6be5d85425fa52`
- 数据日期：2026-12-18（Asia/Shanghai）
- 所有路径相对 `eval/qos/`，除非另注。结论取值：**已证**（有对应环境原始日志/断言通过）、**候选**（实现与机制观测成立，收益/端到端未证）、**未证/待做**、**废弃/已修订**。

## A. 本轮结论总览

| 主张 | 结论 | 依据 |
|---|---|---|
| 基线可复现、固定提交/构建/QEMU/工具链 | 已证 | §B1；`WP0_baseline.md`；`raw/baseline-6cc0d88d/env.txt`、`build-rv-smp.log`、`baseline-kernel.sha256` |
| 基线回归（宿主 + RV64 QEMU）全部通过 | 已证（范围见 §B） | `raw/baseline-6cc0d88d/*.log` |
| 改造后回归（宿主 + RV64 QEMU SMP=2）全部通过 | 已证 | `raw/wp1/*.log`（a630a571 内核 sha256 `82b3…a72f`）；FIFO 内核另轮全部通过：`raw/wp2/*.log`（`050a…d88c`） |
| 逐层消融开关（CPU / 块层 / 脏页+回写优先）真实生效，且不改变 IoClass 派生 | 已证（宿主断言 + QEMU 行为） | `raw/wp1/test_ext4.log`（`QoS per-layer ablation switches and global fallback passed`）；`raw/exp/matrix72-*.log` 的 `ablation_mask` 与各层计数差异 |
| 脏页 owner LWW、写净/截断清除、三计数一致性、三类配额/驱逐顺序 | 已证（宿主不变量） | `raw/wp1/test_ext4.log`：`Page-cache dirty classes, quotas and background writeback passed`；`tools/oscomp/tests/ext4_probe.rs` |
| 回写窗口新写不丢脏（代际校验） | 已证（宿主） | `raw/wp1/test_ext4.log`：`Page-cache batch and range writeback preserve concurrent dirtying` |
| fsync 全范围真实刷脏（宿主 ext4 重挂载） | 已证（宿主） | `raw/wp1/test_ext4.log`：`fsync full-range persistence passed` |
| 新增等待分解、限流/预留/回写顺序计数在压力下变化 | 已证（QEMU 短跑，计数非零/增长） | `results/matrix_runs.csv`、`results/matrix_summary.md` 机制计数表；原始 `/proc` 快照在 `raw/exp/wp2final-a1-r1.log` 等（旧 `matrix72-*` 存档） |
| Ext4 `SleepMutex` 抢锁饥饿（既有公平性缺陷）修复 | 已证（QEMU 前后同协议对比） | `25da1ad7` + `WP2_fifo_mutex.md`：A1 p50 103.15→18.81 ms、p99 951.99→64.02 ms；A4 p50 46.28→13.89、A0 29.09→11.68 ms；全部回归通过（含 SMP+LOCKDEP QEMU） |
| 跨层延迟分级相对局部基线带来 Critical fsync 尾部收益（≥15% 等） | **未证；FIFO 修正后正式10轮 QEMU 扩样仍为负结果** | §C/C25：A1 p50/p99/p999=15.42/63.72/200.03ms（n=2078）vs A4 10.43/24.01/37.19（n=1465）、A0 9.41/22.53/113.06（n=1377）；A1后台8.80 vs 13.28/13.27 MiB/s；前序存档 `results/a630_pre_fifo/`、5轮 `results/fifo5round/` |
| fsync 前台优先的独立增量 | **未证/待做** | 主矩阵用分离 inode，未隔离该机制；需同 inode 竞争专用实验与等待分解，见 `mechanism_invariants.md` §4/§9 |
| 真实弱存储（真机 SD/eMMC）有效性与稳定性 | **未证/待做**（无硬件） | §D 未完成清单 |
| 掉电/强制重置后已返回 fsync 记录不丢失 | **未证/待做**（只做正常重挂载与 QEMU 正常退出） | §D；不得用正常关机替代掉电 |
| 观测“低开销” | **废弃（未量化，不称低开销）**；采样可关闭、主结论对采样状态稳健为已证 | `vfs_abi_test`/`fs_latency` 验证开关/字段；`results/observation_overhead.md`、`results/stats0/` 显示 on/off 差异小但噪声/方向不一致，不报精确开销上界 |
| LA64 本轮复跑、页缓存 −67.9%、低内存、共享零页、fork 643× 等历史数字 | **待复核**（仅历史文档；未在本次重跑，不进主结论） | `项目创新.md` §9.2/9.3 已标注；旧日志未绑定本次提交 |

## B. 回归原始日志对照

| 测试 | 基线 6cc0d88d | 改造后 a630a571（最终内核） |
|---|---|---|
| `cargo test -p hx-sched`（16+9+4=29） | `raw/baseline-6cc0d88d/cargo-test-hx-sched.log` 通过 | `raw/wp1/cargo-test-hx-sched.log` 通过 |
| `cargo test -p hx-sync`（13） | `raw/baseline-6cc0d88d/cargo-test-hx-sync.log` 通过 | `raw/wp1/cargo-test-hx-sync.log` 通过 |
| 宿主 `test_ext4.sh`（含 dirty QoS） | `raw/baseline-6cc0d88d/test_ext4.log` exit0 | `raw/wp1/test_ext4.log` exit0 + 新增 ablation 测试通过 |
| QEMU `test_fs_latency.sh`（SMP=2） | `raw/baseline-6cc0d88d/fs_latency.qemu.log` fs-latency-ok | `raw/wp1/fs_latency.qemu.log` fs-latency-ok；新增分解摘要可见 |
| QEMU `test_sched_policy.sh`（SMP=2） | `raw/baseline-6cc0d88d/sched_policy.qemu.log` sched-policy-ok | `raw/wp1/sched_policy.qemu.log` sched-policy-ok |
| QEMU `test_sched_advanced.sh`（SMP=2） | `raw/baseline-6cc0d88d/sched_advanced.qemu.log` sched-advanced-ok | `raw/wp1/sched_advanced.qemu.log` sched-advanced-ok |
| QEMU `test_vfs_abi.sh riscv64`（SMP=2） | `raw/baseline-6cc0d88d/vfs_abi_smp2.qemu.log` 通过 | `raw/wp1/vfs_abi_smp2.qemu.log` 通过（验证 `/proc/io_qos`、`/proc/fs_latency` 旧字段 512B 兼容） |
| QEMU `test_basic_abi.sh` | `raw/baseline-6cc0d88d/basic_abi.qemu.log` 通过 | `raw/wp1/basic_abi.qemu.log` 通过 |

> 基线宿主日志在工作树 `~/wt/qos-eval/wt-baseline`（detached 6cc0d88d）重建；基线内核构建/哈希见 `raw/baseline-6cc0d88d/build-rv-smp.log` 与 `baseline-kernel.sha256`。改造后宿主编译版本/完整回归结果与最终内核 `82b3…a72f` 对应（`raw/wp1/build-rv-smp.log`）。

## C. 机制级声明逐条账本

| ID | 声明（来源） | 对应代码路径 | 实现状态 | 测试/脚本 | 原始数据/日志 | 结论 |
|---|---|---|---|---|---|---|
| C1 | 调度策略 + `latency_nice<0` 派生 Critical/Normal/Background（`项目创新.md` §2.4/§4.1；`计划书` §3.1） | `os/src/fs/qos.rs::IoClass::from_sched`、`current_io_class` | 已实现；`latency_nice` 为自定义扩展非 Linux ABI | 宿主 `ext4_probe`；QEMU sched_policy/vfs_abi；矩阵 `/proc/io_qos` 计数 | `raw/wp1/sched_policy.qemu.log`、`raw/wp1/test_ext4.log`；`results/matrix_runs.csv` critical_requests 每轮数百 | 已证（派生与记账）；收益候选 |
| C2 | 脏页 owner 历史最高、不可降级（旧文档 `项目创新.md` §4.1/§4.3） | `page_cache.rs::InodePages::mark_dirty` | **已修订**：2026-12-18 改为 last-writer-wins，写净/截断清除；低等级覆盖迁移计数 | 宿主 `ext4_probe::check_dirty_qos`（迁移序列、`dirty_owner_downgrades`、clean 后新周期） | `raw/wp1/test_ext4.log`；代码 `a630a571` | 废弃旧规则；新规则已证（宿主） |
| C3 | `dirty_budget=D`，`bg_limit=D/4`，`critical_reserve=D/8`，Normal `D−reserve`（`项目创新.md` §4.3；`计划书` §3.1/WP1） | `page_cache.rs::dirty_budget/background_dirty_limit/critical_dirty_reserve/throttle_dirty` | 已实现（软上限：先标脏后节流，单次可瞬时超 1 页） | 宿主 `check_dirty_qos` 配额/驱逐断言；QEMU `fs_latency`+矩阵 | `raw/wp1/test_ext4.log`；`raw/exp/matrix72-*/proc/page_cache`（D=16384, bg=4096, reserve=2048）；`/proc/fs_latency` 在 24MB 早期校准中 `dirty_throttle background=1576`，72MB 矩阵 A1 均值 7716 | 已证（实现/触发）；收益候选 |
| C4 | Background 超限只回写自己、不驱逐 Normal/Critical；Normal 不驱逐 Critical；Critical 按 B→N→C 驱逐 | `page_cache.rs::throttle_dirty` / `writeback_class_some` | 已实现 | 宿主 `check_dirty_qos` 三段断言（全部通过） | `raw/wp1/test_ext4.log` | 已证（host 确定性测试）；QEMU 负载仅观测 background 自限流为主 |
| C5 | 后台回写 worker 按 Background→Normal→Critical 分批，有界批 16 页 | `page_cache.rs::background_writeback_step/background_worker_entry` | 已实现（SCHED_BATCH 普通内核任务） | 宿主 `check_dirty_qos` 三步顺序断言；QEMU `background_worker_passes` 非零 | `raw/wp1/test_ext4.log`；`results/matrix_runs.csv` background_worker_passes | 已证（host 顺序 + QEMU 活跃计数） |
| C6 | 逐页 writeback 预约 + fsync 前台优先，fsync 最多等后台当前页 | `page_cache.rs::Writeback::reserve/try_reserve_background`、`flush_dirty_batch_for` | 已实现（启用时每页预约；前台 waiter 使后台页边界让位；RAII 释放）；**独立收益未证** | QEMU 矩阵 `reservation_*` 计数；宿主配额/回写测试；无确定性同 inode 竞争测试 | `results/matrix_runs.csv`：A1 reservation fg waits 3.6/轮、bg yields 1.2/轮；A0/A4 dirty-off 时 global throttle 使 fg waits 140/117、yields 195/88 | 候选（有界条件代码/计数器成立；收益未证） |
| C7 | 写回窗口新写不会误清脏（代际校验） | `page_cache.rs::writeback_page`（快照 generation，完成后 generation 相等才 `remove_dirty`） | 已实现 | 宿主 `check_redirty_during_writeback`（batch 与 range 两路） | `raw/wp1/test_ext4.log`：`Page-cache batch and range writeback preserve concurrent dirtying` | 已证（host） |
| C8 | fsync/fdatasync/msync 覆盖范围：脏页 + 可写 MAP_SHARED，先数据后 FLUSH | `ext4/native.rs::sync_data/sync_range`、`page_cache.rs::flush_range`、`virtio_blk.rs::flush` | 已实现；FLUSH 只等硬件在途、不等软件队列；依赖页写回先 `submit_and_wait` 完成 | 宿主 `check_fsync_full_range_persists`、`check_background_writeback_persists`；QEMU `test_fs_latency` fsync 通过；无掉电 | `raw/wp1/test_ext4.log`；`raw/wp1/fs_latency.qemu.log` | 已证（正常重挂载/QEMU）；掉电持久性未证 |
| C9 | 15 类/5 类等待分解与计数：`dirty_throttle_*`、`reservation_*`、`writeback_recent_order`、`block_software_queue`、`block_device_service`、`fsync_wait_writeback`、`fsync_own_writeback`、`fsync_device_flush` | `qos.rs`、`latency.rs`、`virtio_blk.rs`、`ext4/native.rs`、`page_cache.rs` | 已实现；旧 `/proc/fs_latency` 前 512B 兼容通过 `vfs_abi_smp2` | QEMU 回归 + 矩阵；原始 `/proc` 前后快照 | `raw/wp1/vfs_abi_smp2.qemu.log`、`raw/wp1/fs_latency.qemu.log`；`raw/exp/matrix72-a1-r*.log`（`fsync_own_writeback`/`block_device_service` 摘要可见） | 已证（字段可读/压力下非零变化）；无开销测量 |
| C10 | 三级块队列：Critical 优先、连续 8 个让位、Normal:Background 4:1、Background inflight 上限、Critical/Normal 64KiB、Background 16KiB 拆分、FLUSH 只等硬件在途 | `virtio_blk.rs::pump_locked/read_blocks/write_blocks/flush` | 已实现（代码核对；策略常量 `MAX_CRITICAL_STREAK=8`、`FRONT_PER_BACK=4`、`max_request_bytes`） | 基线+改造后 `sched_policy` `vfs_abi` 回归；矩阵 `/proc/io_qos` 各类请求计数变化；无专门确定性队列单测 | `results/matrix_runs.csv`（background/critical/foreground_requests）；`raw/wp1/*.qemu.log` | 候选（实现/计数成立；未证明延迟收益） |
| C11（5轮中间结果；正式扩样见C25） | 同一语义贯穿 CPU→块层→脏页→回写，跨层机制相对局部基线有统计显著尾延迟收益（`计划书` §2.3/§3.1；`项目创新.md` §0/§4） | 上述组合 + `task/sched.rs::slice_ns`；`crates/hx-sync/src/sleep_mutex.rs`（FIFO 修正） | 机制已实现，消融可分层；FIFO 修正移除了锁抢锁饥饿 | 最终 QEMU：FIFO 内核 5 轮交错 A0/A4/A1 + 3 轮补充 A2(mask1 去CPU提示)/A3(mask2 去块层)；前序同样协议存档 `results/a630_pre_fifo/` | `results/matrix_summary.md`：A1 Critical fsync p50=18.81ms、p99=64.02ms（n=1068）；A4 p50=13.89ms、p99=24.76ms（n=685）；A0 p50=11.68ms、p99=24.21ms（n=550）；A2 p50=19.79ms、p99=78.95ms（3轮/504）；A3 p50=19.88ms、p99=61.65ms（3轮/609）；A1 后台 8.03MiB/s、最长无进展3008ms vs A4 13.18/355ms、A0 13.20/352ms。前序 a630：A1 103.15/951.99、A4 46.28/276.56、A0 29.09/270.95ms | **未证（负结果）**：FIFO 修正后绝对延迟大降，但完整链路 A1 仍差于 A4/A0（p50 +35%/+61%，p99 +159%/+164%，后台吞吐 −39%），不能对外称收益；A2/A3 仍与 A1 同档、差于 A0/A4，说明 dirty 层开启与剩余代价同现；A1 样本 1068 达标但 A0/A4 550/685（A2/A3 504/609）仍未每组≥1000，属短跑校准 |
| C12 | 后台持续进展、不被 Critical 饿死（`计划书` WP1/§2.3；`机制` §6） | `virtio_blk` 让位/配额 + dirty worker；消融 dirty 时批间让位 | 已实现；**无硬实时上界证明** | QEMU 矩阵后台 bytes/max_gap；回归中的 background_worker_passes | `results/matrix_summary.md` 后台吞吐/最长间隔；`results/matrix_runs.csv` | 部分证：短跑中后台始终有进展，但 FIFO 后 A1 最长 3.01s 无进展（比 A0/A4 0.35s 差）；不主张有界保证 |
| C13 | `sched_group`(1050)、`latency_nice` 等为自定义扩展，不是主线 Linux ABI；工具/文档按兼容性边界说明 | `qos.rs` 注释、`syscall/process.rs`、`项目创新.md` 修订 | 已修订文档（§0/§2.1/§3.1） | 文档核对；`vfs_abi` sched-attr ABI 回归 | 本文档；`raw/wp1/vfs_abi_smp2.qemu.log` | 已证（文档口径）；不属于 Linux ABI 兼容范围 |
| C14 | EEVDF-lite/CBS/准入/RT throttling/组权重等工程机制存在并有回归 | `crates/hx-sched`、`os/src/task/{sched,manager,groups}.rs` | 已实现 | `cargo test -p hx-sched`；QEMU `sched_policy`/`sched_advanced` | `raw/baseline-6cc0d88d/`、`raw/wp1/` 对应日志 | 已证（工程贡献，不作为领域首创/独立创新点） |
| C15 | 16 分片动态页缓存、readahead/合并读、按需 ELF/CoW/共享零页、Buddy/SLUB/Per-CPU 帧缓存等 | `page_cache.rs`、`mm/*`、`fs/ext4/*` 等 | 已实现（历史）；本次只做宿主 `test_ext4.sh` 的页缓存结构与 ext4 回归 | 宿主 `test_ext4.sh` 通过；未重跑旧性能对照 | `raw/wp1/test_ext4.log`；`项目创新.md` §9.2/9.3 标历史 | 工程回归部分已证（当前提交）；旧收益数字待复核，不进入主结论 |
| C16 | “低开销/低锁竞争/完整 QoS”等未量化措辞 | `项目创新.md` 多处 | **已修订**：删除或标“未量化”；采样开关可关闭有测试，开销无测量 | 文档 diff；`vfs_abi` 校验开关字段 | `WP0_baseline.md` §4；`项目创新.md` §0/§10.1 | 废弃原措辞；观测开销未证 |
| C17 | 未移植进程生命周期阶段（vfork/共享地址空间/exec off-task/SIGCHLD auto-reap 等） | `docs/MERGE_PROCESS_LIFECYCLE_20261218.md` | 仍未移植 | 文档与测试清单 | `项目创新.md` §10.1 保留；未在本次声称完成 | 未完成（不变） |
| C18 | 真机弱存储、掉电注入、LA64 本轮（观测开销另见 C24 部分完成） | — | 未执行 | — | 无原始日志 | **未证/待做** |
| C19 | Ext4 全局 `write_lock` 的 SleepMutex 允许运行中任务插队（barging），导致 woken Critical fsync 饥饿 | `crates/hx-sync/src/sleep_mutex.rs`（`lock`, `try_lock`, `lock_interruptible`, `Drop`）；`Ext4Storage::write_lock` 调用点 | **已修复**（`25da1ad7`，FIFO ticket lock；wake_all + serving 序；try_lock 不插队；lock_interruptible 保留最终 EINTR） | `cargo test -p hx-sync` 13通过；宿主 test_ext4 通过；QEMU wp2 普通内核 5 项回归通过；SMP+LOCKDEP 构建 + vfs_abi/sched_advanced/fs_latency 通过；同协议前后矩阵 | `raw/wp2/*`（含 `lockdep_*.log`、`build-rv-smp-lockdep.log`）；`WP2_fifo_mutex.md`；`results/a630_pre_fifo/` vs `results/matrix_summary.md` | 已证（工程修复）：A1 p50 103.15→18.81ms（−81.8%）、p99 951.99→64.02ms（−93.3%）；全部组绝对延迟下降；但核心收益仍负（C11） |
| C20 | 把 Background 自限流刷脏 handoff 给 worker 的尝试 | `page_cache.rs::throttle_dirty(Background)`（临时修改，已回退） | **失败/已回退**（未进入最终代码） | 3轮 trial `wp2btry-*` | `results/wp2btry/matrix_summary.md`；`raw/wp2b/build-rv-smp.log`；`WP2_fifo_mutex.md` §4 | 负结果：A1 仅7样本、p50≈2.55s、后台3.33MiB/s；说明忙让出 handoff 设计不可行，保留为负证据 |
| C21 | v1 简化机制模型（“class 优先级叠加即降尾延迟”）；更新为 v2 锁队列/自限流反馈模型 | 无代码改动；文档 `mechanism_model_v2.md`；影响后续 H1/H2 设计与口径 | **v1 假设已证伪/修订；v2 为当前工作模型** | 依据 final FIFO 矩阵 + `a630_pre_fifo` + `fs_latency` 分解：块软件排队 ~40–46µs 均值（不解释毫秒尾），A1 `fsync_own_writeback` 均值 18.18ms vs A4 12.06/A0 11.13；A1 `dirty_throttle_background` 约6170/轮 vs A4 29/A0 45 | `mechanism_model_v2.md`；`results/matrix_summary.md`；`raw/wp2/`；`WP2_fifo_mutex.md` §1/§3 | v2 预测：只要 Ext4 全局 write_lock 由后台同步事务主导，仅调 CPU/块层/FS class 不能使 A1 优于 A4；须先做 H1 归因，再以 H2 的预注册门槛判定；未达则按计划书把主创新降级为条件性机制/工程贡献（FIFO 锁公平性） |
| C22 | v2 模型 H1 预测：A1 的 Ext4 `write_lock` 等待均值/尾部显著高于 A4，关闭 dirty 后下降；块软件排队仍为 µs 级不解释毫秒尾 | `os/src/fs/ext4/write.rs::lock_write`（所有 `write_lock.lock()` 收口 + 按 `current_io_class` 记录）；`os/src/fs/latency.rs` 新增 `ext4_write_lock_{background,normal,critical}` | 已实现并验证（`fefb1d96`，仅观测、不改调度/锁顺序） | `cargo test -p hx-sched` 29、`hx-sync` 13、宿主 `test_ext4.sh`、wp3 QEMU 5项回归全部通过；H1 同协议 A0/A4/A1 各3轮（72MiB/2MiB/s/SMP2/256M） | `raw/wp3/*`（内核 sha256 `73e9…40d7be`）；`raw/exp/h1-a*-r*.log`；`results/h1/`；`results/h1_lock_wait_summary.md`；`mechanism_model_v2.md` §3 | **H1 通过（模型预测成功）**：Critical write_lock 等待均值 A1 10.96ms > A4 7.01 > A0 4.96；p99 桶下界 33.6 > 16.8 > 8.4ms；Background 5.81>2.47>1.99ms；`fsync_own_writeback` 16.56>10.00>6.81ms；`block_software_queue` 0.035/0.036/0.038ms；dirty_throttle 次数 A1 21868 vs A4 206/A0 376。v2 获得新观测支持；H2 修复未做，机制收益仍未证 |
| C23 | v2 H2：把 Background 自限流改为真正 park + worker 刷脏，可降低锁竞争并满足收益门 | `page_cache.rs::throttle_dirty(Background)` / `DIRTY_ROOM_WAKE` / worker wake（临时修改，已回退）；内核 wp4 sha256 `420dca7c…7d09ac` | 实验性实现已回退（未进入最终代码） | wp4 QEMU 同协议 A0/A4/A1 各3轮交错；H1探针同时记录 | `raw/wp4/build-rv-smp.log`；`raw/exp/h2try-*`；`results/h2try/matrix_summary.md`；`WP2_H2_sleep_handoff.md`；`mechanism_model_v2.md` §3 H2 | **H2 未过预注册门（失败）**：A1 p50/p99=12.95/25.37ms（相对 FIFO A1 18.81/64.02 大幅改善，方向符合 v2）但仍差于 A4 11.20/21.48、A0 11.00/20.85，未达尾部分位改善≥15%；后台吞吐3.57 vs A4 13.25 MiB/s（−73%，超≤10%门）；按计划书判负，已 `git checkout` 回退；主创新重定位为条件性/负机制研究+工程贡献，停止堆功能 |

| C25 | 正式样本量的最终 FIFO 矩阵（A0/A4/A1/A2/A3 各10轮，全部n≥1000/p999可报） | 代码同 `25da1ad7`+`fefb1d96`（wp3内核 `73e9…40d7be`）；仅新增轮次不影响代码 | 已执行（五组各10轮，n=1377/1465/2078/1955/1947 均≥1000，p999全部可报） | QEMU 同协议（72MiB/2MiB/s/SMP2/256M/1500ms预热+5000ms测量）交错轮次 r1–r10；原始样本逐条 | `raw/exp/wp2final-a{0,1,2,3,4}-r{1..10}.log`、`results/matrix_summary.md`、`matrix_runs.csv`、`matrix_samples.csv`；5轮中间 `results/fifo5round/` | **正式扩样仍是负结果**：A1 fsync p50/p99/p999=15.42/63.72/200.03ms（n=2078）vs A4 10.43/24.01/37.19（n=1465）、A0 9.41/22.53/113.06（n=1377）；A2 13.48/69.86/748.83ms、A3 15.02/59.07/1081.88ms（各n≈1950，仍远差于A0/A4）；A1后台8.80 vs A4 13.28/A0 13.27 MiB/s；最长无进展3008 vs355/352ms。A1 vs A4 p50+47.8%、p99+165.4%、p999+438%。负结果在正式样本量下稳固；A5/真机/掉电/LA64压力矩阵仍未做 |
| C24 | WP1 观测采样开销：`sched_latency_stats` 开/关对 Critical fsync 与后台吞吐的影响 | `qos_pressure.c` 增加可配置 `sched_latency_stats`；`run_pressure.sh` 透传；`analyze_overhead.py` 聚合 | 已测（部分完成；小样本/宿主噪声，不能报精确开销上界） | A1 on/off 3轮交替 + 独立 stats-off 3轮 A0/A4/A1 敏感性矩阵；wp3 内核 | `results/observation_overhead.md`；`results/stats0/matrix_summary.md`；`raw/exp/overhead-*`、`stats0-*` | A1 on/off：p50 +9.1%、p90 +17.2%、p99 +2.0%、吞吐 −6.5%；stats0 下 A1 p50/p99=19.71/64.50ms 仍差于 A4 13.43/22.51、A0 10.22/23.78（与 on 方向一致）。主结论稳健；**仍不称低开销** |

| C26 | LA64 双架构编译与 QEMU 回归（FIFO+H1+LWW/QoS 代码） | `make kernel-la`（toolchain 1.98.1，`target=loongarch64-unknown-none-softfloat`）；`raw/wp3-la/` | 本轮已执行（LA64 构建通过 + `vfs_abi` SMP=2 QEMU 通过）；压力矩阵未跑（交叉 gcc 缺，`test_fs_latency.sh` LA64 未执行） | `make kernel-la LA_KERNEL_OUT=~/wt/qos-eval/wp3/kernel-la`；`KERNEL=... QEMU_SMP=2 bash tools/oscomp/test_vfs_abi.sh loongarch64 ...` | `raw/wp3-la/build-la.log`（内核 sha256 `eb337f26…4d519`）；`raw/wp3-la/vfs_abi_la.log` / `vfs_abi_la.qemu.log` | **已证（LA64 编译 + VFS ABI/SMP=2 回归）**；LA64 性能/QoS 负结果未验证，不把 RV64 数值外推 LA64 |

| C27 | 追加既有回归批量（改变 SleepMutex/延迟分级/观测后不破坏其他子系统） | 既有 `tools/oscomp/test_*`；wp3 最终内核；未改业务代码 | 已执行：宿主 wait_events + RV64 QEMU fork_cow/mmap_vma/overlay_fs/sched_affinity/smp/pipe_wait/elf_demand/page_cache_reclaim 全部通过；host_exec_files 既有编译失败（process-lifecycle 待移植） | `QEMU_SMP=2 ARCH=riscv64 KERNEL=~/wt/qos-eval/wp3/kernel-rv-smp bash tools/oscomp/test_...` | `raw/wp3/regress/*.log`（9个通过项 + host_exec_files 失败日志） | **已证（追加回归通过）**；host_exec_files 属已知待移植测试，不列通过项；不代表全部旧矩阵（如 persistent_fs/net_abi/elf_dynamic 等未跑） |

| C28 | fsync 持久性：强制杀死 QEMU 后重启，已返回 fsync 的数据不丢失 | `experiments/fsync_crash.c`、`experiments/run_crash_test.sh`；guest `pwrite` 512B(校验和)+`fsync`→ACK；host `timeout -s KILL 8s` 杀 QEMU、同一 raw 盘重启校验、副本 e2fsck | 已执行（wp3 最终内核，3 轮）：全部已 ACK 记录在重启后校验有效且连续，e2fsck rc=0；`WP2B_durability.md` | 3 轮独立干净盘副本；每轮 kill/verify/e2fsck | `raw/wp3/crash/summary.txt`、`crash-r{1,2,3}-{killed,verify,e2fsck}.log` | **已证（突发杀死+重启，append+逐条 fsync，3轮）**：ACK 1464/1573/1549 条→valid 1464/1573/1549，bad_at=acked+1，e2fsck rc=0。**仍非真实掉电**：宿主写缓存未丢弃；未覆盖覆盖写/truncate/shared mapping/并发写者/真实设备 |
| C29 | 持久化 EasyFS 双启动回归 | 既有 `tools/oscomp/test_persistent_fs.sh`；wp3 最终内核；QEMU_SMP=2 | 已执行并通过（`raw/wp3/persistent/`：blank/write/verify/readonly 四阶段） | `KERNEL=... QEMU_SMP=2 bash tools/oscomp/test_persistent_fs.sh riscv64 <logdir>` | `raw/wp3/persistent/run.log` 与 `riscv64-{blank,write,verify,readonly}.log` | **已证（既有回归通过）**；归工程/兼容性质量，不证明性能创新 |

## D. 未完成 / 停止门说明（对应计划书）

| 计划书项 | 状态 | 说明 |
|---|---|---|
| WP0 冻结基线/证据账本/高风险文档修正/统计口径 | **完成** | 本目录 `WP0_baseline.md`、本账本、`项目创新.md` 修订；原始日志见 `raw/` |
| WP1 机制语义、消融、等待分解、不变量测试 | **基本完成**（代码/文档/宿主测试） | `mechanism_invariants.md`；三个消融 bit；9 类直方图+计数；宿主 LWW/配额/代际/消融边界测试；QEMU 压力计数 |
| WP1 观测开关开销测量 | **部分完成** | `results/observation_overhead.md`（A1 on/off 3轮）+ `results/stats0/`（敏感性）；样本小/噪声大，不称“低开销”，不报精确上界；开关可关闭且主结论稳健 |
| WP2A QEMU 对照（五组各10轮正式扩样） | **正式样本量 QEMU 扩样（仍为负结果）** | A0/A4/A1/A2/A3 各10轮，n=1377/1465/2078/1955/1947 均≥1000且p999全部可报；A1仍显著差于A4/A0；A2/A3虽个别p99略低于A1（A3 59.07 vs 63.72ms）但p50/p999/吞吐更差或同档，仍远差于A0/A4；A5/真机/掉电/LA64压力矩阵未做；前序 `a630_pre_fifo`、5轮 `fifo5round`、trial `wp2try`、失败 `wp2btry` 存档 |
| WP2B 正确性/耐久性/掉电 | 部分 | host 持久性/并发/不变量通过；掉电/强制重置未做；压测发现 inode teardown 长挂起待修（`mechanism_invariants.md` §9.7） |
| WP2C 真机弱存储 | 未做 | 无可用板卡/硬件 |
| WP3 工程贡献数据复核（−67.9% 等） | **文档整理完成；历史数据未本轮重跑** | `WP3_engineering_contributions.md`：逐子系统旧问题→新机制→前后对比→公平性→测试/提交；−67.9% 指出动态容量 vs 固定256页物理内存额度不同，只能表述“允许更多内存时收益”，不得证明 adaptive/分片同容量更优；643× 按需 ELF 标“只测首访、非完整冷启动”；旧数字均标历史/待复核 |
| WP4 相关工作表、3 张主图、2 分钟演示、答辩材料 | **文档/图表主体完成；正式录屏待做** | `related_work.md`（14 类官方来源/已有→采用→改动→证据支持 + 按证据强度排序）；`evaluation_report.md`；`demo_2min.md`；`results/charts/{critical_fsync_tail,wait_decomposition,tradeoff}.svg` 由 parser+make_charts 从原始数据自动生成；`项目创新.md` 已按 1 主候选+1 支撑+N工程收束；Q&A/录屏可在已有脚本上补演 |

> **停止/调整判断（按 §2.3 预设门，不事后改标准）**：A1 相对最强局部基线 A4/A0 的 Critical fsync p99 没有下降 15%，实际显著上升；总吞吐（后台写入进展）下降；且未通过 ≥1000 样本/组正式门槛。因此本轮**不成立“跨层分级已有收益”**，按计划书应保留负结果、弱化创新主张，定位为“候选机制 + 可验证证据设施 + 工程贡献”；在修复/解释 Ext4 全局写锁主导的 fsync 长尾前，不继续扩大功能或宣称收益。
