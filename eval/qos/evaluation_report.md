# HeXiXi OS 跨层延迟分级：评估报告（2026-12-18）

> 本报告按 `D:/workspace/core/计划书.md` 的证据结构撰写，所有数字可由 `eval/qos/raw/` 原始日志与 `eval/qos/results/` 自动汇总复核。**核心结论：候选跨层延迟分级机制在当前实现（Ext4 全局 `write_lock`）下没有端到端收益，实测为负；本轮真正获得可重复正结果的是 SleepMutex FIFO 公平性修复与可验证观测/语义设施。**

- 基线提交：`feat/fs-io-class` @ `6cc0d88d`
- 机制改造：`a630a571`（LWW owner、消融、等待分解、计数）
- 锁公平性修复：`25da1ad7`（FIFO ticket SleepMutex）
- H1 观测探针：`fefb1d96`（当前代码 HEAD 对应；H2 临时改动已回退，未进入最终代码）
- 证据包提交：`7befca8e` → `f4cfc237` → `6449e480` → `37781b67` → `90adafb5` → 本报告所在提交
- 证据主索引：`evidence_ledger.md`、`WP0_baseline.md`、`mechanism_model_v2.md`、`mechanism_invariants.md`、`WP2_fifo_mutex.md`、`WP2_H2_sleep_handoff.md`

## 1. 问题与目标

HeXiXi OS 面向 1～4 核、128 MiB～1 GiB、弱存储的轻量边缘/终端设备。主创新候选为“线程级 I/O 延迟分类”：用线程调度属性表达关键性，让同一 `IoClass`（Critical/Normal/Background）语义从 CPU 调度进入块设备软件队列、脏页预算/回写与 fsync 预约，并内建可关闭观测和逐层消融以检验收益来源。支撑候选为“逐页脏页 owner class + Critical 预留 + 同 inode fsync 前台优先”。

计划书预设决策门（公开可复核，不可看到结果后修改）：相对最强局部基线，完整链路 Critical fsync p99/p999 至少一个尾部分位改善 ≥15%，总吞吐下降 ≤10%，Background 持续进展，无正确性失败；否则按负结果调整主张。

## 2. 实验环境与方法

| 项 | 值 |
|---|---|
| 宿主 | WSL2 Ubuntu 24.04，Linux 6.18.33.2-microsoft-standard-WSL2，x86_64，8 逻辑 CPU，15.6 GiB RAM |
| 编译器/工具 | rustc 1.64.0-nightly (nightly-2022-08-05)，stable（宿主测试），1.98.1（LA64 构建用）；riscv64-linux-gnu-gcc 13.3.0；mke2fs/e2fsck 1.47.0 |
| QEMU | RV64 8.2.2（本轮全部性能/QEMU 矩阵结果）；LA64 10.1.0 本轮仅做构建与 `vfs_abi`(SMP=2) 回归（见 §3），未跑 LA64 压力矩阵 |
| 基线内核 | SMP=1 构建，sha256 `25a4a591…72d47`（1,678,976 bytes） |
| WP1/FIFO 内核 | SMP=1，FIFO 修正版 sha256 `050a0064…b3d88c`（1,683,208 bytes） |
| H1/WP3 内核 | SMP=1，sha256 `73e9e5a6…40d7be`（1,683,240 bytes，含 H1 观测；当前 HEAD） |
| H2/wp4 内核 | sha256 `420dca7c…7d09ac`（临时，已回退） |
| 压力负载 | `experiments/qos_pressure.c`：Critical 线程 `SCHED_OTHER+latency_nice=-20`（约每 20ms 写 256B+fsync 独立小文件）；Normal 约每 50ms 写+fsync；1 个 Background 线程 `SCHED_BATCH` 覆盖写 72 MiB 后台文件。三者使用分离 inode（同 inode fsync 会按语义刷整个 inode，校准中出现单次 68s，故主实验分离 inode） |
| QEMU 参数 | `-machine virt -smp 2 -m 256M -drive ...,throttling.bps-write=2097152`（写限速 2 MiB/s）；warmup 1500ms + 测量 5000ms |
| 轮次 | 最终矩阵 **A0/A4/A1/A2/A3 各 10 轮**交错（5 轮中间结果存档 `results/fifo5round/`）；H1/H2/stats0 各 3 轮交错；原始样本逐条保留 |
| 统计 | 精确 nearest-rank 分位数；95% CI 为 pooled bootstrap（2000次，seed 20261218）；直方图为 2 的幂桶下界估计，只用于机制归因，不当主指标；异常值不剔除 |

