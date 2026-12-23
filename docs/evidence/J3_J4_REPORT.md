# Ext4 事务 worker 重构 J3/J4 交付报告（2026-12-21）

> 延续 [`J0_J1_J2_REPORT.md`](J0_J1_J2_REPORT.md)。本轮完成 J3（异步 dirty throttle /
> reservation 解耦）、J4（细粒度批写并行）、更强故障注入与 LA64 验证。
> - RV64 最终内核：`/home/rc/wt/qos-eval/j0/kernel-rv-smp`，
>   sha256 `d55ae0ca69cecfc1e96e5726ae0613bc8d050abf444bd121a3cfd08ff304f0fc`
> - LA64 最终内核：`/home/rc/wt/qos-eval/j3/kernel-la`，
>   sha256 `31ad97c73d5abf4bb4664a4f660cf4e30db1bacfbfea39a4e2e18a72a1c754a9`
>   （追加 `host_exec_files`/LA 工具链复核后的最终重建；Ext4 代码与矩阵内核相同，
>   矩阵原始内核 `91243c14…` / `6cc1931f…`）
> - 新增原始日志：`docs/evidence/raw/j3/`、`docs/evidence/raw/j3-strong/`；
>   性能矩阵：`docs/evidence/results/j3final/` 与同轮基线 `docs/evidence/results/j3base/`。

## 1. 实现内容

### J3：异步 dirty throttle，解除调用者与 reservation 的耦合

- `InodePageCache` 增加 `CacheTxnOps` 抽象（`submit_flush_range`、`submit_evict`、
  `submit_truncate`），由 `ext4/txn.rs` 的 `Ext4CacheOps` 实现。Ext4 的 page-cache
  `flush_range` / 后台回写 / `truncate_from` / `flush_dirty_batch_for` 在 offload 模式下
  只入队对应 job 并等待结果，**调用线程不再自己执行块 I/O，也不持有页缓存 writeback
  reservation**。reservation 参数仍保留给非 offload 的通用页缓存路径；Ext4 的 job 内部
  路径一律用 `reserve=false`。
- worker 内通过 TCB 的 `txn_job_active`（以及 host/boot 的 depth 计数）识别「当前正在
  执行 Ext4 job」，内部 flusher 直接写并在 `write_file_range` 入口短路，避免在单 worker
  上嵌套入队导致自锁。
- dirty 阈值按 class：Background 到 background cap、Normal 到 noncritical cap、Critical
  到全局 budget。`throttle_dirty` 在 offload 内核路径上只：检查阈值 → 唤醒后台回写
  worker → 在 `DIRTY_EVICT_WAITERS` 上等待阈值回落；不取 reservation、不持任何 Ext4
  锁、不在调用线程执行写回。worker 释放页面/截断页面后会唤醒该 WaitQueue。
  因此 dirty 配额仍严格有界（矩阵中 Background dirty 保持在 cap 内），而 Critical fsync
  不再因自己执行回写而被 Background 配额拖住。
- **并发竞态修复（强故障注入暴露）**：`Ext4Inode::truncate` 在任何 tail page 重新标脏
  或释放 job 之前先发布新的 `live_size` 与内存 inode size（失败时回滚）。此前后台
  EvictPages 与 `truncate_inode` job 之间有一个窗口：worker 先完成 truncate job 并立即
  调度下一后台回写 job，而调用 truncate 的任务尚未恢复写 `live_size`；旧 size 写回 inode
  会把已 ACK 的 truncate 回滚一次（强测试中表现为 `size` 比最后 ACK 少 512B）。修复后
  15 轮强测试截断尺寸与最后 ACK 一致。
- **元数据清理修复**：`write_inode_locked` 在 `link_count == 0` 时写非零 `i_dtime`，
  重用 inode 时清零。这样 rename-unlink 中途掉电后 e2fsck 能识别被删除/孤儿 inode；
  强测试中消除了大量“Deleted inode has zero dtime”修正（仍有少量 crash 在任一瞬间
  需要 e2fsck 做一次可恢复清理，恢复后再检查为 clean）。

### J4：worker 内批写、连续分配、多 in-flight 块 I/O

- `InodePageCache` 增加可选 `batch_flusher: Fn(&[page_idx], &[data])`；Ext4 的
  `write.rs` 新增 `write_file_pages_batch_locked`：一个 job 内最多 8 个页共享一次 inode
  加载、一次 inode-table 写回，而不是每页一次 `group_desc/inode read + inode write`。
