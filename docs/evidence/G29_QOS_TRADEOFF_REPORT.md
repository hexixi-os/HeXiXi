# G29：回收 QoS A1 的吞吐代价并降低 fsync 自身的元数据写放大
> **Erratum (g31, 2026-12-23):** the matrices in this report were built with a helper passing `make all SMP=2`; `os/Makefile` enables the `smp` feature only for `SMP=1`, so these were single-active-hart results despite QEMU `-smp 2`. Their internal ablations remain valid as UP data, but the SMP=2 label is withdrawn. See `G31_QOS_SMP_REPORT.md` for the corrected true-SMP matrix and root cause of the intermittent boot hang.


本报告是 g28 全矩阵之后的 QoS 优化与复测记录。目标是在保持 A1
（全开）相对 A0（全关）/A4（仅关 dirty/回写层）的 Critical `fsync`
尾延迟优势的同时，不再让 Background dirty cap 把后台写吞吐压到 A0/A4
的四分之一。所有“新结果”都在同一份修改后的 RV64 内核上做 5 轮交错
消融；旧 g28 数据保留并作为优化前快照，不做覆盖。

## 1. 修改内容

### 1.1 Background 可使用完整的非 Critical dirty 预算（56 MiB）

g28 把 Background cap 设为总 dirty 预算的 1/4（16 MiB），而总预算为
64 MiB、Critical 保留 8 MiB、Normal+Background 的非 Critical 限额为
56 MiB。前一个 1/4 限额使临界前后的后台吞吐被固定在小容量脏页缓冲上，
在 2 MiB/s 设备写限速下，5 s 测量窗口内的可交付字节被大幅截断。

现在 `background_dirty_limit() = noncritical_dirty_limit()`，即
`dirty_budget() - critical_dirty_reserve()`：64 MiB 总量下 Background
最多占 **56 MiB / 14336 pages**；Critical 的 **8 MiB / 2048 pages**
保留份额不变。Background 仍受显式 dirty cap 与 `throttle_dirty` 限制，
不是取消配额；Normal/Critical 仍可按既有优先级回收 Background 脏页。
`Dirty` 层完全消融（A0/A4）时仍走全局 64 MiB 上限与无序回写。

### 1.2 缩小 Ext4 驱逐作业的临界区粒度

`EVICT_JOB_PAGES` 从 4 页降为 **2 页**。Critical `fsync` 的
`FlushRange` 事务作业可以在两个后台 `EvictPages` 作业之间优先被选中，
因此它最多需要等当前一个较小的后台作业完成，而不是一个 4 页批量作业。
代价是后台每 4 页多一次 inode 元数据更新；不过下面的元数据省略与
更大的 Background 预算使最终吞吐仍明显高于旧内核。

### 1.3 覆盖写且 inode 元数据不变时省略 inode 表读改写

`write_file_at_locked` 与 `write_file_pages_batch_locked` 在写入数据后，
比较前后 `Inode` 的完整元数据（size、blocks/extent、sectors、flags、
link_count、uid/gid/mode、generation 等）。若数据是原位覆盖、inode
元数据完全没有变化，就不再执行 `write_inode_locked`。后者原先每次都会
读 inode 表扇区、改 256 B 并写回；对“小记录原位写 + fsync”的 Critical
路径这一冗余读改写每轮都会发生。

这个优化不改变 inode 元数据实际变化时的写回（扩展、分配 extent、truncate、
权限/大小变化仍写），也没有放宽 fsync/FLUSH 的持久化顺序。

### 1.4 新增 Ext4 事务 flush 作业等待分解

`/proc/fs_latency` 新增 `ext4_flush_job_wait`（第 14 类）。它测的是
`fsync` 提交到 `FlushRange`/`flush_all` 作业并等到缓存 flush 作业完成的
时间，**包含**该作业自身的 `fsync_own_writeback`。因此
`fsync ≈ ext4_flush_job_wait + fsync_device_flush`，而
`ext4_flush_job_wait - fsync_own_writeback` 近似给出等待事务 owner/队列
与作业切换的时间。该分解用于确认剩下的主要成本是 Ext4 单 owner 队列，
而不是块层软件排队。

### 1.5 测试

`tools/oscomp/tests/ext4_probe.rs` 的 dirty 配额断言更新为新的
`background_dirty_limit == noncritical_limit`，并把 Normal 填充页索引
范围与扩大的 Background 范围分开，避免测试页号重叠掩盖配额行为。

## 2. 验证矩阵