**工作负载公平性说明**：早期 24MiB 后台工作量（`results/calib24/`）小于全局 dirty 预算 64MiB，A0/A4 未触发全局节流，不是公平主比较；主矩阵改用 72MiB 使 A0/A4/A1 均进入同一 dirty 预算/压力区。主矩阵使用分离 inode，故不检验同 inode fsync 前台优先（H4 未做）。

## 3. 正确性与回归

- 基线干净 worktree 重建：`cargo test -p hx-sched` 29 项、`hx-sync` 13 项通过；宿主 `test_ext4.sh` 通过；RV64 QEMU `fs_latency`、`sched_policy`、`sched_advanced`、`vfs_abi`(SMP=2)、`basic_abi` 通过（`raw/baseline-6cc0d88d/`）。
- WP1 改造（`a630a571`）后同样全部通过（`raw/wp1/`）；新增宿主不变量测试：LWW owner 迁移/清脏清除、三类配额与 Background→Normal→Critical 驱逐、回写窗口代际校验、消融边界/全局预算回退、旧 `/proc` 字段兼容。
- FIFO 修正（`25da1ad7`）后同样全部通过（`raw/wp2/`）；另构建 SMP+`LOCKDEP=1` 内核并在 QEMU 跑 `vfs_abi`、`sched_advanced`、`fs_latency` 通过（`raw/wp2/lockdep_*`）。
- H1 观测探针（`fefb1d96`）后全部通过（`raw/wp3/`）。
- H2 内核 wp4 仅跑压力 trial（`raw/wp4/`、`results/h2try/`）；临时实现已回退，非最终代码。
- **追加 RV64 回归批量（wp3 最终内核，2026-12-19）**：`test_wait_events_host.sh`、`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_overlay_fs.sh`、`test_sched_affinity.sh`、`test_smp.sh`、`test_pipe_wait.sh`、`test_elf_demand.sh`、`test_page_cache_reclaim.sh` 全部 exit 0（`raw/wp3/regress/*.log`）。`test_exec_files_host.sh` 编译失败（测试引用已不存在的 `files::ExecFiles`，属 process-lifecycle 待移植/既有测试陈旧项，与本轮改动无关，不作为通过项）。
- **持久化附加回归（wp3 最终内核）**：`test_persistent_fs.sh riscv64`（QEMU_SMP=2）通过（`raw/wp3/persistent/`，四阶段 blank/write/verify/readonly 日志与 `run.log`）。
- **fsync 强制杀死+重启验证（2026-12-19）**：`WP2B_durability.md`，3/3 PASS（1464/1573/1549 条已 ACK 512B 记录在 SIGKILL QEMU 后重启全部有效且连续，e2fsck rc=0，杀后未 ACK 记录可缺失）。**注意：host 写缓存未丢弃，不等同真实掉电**；仅覆盖 append+逐条 fsync 单配置。
- **LA64 本轮验证**：`make kernel-la`（1.98.1，含 FIFO SleepMutex + H1 观测 + LWW/QoS 代码）构建通过（sha256 `eb337f26…4d519`，`raw/wp3-la/build-la.log`）；QEMU 10.1.0 SMP=2 `test_vfs_abi.sh loongarch64` 通过（含 `/proc/io_qos`、`/proc/fs_latency` 旧字段与新 sched ABI 检查，`raw/wp3-la/vfs_abi_la.qemu.log`）。`test_fs_latency.sh` 的 LA64 交叉 gcc 未安装，无法跑该 LA64 测试；**LA64 压力矩阵未跑**，性能/负结果结论仍只在 RV64 QEMU 成立。
- 未完成：真实掉电/强制重置持久性（仅宿主 ext4 重挂载、正常关机与 QEMU 正常退出）；LA64 压力矩阵/性能复跑；真实 SD/eMMC 真机；同 inode fsync 前台优先；A5 显式 ioprio 对照。

## 4. 主要实验结果

### 4.1 第一轮（`a630a571`）：直接对照为负