- `Ext4CacheOps::submit_evict` 把后台 eviction 预算切成有界的 **4 页 EvictPages job**
  并异步提交整批句柄后再逐个等待；worker 可连续执行而无需每个 job 都 park/wake。
  队列公平仍允许 Critical FlushRange 在剩余 job 之间插入（单个后台 job 头阻塞上限
  被限制为 4 页），不会破坏 J2 的 fsync 优先级。
- 新增 `alloc_blocks_contiguous_locked`：为同一批 full-block 写查找连续空闲块，一次更新
  bitmap / group descriptor / superblock；数据马上全块覆盖，因此跳过原 `alloc_block_locked`
  对新块的同步清零写。扩展树/ inode 仍按既有 extent 合并逻辑插入，批量写完只写一次
  inode。
- `crates/hx-driver-core::BlockDevice` 增加 `write_blocks_batch`（默认顺序执行）；
  `VirtIOBlock` 覆写：抽出 `submit_request` / `wait_request`，把一批独立写请求全部提交到
  virtqueue 后再逐个等待完成，保持 block class/顺序号/有序 FLUSH 语义。Ext4 批数据写
  使用该接口；不支持批量或缓冲区不可直接 DMA 时自动回退旧的顺序 `write_blocks`。
- `page_cache` 增加 host/in-kernel 共用的 `dirty_matching_count` 与 batch 快照：
  `writeback_pages_batch` 仍按“先采样 generation、再拷贝、写回后再按 generation 清 dirty”
  规则，与既有 per-page `writeback_page` 一致。

## 2. 验证结果

### 宿主

- `bash tools/oscomp/test_ext4.sh`：PASS（lru / adaptive / none 均通过；J3 offload 路径和
  J4 batch flusher 被 host 的 persistence/background/fsync 测试覆盖）。
- `LOCKDEP=1 bash tools/oscomp/test_ext4.sh` PASS；`cargo test -p hx-sched`（9 + 4）与
  `hx-sync`（13）PASS（最终日志 `docs/evidence/raw/j3/regress/host_extra.log`）。
- `test_exec_files_host.sh`：**4/4 PASS**（`docs/evidence/raw/j3/followup/host_exec_files.log`）。
  复核时发现该测试依赖合并前分支的 `ExecFiles` 规划 API；已把该 API 与 `FileBinding`
  的 installed 标志、快照/容量辅助函数从参考实现恢复到当前 `task/files.rs`，保留当前
  架构的 `contains_file`/`detach_cloexec` 等接口；host 4 个 OOM/共享增长/回滚用例全部通过，
  RV64/LA64 内核重新构建并通过 followup 回归。
- 新增 J0/J1 的 host txn 测试仍全过；本次没有发现 host 侧 deadlock/queue 回归。

### QEMU RV64（最终内核 `91243c14…`）

- 扩展回归（`docs/evidence/raw/j3/regress/`）：`fs_latency`、`vfs_abi`、`basic_abi`、
  `sched_policy`、`sched_advanced`、`sched_affinity`、`page_cache_reclaim`、`fork_cow`、
  `mmap_vma`、`overlay_fs`、`pipe_wait`、`elf_demand`、`smp`、`net_abi`、
  `persistent_fs`、`host_wait_events` 全部 PASS。
- `process_fork` 在最终内核上失败于 `process_fork_abi.rs:225`（`resident` 期望 0 实为 1）；
  **同一测试在改动前基线 `/home/rc/wt/qos-eval/wp3/kernel-rv-smp` 也完全相同地失败**
  （`docs/evidence/raw/j3/regress/process_fork_base.*`），是既有 mm 回归问题，不是本轮 Ext4
  改动引入；未把它算作通过。
- `process_probe` 需要专门的 `PROCESS_PROBE=1` 诊断内核；**复核确认它不是“加一个构建
  开关”就能完成**：当前 `task/probe.rs` 仍是旧 `Mm`/`current_mm()` 接口的参考模块，
  未接入当前 `ProcessMemory` 架构，而且需要为 kernel stack/trap 分配、fork publish、
  pipe pair/install 等 5 个失败点逐个接入原子回滚与计数。普通内核 syscall 1099 未启用；
  `test_process_probe.sh` 属于合并文档列出的未移植阶段 14，详见
  `docs/MERGE_PROCESS_LIFECYCLE_20261218.md`。本轮不把它伪装成通过，也不把已有
  diagnostic feature 的空壳当成实现。
