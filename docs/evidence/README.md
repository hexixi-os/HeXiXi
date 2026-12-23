# `docs/evidence/` — 跨层延迟分级证据包（2026-12-18 执行稿）

> **阶段说明**：本文是 2026-12-18 的 QoS 执行台账，保留当时的文件导航和口径，不包含随后完成的 Ext4 事务 worker J0–J4 与 ProcessLifecycle 移植。文中的“尚未实施/已回退”等状态是阶段状态，不能直接当作当前代码状态。请先读[项目总总结](PROJECT_SUMMARY.md)、[最终参赛文档](../../submission/README.md)及对应专题报告；同一数字的口径以最新被评提交的证据为准。

本目录按 `D:/workspace/core/计划书.md` 的优先级建立，绑定：
- 基线代码：`feat/fs-io-class` @ `6cc0d88d9a99484434fb81464dd546015cc7b5ac`
- WP1 机制改造：`a630a57158b0648f816caa2b020ea3e0d1c27305`
- WP2 续篇 SleepMutex FIFO 修正：`25da1ad781359363fa48ff810bb5ae730361ad1c`
- 证据/数据提交：本目录所在提交（`git log -1 -- docs/evidence`）

## 目录

| 路径 | 内容 |
|---|---|
| `WP0_baseline.md` | 基线冻结：环境、提交、构建命令/hash、实际重跑的回归、文档修订清单、统计口径与预注册门槛 |
| `WP2_fifo_mutex.md` | 负结果归因续篇：Ext4 write_lock 的 SleepMutex 抢锁饥饿定位、FIFO ticket 修正、同协议前后对比与失败 handoff 记录 |
| `WP2_H2_sleep_handoff.md` | H2 验证（已回退的失败尝试）：Background 超限后真正 park 由 worker 刷脏；A1 p50 18.81→12.95ms、p99 64.02→25.37ms，但仍输 A4/A0 且后台吞吐 −73%，未过预注册门 |
| `WP2B_durability.md` | WP2B 持久性：强制 SIGKILL QEMU+重启校验 3/3 通过（所有已 ACK 的 fsync 记录有效）；明确非真实掉电（宿主缓存未丢弃）与覆盖边界 |
| `WP2B_powerloss_sim.md` | **重要更新**：LD_PRELOAD 易失写缓存故障注入（真正丢弃未 FLUSH 写）发现既有 fsync/FLUSH 持久性缺陷：wp3 2/16 FAIL、基线 1/8 FAIL；修复尝试 v1/v2 未合入；`WP2B_durability.md` 的乐观结论作废 |
| `A5_ioprio_scope.md` | A5 范围核查：内核无 ioprio_set/get（QEMU 返回 ENOSYS），未做接口对照，不宣称统一接口更优 |
| `H4_same_inode.md` | H4 同 inode fsync/msync 前台优先独立 bit3 实验：full p99 1833.75ms vs priooff 176.28ms → 失败/尾变差 |
| `WP3_la64_pressure.md` | LA64 压力 3 轮 pilot（Rust user_lib 负载）：A1 p50/p99 16.76/44.70ms 仍差于 A0 9.20/15.60、A4 前两轮；方向一致负结果 |
| `mechanism_model_v2.md` | **根据负结果修订的机制模型 v2**：v1 假设、证伪证据、锁队列/自限流反馈因果模型、H1–H4 可证伪预测与预注册门槛 |
| `evaluation_report.md` | **评估报告**（问题、方法、对照、结果、权衡、局限、结论、DoD 对照） |
| `related_work.md` | WP4 相关工作对照表与引用（EEVDF/CBS/RT/cgroup/ioprio/BFQ/mq-deadline/dirty writeback/页缓存/Buddy/SLUB/CoW/blk-mq/Lockdep 等） |
| `WP3_engineering_contributions.md` | WP3 工程贡献表：旧问题→新机制→前后数据→基线公平性→测试/提交；含 −67.9% 等敏感数字口径复核 |
| `demo_2min.md` | WP4 两分钟演示脚本（现场短跑命令、时间线、口播、失败退回预录数据） |
| `evidence_ledger.md` | “声明 → 位置 → 代码 → 实现状态 → 测试/脚本 → 原始日志 → 结论”账本（WP0 主产物） |
| `mechanism_invariants.md` | 机制语义、不变量、正反用例、消融开关边界、等待分解定义、已知边界（WP1） |
| `experiments/qos_pressure.c` | RV64 QEMU 压力负载：Critical（latency_nice=-20）/Normal/N 个 Background（SCHED_BATCH），写小记录+fsync 与 24–72 MiB 后台写 |
| `experiments/run_pressure.sh` | 编译 guest、生成 128 MiB EXT4 镜像、启动带 `throttling.bps-write` 的 QEMU 一轮、校验退出 |
| `experiments/run_matrix.sh` | 交错轮次 A0/A4/A1 矩阵入口（参数化） |
| `experiments/parse_experiments.py` | 从 QEMU 原始日志解析 raw samples → CSV/JSON/Markdown；精确分位数与 bootstrap CI |
| `raw/baseline-6cc0d88d/` | 基线提交的宿主/ QEMU 原始日志、环境快照、内核 sha256 |
| `raw/wp1/` | `a630a571` 构建日志（SMP=1 RV64 内核 sha256 `82b3…a72f`）与改造后回归 QEMU 日志 |
| `raw/exp/` | 压力矩阵每个 QEMU 轮的完整串口日志（含原始样本、`/proc` 前后快照）；`matrix.log`/`matrix72.log` 为调度日志 |
| `results/matrix_summary.md` | **最终（`25da1ad7` FIFO 内核，同全局 dirty 预算 72 MiB）** 矩阵自动汇总：分组分位数、CI、逐轮值、机制计数 |
| `results/matrix_runs.csv` / `matrix_samples.csv` / `matrix_summary.json` | 机器可读的逐轮指标 / 原始样本 / 分组汇总 |
| `results/a630_pre_fifo/` | FIFO 修正前的 `a630a571` 同协议矩阵（用于前后对比，保留原汇总/图表） |
| `results/wp2try/`、`results/wp2btry/` | FIFO 修正 3 轮 trial 与失败 handoff 尝试的中间结果（负证据） |
| `results/h1_lock_wait_summary.md`、`results/h1/` | **H1 验证结果**：WP3 内核（`fefb1d96`）按 class 记录 Ext4 `write_lock` 等待；A0/A4/A1 各 3 轮，确认 A1 > A4 > A0 的锁等待排序，v2 模型 H1 预测通过 |
| `results/h2try/`、`raw/exp/h2try-*`、`raw/wp4/` | **H2 验证结果**：wp4 内核（`420dca7c…7d09ac`）临时实现睡眠 handoff；A1 p99 64.02→25.37ms 但仍差于 A4 21.48/A0 20.85，后台吞吐 3.57 vs 13.25 MiB/s，未过门并已回退代码 |
| `results/observation_overhead.md`、`results/stats0/`、`raw/exp/overhead-*`、`raw/exp/stats0-*` | WP1 观测开销：A1 采样 on/off 3 轮交替 + stats off 敏感性矩阵；主结论稳健，不称“低开销” |
| `experiments/analyze_overhead.py`、`analyze_h1_locks.py` | H1 与采样开销自动汇总脚本 |
| `experiments/analyze_h1_locks.py` | 从 h1-* 原始日志聚合 write_lock 等待均值/桶下界/分解指标并生成 H1 汇总 |
| `results/calib24/` | 早期 24 MiB 工作量校准结果（后台未触及 64 MiB 全局预算，**不是公平主比较**，保留用于说明校准过程） |