协议与 g28 相同，便于直接比较：RV64 QEMU SMP=2、256 MiB、virtio-blk
写限速 `2097152` B/s；warmup 1500 ms + 测量 5000 ms；Critical 约
20 ms、Normal 约 50 ms 各写 256 B 并 fsync；1 个 SCHED_BATCH Background
线程覆盖 72 MiB 文件。每轮组内顺序按 round 轮换，5 轮 × A0/A4/A1，
共 15 次，**全部 rc=0、无超时、无 panic/kfault、无样本错误**。

- 原始日志：`docs/evidence/raw/process-port/g29-qos-tradeoff/rv-final/`
- 解析结果（CSV/JSON/Markdown）：`docs/evidence/results/port-rv-g29/`
- 内核 SHA-256：`docs/evidence/raw/process-port/g29-qos-tradeoff/kernel-rv64.sha256`
- 回归日志：`docs/evidence/raw/process-port/g29-qos-tradeoff/regress/`

### 2.1 RV64 新矩阵（5 轮/组，合并原始样本）

| 组 | mask | n | Critical p50 µs [95% CI] | p90 µs | p99 µs [95% CI] | p999 µs | max µs | Normal p50 / p99 µs | 后台吞吐 MiB/s | 最长间隔 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 | 7 | 1171 | 9370.2 [9137.6, 9595.9] | 13478.9 | 20318.2 [19582.6, 21880.2] | 25019.4 | 31433.1 | 11166.8 / 23178.6 | 13.51 [13.44, 13.56] | 221.2 |
| A4 | 4 | 1177 | 9019.5 [8803.7, 9295.9] | 13738.7 | 20767.2 [19835.2, 22659.6] | 30448.5 | 32567.1 | 10837.7 / 23251.7 | 13.52 [13.38, 13.60] | 233.6 |
| **A1** | **0** | **1186** | **8510.7 [8225.0, 8724.3]** | **11837.0** | **14860.5 [13714.7, 16232.3]** | **19229.3** | **19506.1** | **10470.9 / 18075.5** | **12.12 [12.00, 12.18]** | **126.8** |

同一矩阵内 A1 相对 A0/A4：

- Critical p50：**−9.2% / −5.6%**
- Critical p99：**−26.9% / −28.4%**
- Critical p999：−23.1% / −36.8%
- Critical max：−37.9% / −40.1%
- 后台吞吐：仅 **−10.3% / −10.4%**（13.51/13.52 → 12.12 MiB/s）
- 后台最长无进展：**126.8 ms vs 221.2/233.6 ms**

### 2.2 相对 g28 的绝对变化（同为 5 轮 RV64 矩阵）

| 指标 | g28 A1 | g29 A1 | 变化 |
|---|---:|---:|---:|
| Critical fsync p50 | 11487.1 µs | **8510.7 µs** | **−25.9%** |
| Critical fsync p99 | 17983.4 µs | **14860.5 µs** | **−17.4%** |
| Critical fsync p999 | 20402.7 µs | **19229.3 µs** | −5.8% |
| Critical fsync max | 21167.9 µs | **19506.1 µs** | −7.9% |
| 后台吞吐 | 4.61 MiB/s | **12.12 MiB/s** | **+162.9%** |
| 后台吞吐相对 A0/A4 的差额 | −66.7% / −66.7% | **−10.3% / −10.4%** | 代价大幅缩小 |

同一时期 A0/A4 的绝对 p50 也因 inode 元数据省略而下降
（12.449→9.370 ms、12.245→9.020 ms），所以 A1 相对 A0/A4 的 p50
百分点变化并不大；**真正改善的是 A1 自身的绝对延迟与用更小吞吐代价
换得尾延迟**，不能把全部绝对下降都归因于某一条 QoS 策略。

### 2.3 机制与等待分解

- A1 `dirty_background_limit` 为 14336 pages（56 MiB），旧值 4096 pages
  （16 MiB）；`dirty_budget=16384`、`dirty_critical_reserve=2048` 不变。
- A1 每轮 `dirty_throttle_background` 均值 563，`dirty_throttle_normal`
  105，`dirty_throttle_critical` 0，`critical_over_budget` 0；A0/A4 均为 0。
  Background 仍会被限流；现在 Normal 也会在非 Critical 预算满时回收
  Background，而不是由 Background 先占掉 Normal 的空间。
- 四类 writeback reservation 计数在 A0/A4/A1 全部为 0，说明 Ext4 事务
  offload 路径仍不持有旧 inode writeback reservation。