- `process_fork`/`process_probe` 的根因是独立 `feat/process-lifecycle` 分支（旧 `Mm` 接口，
  合并文档明确列 Stage 3–18 未移植）与当前 PR-43~69 `ProcessMemory` 架构的代际差异；
  完整完成需要把 Stage 3–18 移植到当前地址空间架构（不在 Ext4 事务 worker 范围，独立
  大改）。为核实并非测试本身失效，已在独立 worktree 的 `aad4270d` 参考分支上构建并
  运行两项回归：`process_fork` **PASS**、`PROCESS_PROBE=1` 的 `process_probe` **PASS**
  （日志 `docs/evidence/raw/process-lifecycle-branch/`）。这证明它们在其目标分支有效，但在
  当前 `ProcessMemory` 分支尚未移植，不能计入当前内核通过项。本轮已把可独立完成的
  `host_exec_files`、LA64 C 工具链和 C 回归补齐；这两项仍诚实列为未完成。
- 原有 J0/J1/J2 的 11 项回归在 dtime/truncate 修复前跑过一次 11/11 PASS；修复只触及
  host/inode 字段发布，最终内核另外通过了上述扩展回归、矩阵与强测试。

### 易失写缓存 （RV64 最终内核）

- 单文件顺序 append+fsync 30 轮：**30/30 PASS**，每轮 SIGKILL QEMU 后重启校验全部
  ACK 记录、e2fsck rc=0。日志：`docs/evidence/raw/j3/powerloss-30/summary.txt`。
- **更强故障注入 15/15 PASS**：`docs/evidence/raw/j3-strong/summary.txt`，每轮 8s 强杀，
  重启验证覆盖：
  1. `/ovw.bin` 256 槽原位覆盖（每写 512B 记录 fsync，ACK generation 单调）；
  2. `/conc.bin` 两个线程写同一 inode 同一 4KiB 页的不同 512B 槽并交错 fsync；
  3. `/trunc.bin` 循环 shrink/grow（ftruncate + fsync，前缀记录 CRC 校验）；
  4. `/meta/cur` 通过 tmp 写文件 fsync + rename + 目录 fsync 的原子替换。
  验证器按最后 ACK 的 op 检查所有块记录 CRC/generation，并允许未 ACK 但已落盘的下一 op；
  运行 `e2fsck -fy`，若做了可恢复清理再执行 `e2fsck -fn` 必须 clean（15/15
  `clean_after_fsck=1`）。日志记录每轮 `ovw/conc/trunc/meta` 的最末 ACK 与验证结果。
- 此外修复的 `truncate` race 正是强测试在 J3 早期暴露并驱动修复的：修复前出现「最后
  ACK 154 但 size 回退到上一 op 的 19968」和少量 e2fsck 修复，修复后 15 轮无数据回退。

### LA64

- `make kernel-la LA_KERNEL_OUT=/home/rc/wt/qos-eval/j3/kernel-la` 成功（最终 LA 内核
  `31ad97c7…`，构建日志 `docs/evidence/raw/j3/build-la.log`）。
- LA64 `vfs_abi` PASS（日志 `docs/evidence/raw/j3/la/vfs_abi.log`）。
- LA64 `persistent_fs`（SMP=1，LA 仅支持单核）写/校验/空盘/只读四阶段 PASS
  （`docs/evidence/raw/j3/la/persistent/`）。
- LA64 Ext4 事务/QoS 压力 `run_pressure_la64.sh j3la-a1 0 1500 5000 1 72 20000 1G 1 2097152`：
  PASS（`docs/evidence/raw/j3/la/j3la-a1.log`，`QOS_DONE`、idle exit 0、无 panic/kfault）：
  Critical samples=108（errors=0）、Normal=72（errors=0）、background bytes=26,017,792、
  max_gap=48.22 ms；按 raw 精确最近秩 Critical fsync p50≈6.09 ms、p99≈10.16 ms
  （max 12.09 ms），Normal p50≈10.15 ms、p99≈15.36 ms；后台折算≈4.96 MiB/s。