## 一键复跑（在 WSL 仓库内）

```bash
cd ~/wt/wt-fs-io-class
export PATH="$HOME/.cargo/bin:$PATH"

# 1) 宿主不变量/回归（含新增 LWW、消融边界测试）
cargo test -p hx-sched
cargo test -p hx-sync
bash tools/oscomp/test_ext4.sh

# 2) 构建带 oscomp_runner+smp 的 RV64 内核（当前 HEAD 含 WP1 + FIFO SleepMutex）
mkdir -p ~/wt/qos-eval/wp2
make all SMP=1 KERNEL_OUT=~/wt/qos-eval/wp2/kernel-rv-smp

# 3) QEMU 回归（示例）
KERNEL=~/wt/qos-eval/wp2/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_fs_latency.sh
KERNEL=~/wt/qos-eval/wp2/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_sched_policy.sh
KERNEL=~/wt/qos-eval/wp2/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_sched_advanced.sh
KERNEL=~/wt/qos-eval/wp2/kernel-rv-smp bash tools/oscomp/test_vfs_abi.sh riscv64
KERNEL=~/wt/qos-eval/wp2/kernel-rv-smp bash tools/oscomp/test_basic_abi.sh

# 4) 压力矩阵 + 自动汇总（RV64 QEMU，SMP=2，256 MiB，盘写限速 2 MiB/s，5 轮交错，每轮 1.5s 预热+5s 测量）
KERNEL=~/wt/qos-eval/wp2/kernel-rv-smp bash docs/evidence/experiments/run_matrix.sh wp2final 5 72 1500 5000 1 20000 256M 2 2097152
python3 docs/evidence/experiments/parse_experiments.py docs/evidence/raw/exp docs/evidence/results --prefix wp2final-
python3 docs/evidence/experiments/make_charts.py
```