同协议 72MiB 5轮（`results/a630_pre_fifo/matrix_summary.md`）：A1 Critical fsync p50/p99 = 103.15/951.99 ms，A4 = 46.28/276.56 ms，A0 = 29.09/270.95 ms；A1 后台吞吐 9.25 MiB/s、最长无进展 1.84s，A0/A4 约 13.2–13.3 MiB/s、0.35–0.45s。A2/A3（仅 dirty 开）仍远差于 A0/A4。**完整链路明显更差，未达任何收益门。**

### 4.2 FIFO SleepMutex 修复（`25da1ad7`）：绝对延迟大幅下降

发现 `SleepMutex` 原 try-acquire+wake_one 允许后台回写循环在被唤醒的 Critical fsync 运行前再次抢锁（barging），Ext4 全局 `write_lock` 上造成饥饿。改 FIFO ticket lock（取票、按 serving 进入、释放 wake_all 交接；try_lock 不插队；lock_interruptible 最终返回 EINTR）。正式扩样 10 轮 + A2/A3 3 轮矩阵（`results/matrix_summary.md`；5 轮中间结果见 `results/fifo5round/`）：

| 组 | mask | 轮数 | Critical n | fsync p50 ms [95%CI] | p99 ms [95%CI] | p999 ms* | max ms | 后台 MiB/s | 后台最长无进展 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 全关 | 7 | 10 | 1377 | 9.41 [8.98,9.75] | 22.53 [21.81,24.21] | 113.06 | 115.8 | 13.27 | 352 |
| A4 去 dirty | 4 | 10 | 1465 | 10.43 [10.17,10.69] | 24.01 [22.94,24.76] | 37.19 | 48.4 | 13.28 | 355 |
| A1 完整 | 0 | 10 | 2078 | **15.42 [15.04,15.81]** | **63.72 [54.68,66.70]** | **200.03** | 1689.0 | **8.80** | 3008 |
| A2 去 CPU 提示 | 1 | 10 | 1955 | 13.48 [13.16,13.76] | 69.86 [66.86,119.13] | 748.83 | 811.0 | 9.48 | 2861 |
| A3 去块层 | 2 | 10 | 1947 | 15.02 [14.67,15.40] | 59.07 [55.43,62.57] | 1081.88 | 1144.0 | 9.77 | 5405 |

（*五组 n 均≥1000，按预注册全部可报 p999。A1 有一个 1.69s 离群 max，不剔除也不影响 p99/p999 结论。）

修复前后 5 轮同协议：A1 p50 103.15→18.81 ms（−81.8%）、p99 951.99→64.02 ms（−93.3%）；A4 p50 46.28→13.89、A0 29.09→11.68 ms（`results/a630_pre_fifo/` vs `results/fifo5round/`）。**正式 10 轮扩样仍为负：相对最强局部基线 A4，A1 p50 高约 47.8%、p99 高约 165.4%、p999 高约 438%；相对 A0 p50 +63.8%、p99 +182.8%；后台吞吐 −33.7%（8.80 vs 13.28），最长无进展约 8.5 倍；A2/A3（10轮）p50 13.48/15.02ms、p99 69.86/59.07ms、p999 748.83/1081.88ms，仍差于 A0/A4（A3 p99 略低于 A1 但仍显著高于 A4，且 p50/p999 更差）。** 五组均达每组≥1000 样本/≥5 轮门槛（n=1377/1465/2078/1955/1947）。仍无真机/掉电/LA64 压力矩阵，故属 QEMU 正式扩样证据。

### 4.3 H1 归因（`fefb1d96`）：v2 模型预测通过

在 FIFO 内核上加 `Ext4Storage::lock_write()` 按任务 IoClass 记录 `ext4_write_lock_{background,normal,critical}` 等待直方图；A0/A4/A1 各 3 轮（`results/h1_lock_wait_summary.md`）：

| 观测（3轮合并） | A0 | A4 | A1 |
|---|---:|---:|---:|
| Critical write_lock 等待均值 | 4.96 ms | 7.01 ms | **10.96 ms** |
| Critical 等待 p99 桶下界 | 8.4 ms | 16.8 ms | **33.6 ms** |
| Background 等待均值 | 1.99 ms | 2.47 ms | **5.81 ms** |
| Normal 等待均值 | 4.24 ms | 6.55 ms | **7.58 ms** |
| `fsync_own_writeback` 均值（全部任务） | 6.81 ms | 10.00 ms | **16.56 ms** |
| `block_software_queue` 均值 | 0.035 ms | 0.036 ms | 0.038 ms |
| `block_device_service` 均值 | 0.222 ms | 0.247 ms | 0.471 ms |
| `dirty_throttle` 次数（3轮合计） | 376 | 206 | **21868** |