- **LA64 C 工具链与 C 回归已补齐**：用 apt-get 下载 Ubuntu noble 的
  `gcc-13-loongarch64-linux-gnu` / `binutils-loongarch64-linux-gnu` /
  `libc6-dev-loong64-cross` / `libgcc-13-dev-loong64-cross` 等包，解包到
  `/home/rc/wt/la64-cross/root`，通过 `/home/rc/wt/la64-cross/bin/loongarch64-linux-gnu-gcc`
  wrapper（设置 `LD_LIBRARY_PATH` 指向解出的 `root/usr/lib/x86_64-linux-gnu`）静态编译；
  已验证生成 LoongArch ELF。最终 LA 内核上 `test_fs_latency.sh` 与
  `test_page_cache_reclaim.sh`（QEMU_SMP=1）均 **rc=0 PASS**
  （`docs/evidence/raw/j3/la/fs_latency.log`、`page_cache_reclaim.log` 及对应 qemu 日志）。
  重新构建后的 LA 内核还复跑通过 `vfs_abi`、`persistent_fs`
  （`docs/evidence/raw/j3/followup/`）。因此 LA64 C 回归不再是缺口。未做物理真机/真实掉电
  （与之前范围一致）。

## 2.5 正式性能矩阵（与同时间基线交错，RV64 SMP=2、256MiB、写限 2MiB/s）

**最终内核 `j3final`（5 轮/组，完整表见 `docs/evidence/results/j3final/matrix_summary.md`）**

| 组 | mask | Critical 样本 | fsync p50 µs | p99 µs | max µs | 后台吞吐 MiB/s | 后台最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1174 | 11084.7 | 23816.2 | 34120.3 | 14.24 | 113.7 |
| A4 | 4 | 1178 | 11079.8 | 23908.6 | 25701.8 | 14.27 | 123.0 |
| A1 | 0 | 1181 | 11117.1 | 17607.0 | 20562.0 | 4.82 | 68.7 |

**同时间交错基线 `j3base`（wp3 kernel，5 轮/组，`docs/evidence/results/j3base/`）**

| 组 | mask | Critical 样本 | fsync p50 µs | p99 µs | max µs | 后台吞吐 MiB/s | 后台最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 799 | 8025.1 | 16767.4 | 27682.5 | 13.44 | 298.7 |
| A4 | 4 | 833 | 8381.6 | 15700.8 | 26984.7 | 13.40 | 251.5 |
| A1 | 0 | 984 | 10034.6 | 49926.4 | 1644877.2 | 8.81 | 2469.5 |

- A1 最终相对同时基线 A1：p50 11.12 ms vs 10.03 ms（+10.8%），p99 **17.61 ms vs
  49.93 ms（-64.7%）**，max 20.6 ms vs 1.64 s，后台最长间隔 68.7 ms vs 2469.5 ms；
  A1 与同内核 A0/A4 的 p50 基本一致（11.08–11.12 ms），p99 更低。
- 机制计数（`matrix_runs.csv` 全部 15 轮求和）：最终 A0/A4/A1 的
  `reservation_foreground_immediate/foreground_waits/background_taken/background_yields`
  四类计数 **全部为 0**；基线 A1 四类分别 2322/18/3051/1393。最终 A1 的
  `dirty_background_end` 最大 4028 页 ≤ `dirty_background_limit=4096`；A0/A4（关闭
  dirty 配额）为 16k+ 页。A1 `dirty_throttle_background` 均值 504.2/轮。
- **吞吐权衡（有意）**：A1 严格 dirty cap 下的后台吞吐 4.82 MiB/s 小于同内核 A0/A4 的
  14.2 MiB/s，也低于不限制 dirty（旧 J1/J2 版本曾越过 cap）的基线 A1 8.81 MiB/s。
  在 16MiB cap + 2MiB/s 磁盘写限下，A1 5 秒测量窗口的吞吐上界约为「初始 dirty 预算
  + 窗口内可回写数据量」，4.8 MiB/s 已接近这个物理/配额上界；这不是把旧版“超 cap
  的高吞吐”当作无退化，而是 J3 内存有界不变量 #4 的显式代价。若要求 A1 与 A0 同等
  吞吐，需要放宽 Background cap（违背设计）或继续把元数据/写放大压到接近零。

## 3. 结论与边界

- J3/J4 的代码、测试与证据均在仓库；`writeback.reserve` 计数在最终矩阵中为 0
  （Ext4 offload 路径不再使用 reservation）。
- **吞吐权衡**：J3 严格执行 Background dirty cap（旧 J1/J2 版本在快速 A1 quick 中曾
  超过 cap 到 12k+ 页），所以 Background 写入吞吐/单轮字节数低于旧版是预期且有意的
  配额修正；新 J4 的批量写/连续分配把配额内回写效率显著提高，Critical fsync p50/p99
  保持目标量级。正式矩阵与同时间基线见上表；未把严格配额下的吞吐下降伪装成无退化。
- 后续仍可有：按 inode 分片的多 worker、真正的 range reservation、磁介质真掉电与
  硬件故障注入；本轮没有把它们谎称为已完成。