- A1 回写页均值 B/N/C = 1218/130/299（旧 1886/130/301），回写页分类仍以
  Background 为主；Background 字节吞吐提高来自其 dirty 配额扩大后写入
  不再那么早阻塞，并非把 Background 改名成 Normal。
- **等待分解**（所有 fsync 的 `/proc/fs_latency` 均值，跨 5 轮汇总）：
  g29 A1 `fsync` 11.13 ms，其中 `ext4_flush_job_wait` 8.53 ms
  （包含 `fsync_own_writeback` 3.05 ms），`fsync_device_flush` 2.59 ms。
  作为对照，旧 g28 A1 的 `fsync_own_writeback` 均值为 4.88 ms，A0/A4
  为 6.39/6.48 ms；g29 A0/A1/A4 分别降到 3.22/3.05/3.27 ms。省略原位覆盖的
  inode 表读改写直接砍掉了 fsync 自身写回的大头。
  `ext4_flush_job_wait - fsync_own_writeback` 仍约 5.5 ms，这是 Ext4
  单 owner 事务队列/作业切换的剩余等待，也是下一阶段的首要优化点；
  块层软件排队均值 A1 只有 0.08 ms，块设备服务均值 0.34 ms，均不是
  毫秒级剩余等待的来源。

## 3. 功能与回归

在 g29 RV64 内核上通过：

- `tools/oscomp/test_vfs_abi.sh riscv64`：VFS ABI 全部 marker + idle exit 0
- `tools/oscomp/test_fs_latency.sh`：`fs-latency-ok`，新的第 14 类等待分解
  在 `/proc/fs_latency` 可见
- `tools/oscomp/test_page_cache_reclaim.sh`：`page-cache-reclaim-ok`
- `tools/oscomp/test_ext4.sh`：host ext4 probe 的队列、barrier、优先级、
  page-cache batch/range 持久化、dirty 配额与消融边界全部通过

## 4. LA64 同版本 pilot

同一代码修改构建 LA64 内核（构建成功），按原协议再跑 3 轮 × A0/A4/A1
共 9 次 QEMU，全部 rc=0；原始与解析在
`docs/evidence/raw/process-port/g29-qos-tradeoff/la64-final/` 和
`docs/evidence/results/port-la64-g29/`。

| 组 | n | Critical p50 µs | Critical p99 µs | 后台吞吐 MiB/s |
|---|---:|---:|---:|---:|
| A0 | 151 | 8275.6 | 21310.2 | 14.18 |
| A4 | 222 | 10985.2 | 16312.1 | 14.14 |
| A1 | 301 | **5754.0** | **12313.8** | **12.57** |

LA64 仍呈 A1 相对 A0/A4 尾延迟较低、吞吐代价约 −11.4%/−11.1% 的方向；
p50 为 5.75 ms，后台吞吐从旧 LA64 快照的 4.96 MiB/s 回升到 12.57 MiB/s。
但 LA64 仍是 3 轮、每组 n<301、p99 的 95% CI 很宽，且旧 LA64 快照的 p99
为 8.43 ms（新 pilot 为 12.31 ms），这一绝对 p99 差异不能归因于稳定改进；
因此 LA64 只作方向性 pilot，不当作正式等效结论，也不粉饰该差异。

## 5. 边界与后续

- 本轮的正式因果结论只覆盖 **RV64 5 轮交错消融**。A0/A4/A1 是整层消融，
  不能把总差异唯一归因于某一行；上述 inode 省略的收益有独立的
  `fsync_own_writeback` 计数支撑，但三项修改没有分别独立做完整矩阵。
- g29 没有重新做易失写缓存强故障注入、真机或物理掉电认证；旧 J3/J4
  强测试仍绑定旧专用内核，不能拿新矩阵替代。
- RV64 唯一正式 g29 矩阵的 15 次 QEMU 全部成功；tuning 期间的快速单轮
  （不属于正式结果）出现过一次 110 s QEMU 超时及一次慢轮，未纳入任何上表数字；
  正式 5 轮矩阵没有此类异常，因此无需替换样本。
- 后续可以把 `ext4_flush_job_wait - fsync_own_writeback` 的约 5.5 ms
  事务队列等待作为目标：在 background `EvictPages` 页边界做临界可抢占、
  或在保持 inode 元数据批写的前提下拆分 active job。当前代码已把 Background
  预算与元数据写放大收回，但没有声称 Ext4 单 owner 等待已消除。