结论：剩余差异主因确实是 Ext4 全局 `write_lock` 等待（被 Background 自限流的同步 Ext4 事务放大），不是块软件队列；v2 模型在未见观测上预测正确，得到可操作归因。

### 4.4 H2（已回退）：睡眠 handoff 大幅改善但未过收益门

按 v2 H2 预注册，临时将 Background 超限改为真正 wait-queue park、worker 刷脏（wp4 内核），A0/A4/A1 各 3 轮（`results/h2try/matrix_summary.md`、`WP2_H2_sleep_handoff.md`）：

| 组 | Critical n | fsync p50 | fsync p99 | 后台 MiB/s |
|---|---:|---:|---:|---:|
| A0 | 352 | 11.00 ms | 20.85 ms | 13.27 |
| A4 | 477 | 11.20 ms | 21.48 ms | 13.25 |
| A1 | 703 | **12.95 ms** | **25.37 ms** | **3.57** |

相对 FIFO A1 p50 −31%、p99 −60%（方向符合模型）；但相对 A4/A0 仍 p50 +16–18%、p99 +18–22%，**未达尾部分位改善 ≥15%**；后台吞吐 −73%，**远超 ≤10% 门**。判定失败，已 `git checkout` 回退，未进入最终代码。剩余差异已从锁等待（H2 后 Critical write_lock 等待约 6.5ms 与 A0/A4 同档）转向调度/设备/flush 小项；继续堆功能收益不足，按计划书停止扩展。

### 4.5 观测采样开销（WP1 遗留项，部分完成）

`results/observation_overhead.md`：在 A1 压力下用 `/proc/sys/kernel/sched_latency_stats` 切换采样，3 轮 on/off 交替：Critical fsync p50 +9.1%、p90 +17.2%、p99 +2.0%、max −15.6%、后台吞吐 −6.5%、Normal p50 +11.2%；off 时 `block_queue` 累计计数冻结（240→243 仅初始化期间），on 最终 7400。另跑 3 轮 **stats off 矩阵**（`results/stats0/matrix_summary.md`）：A1 p50/p99=19.71/64.50 ms vs 采样 on 最终矩阵 18.81/64.02 ms（方向不一致）；A4 off 13.43/22.51 vs on 13.89/24.76；A0 off 10.22/23.78 vs on 11.68/24.21。**A1 仍显著差于 A4/A0，主结论对采样状态稳健。** 因样本小/宿主噪声，本轮既不声称精确开销上界，也继续不引用“低开销”作为已证结论；只确认开关可关闭且不改变结论。

### 4.6 强制杀死 QEMU 后 fsync 持久性（WP2B 部分完成）

`WP2B_durability.md` / `raw/wp3/crash/`：guest 每条 512B 记录（magic/seq/payload/CRC）append 后 `fsync`，仅 fsync 返回成功后打印 `CRASH_ACK seq=N`；host 以 `timeout -s KILL 8s` 强制杀死 QEMU，再在同一 raw 盘上重启校验，同时对副本跑 `e2fsck -fy`。3 轮结果：ACK 条数/重启校验 valid = 1464/1464、1573/1573、1549/1549，e2fsck rc 均 0，verify rc 均 0，**所有已 ACK 记录无丢失/无校验损坏**；紧接最后 ACK 的下一条未 ACK 记录不保证存在（符合承诺边界）。**边界：SIGKILL QEMU 仍保留宿主页缓存，未做丢弃未持久写缓存的真实掉电/故障注入；仅 append+单配置，未覆盖覆盖写/truncate/shared mapping/并发写者。因此只算“突发杀死+重启”已证，真实掉电持久性仍标未证。**

## 5. 机制模型 v2（负结果修订）

v1 隐含“class 优先级叠加即降尾延迟”被证伪；v2（`mechanism_model_v2.md`）显式建模：

```
T_fsync ≈ W_res(inode预约) + W_write_lock(Ext4全局事务锁 FIFO) + T_own_ext4
          + W_block_sw + W_dev + W_flush + W_cpu
```