注意：`run_pressure.sh` 通过 `/qos_config` 文件传参（`oscomp_runner` 不传递自定义 argv）。每轮结束后程序 `unlink` 后台文件并显式清理，避免 72 MiB 脏页在 teardown 阶段经限速盘刷出导致测量外的长尾；详见 `mechanism_invariants.md` §9。

## 最重要的结论（如实）

- **机制可检验性通过**：三个消融 bit 真正切换对应层；LWW owner 计数、配额/预留、回写代际、消融边界有宿主断言；新增等待分解/预约/限流/回写顺序计数在 QEMU 压力下非零变化；基线与改造后回归通过。
- **已修复的工程问题**：`25da1ad7` 把 `SleepMutex` 改为 FIFO ticket lock，消除 Ext4 全局 `write_lock` 上后台回写循环抢锁造成的 Critical fsync 饥饿。同协议下 A1 p50 103.15→18.81 ms（−81.8%）、p99 951.99→64.02 ms（−93.3%）；A4/A0 p50 也分别降到 13.89/11.68 ms。详见 `WP2_fifo_mutex.md`。
- **收益仍未证，正式 QEMU 扩样仍是负结果**：FIFO 后 10 轮交错（`results/matrix_summary.md`）：A1 Critical fsync p50/p99/p999 = **15.42/63.72/200.03 ms**（n=2078），仍显著差于最强局部基线 A4 10.43/24.01/37.19 ms（n=1465）与 A0 9.41/22.53/113.06 ms（n=1377）；A1 后台吞吐 8.80 vs A4/A0 13.28/13.27 MiB/s，后台最长无进展 3.01s vs 0.36s。同次 A2（去CPU提示）p50/p99/p999=13.48/69.86/748.83ms、A3（去块层）=15.02/59.07/1081.88ms，均远差于 A0/A4，提示 dirty 分桶层开启与剩余代价同现。剩余首要边界仍是 `Ext4Storage::write_lock` 串行化下的后台自限流同步事务开销；跨层优先级不能绕过。5 轮原始结果存档 `results/fifo5round/`。
- 样本门槛：**A0/A4/A1/A2/A3 均已各跑 10 轮**，n=1377/1465/2078/1955/1947（均 ≥1000，p999 全部可报）；A5 未实现（范围核查）；真机未做。RV64 正式扩样已完成，LA64 为 3 轮 pilot。
- 未完成/新发现：真机弱存储、真实设备掉电；A5 实现未做；观测开销只初测；**WP2B 易失写缓存注入发现既有 fsync ACK 后持久性缺陷（wp3 2/16、基线 1/8 FAIL），修复尝试因回归/严重停顿未合入**；H4 独立前台优先失败（尾变差）；旧页缓存/低内存/ELF 已重采当前侧但旧优化前基线未重建。另：wp2btry 忙让出导致严重退化，已回退。
- **v2 模型**：见 `mechanism_model_v2.md`。核心更新是显式建模 Ext4 `write_lock` FIFO 排队与 Background 自限流的同步事务放大（10轮正式矩阵 A1 `dirty_throttle_background` 平均约7158次/轮 vs A4约40次；块软件排队仅约35–58µs均值，不解释毫秒级尾部）。H1已证实归因，H2失败回退；不得把 FIFO 修复的绝对改善当作跨层机制收益。
- **H1 已验证（模型做出正确预测）**：FIFO 内核上仅增加观测 `fefb1d96`，A0/A4/A1 各3轮：Critical 的 Ext4 write_lock 等待均值 A1 10.96 ms > A4 7.01 ms > A0 4.96 ms；p99 桶下界 33.6 > 16.8 > 8.4 ms；`fsync_own_writeback` 16.56 > 10.00 > 6.81 ms；块软件排队三组均 35–38 µs；`dirty_throttle` 次数 A1 21868 vs A4 206/A0 376。v2 的“锁等待是剩余差异主因、块软件队列不是”预测成立。H2 修复尚未实施，收益仍未证。
- **H2 已验证但未过收益门（已回退）**：睡眠 handoff 内核 wp4 上 A0/A4/A1 各 3 轮：A1 Critical fsync p50/p99 = 12.95/25.37ms（相对 FIFO A1 18.81/64.02 大降，方向符合 v2），但仍差于 A4 11.20/21.48、A0 11.00/20.85，未达“至少一个尾部分位改善≥15%”；A1 后台吞吐仅 3.57 vs A4 13.25 MiB/s（−73%，远超 ≤10% 门）。按计划书 H2 判失败并已回退 `page_cache.rs` 临时修改；主创新重定位为条件性/负机制研究 + 工程贡献（FIFO 锁公平性、LWW 语义、观测与消融方法），停止继续堆功能。
- **WP1 观测开销（部分完成）**：A1 on/off 3轮交替 p50 +9.1%、p90 +17.2%、p99 +2.0%、吞吐 −6.5%，样本小/噪声大；独立 stats-off 矩阵中 A1 19.71/64.50ms 仍差于 A4 13.43/22.51、A0 10.22/23.78 → 主结论稳健。不称“低开销”，不报告精确开销上界。
- **WP3/WP4 已补**：`evaluation_report.md`、`related_work.md`、`WP3_engineering_contributions.md`、`demo_2min.md` 与 `results/charts/*.svg` 已生成；历史数字重采见 `results/historical_remeasure.md`/`results/pagecache_remeasure.md`。
- **LA64 本轮**：`make kernel-la` 构建通过（sha256 `eb337f26…4d519`）；QEMU 10.1.0 SMP=2 `vfs_abi` 通过；新增 Rust `user_lib` 负载 `qos_pressure_rs.rs`，完成 A0/A4/A1 各 3 轮 LA64 压力 pilot（`results/la64/`、`WP3_la64_pressure.md`）：A1 仍差于 A0/A4，方向一致负结果。LA64 的无 io_qos 计数、3轮 pilot 不达正式门槛。
- **追加既有回归（wp3 最终内核）**：`raw/wp3/regress/` 记录了 `test_wait_events_host.sh`、`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_overlay_fs.sh`、`test_sched_affinity.sh`、`test_smp.sh`、`test_pipe_wait.sh`、`test_elf_demand.sh`、`test_page_cache_reclaim.sh` 全部通过；`test_exec_files_host.sh` 既有编译失败（`files::ExecFiles` 缺失，process-lifecycle 待移植），不列为通过项。
- **持久化（已被新注入修正）**：`test_persistent_fs.sh` 通过；旧“强制杀死 QEMU 3/3 PASS”因宿主缓存未丢弃只算弱证据。新 `WP2B_powerloss_sim.md` 用 LD_PRELOAD 易失写缓存：wp3 2/16 FAIL（ACK1151→valid511、ACK1153→valid263）、基线 1/8 FAIL（ACK1187→valid727）→ **既有 fsync/FLUSH 持久性缺陷（未修）**；修复 v2 虽 20/20易失测试通过且5回归通过，但 wp6 A1 仅5样本、p50≈1.17s/max14.65s，已回退。**不得再声称 fsync 掉电持久已证。**
- **H4 / A5 / 历史重采**：H4 见 `H4_same_inode.md`（失败）；A5 未实现（`A5_ioprio_scope.md`）；页缓存 −67.9% 复现为 −67.8%，同容量 adaptive −16.4% 新证据，BusyBox旧239/1192→本轮150/1098/150；free_frames 257059页=1004.14MiB；ELF264帧/18扇区/7.23ms、CoW fork中位9.90ms/293帧/1页；旧643×/12.5×/509→1008.8旧delta未重建不重新认证。