- `SleepMutex` barging 让 `W_write_lock` 从 FIFO 有界等待退化；`25da1ad7` 修正后绝对延迟大降。
- Dirty 开启使 Background 自限流在用户线程上下文同步执行 Ext4 事务（A1 `dirty_throttle_background` ~6170 次/轮 vs A4 29），增加 `write_lock` 到达率/队列，是 FIFO 后 A1 仍差于 A4/A0 的主因（H1 证实）。
- H2 移除大部分锁竞争后 Critical 仍不优于 A4/A0且吞吐代价巨大 → 仅靠当前结构的 class 预留/回写协调不足以证明候选价值；若继续研究需从根上分片/去除 Ext4 全局事务锁或找到不牺牲吞吐的新协调机制，而非继续调优先级。

## 6. 权衡、局限与未完成项

- **权衡**：A1 相比 A4/A0 无尾延迟收益，反而更慢；H2 把 A1 p99 降到 25.37ms（接近但仍高于 A4 21.48ms），代价是后台用户吞吐降至 3.57 MiB/s（−73%）。不能以牺牲后台进展/吞吐换分位数。
- **唯一强正结果**：FIFO ticket SleepMutex 工程/公平性修复（A1 p99 −93.3%、全组绝对延迟下降），有同协议前后数据与全套回归（含 SMP+LOCKDEP QEMU）。
- **机制语义/方法正结果**：LWW owner、配额/代际不变量、消融 bit、9+3 类等待分解、H1 per-class Ext4 lock 等待探针；H1 证实 v2 预测。
- **负结果/已回退**：A1 完整链路收益未证且为负；wp2btry 忙让出失败；H2 睡眠 handoff 失败；旧 24MiB 校准不公平仅存档。
- **未完成**：真机弱存储、掉电注入、LA64 压力矩阵（仅构建+`vfs_abi` QEMU 回归通过，见§3）、同 inode fsync 前台优先、A5 ioprio、旧页缓存/低内存/ELF 性能数字复核（已标历史待复核）、观测开销正式统计。
- **已发现待修问题**：后台大文件 inode 最后引用由用户线程 close 触发同步刷脏与 worker 并发时退出可能长时间不返回（压测 teardown 现象；实验 harness 通过 main 持 fd + 结束 unlink 规避；根因/是否存在于基线未定）。

## 7. 结论与对外口径

1. **不能说**：跨层延迟分级已降低 Critical fsync 尾延迟/提供完整 QoS 保证；也不能拿 FIFO 修复前后 93% 的绝对改善当成跨层机制收益。
2. **可以说**：实现了线程级 I/O 分类、LWW 脏页 owner、Critical 预留与回写预约、可关闭观测/逐层消融；发现并修复 SleepMutex barging 公平性缺陷（同协议 QEMU p99 显著改善，SMP+LOCKDEP 回归通过）；构建了可复核证据包，并如实报告跨层机制在当前 Ext4 全局写锁实现下的负结果与机制模型 v2（H1 预测通过，H2 失败回退）。
3. **主创新定位**：由原“跨层类感知延迟控制候选”降级为“条件性/负机制研究 + 工程贡献（FIFO 锁公平性、LWW 语义、可观测与消融方法）”。若未来要恢复创新主张，须按计划书门槛在修正根因（分片/去除全局事务锁或新协调机制）后重新通过预注册实验，并补真机/掉电/LA64/≥1000×≥5 轮证据。

## 8. 复跑与产物索引

- 一键复跑：`README.md` §一键复跑（宿主测试、内核构建、QEMU 回归、压力矩阵、parser/图表）。
- 证据账本：`evidence_ledger.md`（C1–C23、WP0/WP1/WP2/WP3/WP4 状态）。
- 语义与不变量：`mechanism_invariants.md`；模型：`mechanism_model_v2.md`；相关工作：`related_work.md`；工程贡献：`WP3_engineering_contributions.md`；演示：`demo_2min.md`。
- 原始日志：`raw/baseline-6cc0d88d/`、`raw/wp1/`、`raw/wp2/`、`raw/wp2b/`、`raw/wp3/`、`raw/wp4/`、`raw/wp3-la/`、`raw/exp/`；结果：`results/matrix_summary.md`（最终 FIFO 五组各 10 轮）及 `results/a630_pre_fifo/`、`fifo5round/`、`h1/`、`h2try/`、`stats0/`、`observation_overhead.md`、`charts/*.svg`。
