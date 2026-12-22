# 当前工作总结合集（Ext4 事务 worker + ProcessLifecycle 移植）

日期：2026-12-22  
仓库：`feat/fs-io-class` / `/home/rc/wt/wt-fs-io-class`  
当前 HEAD：`17731704 test(vfs/net/ext4): record representative cross-subsystem regressions`  
当前工作树：干净

> 本文件是项目级汇总。细节分别见：
> - [`J0_J1_J2_REPORT.md`](J0_J1_J2_REPORT.md)
> - [`J3_J4_REPORT.md`](J3_J4_REPORT.md)
> - [`PROCESS_PORT_REPORT.md`](PROCESS_PORT_REPORT.md)

---

## 1. 工作范围概览

本轮长期工作包含两条主线：

1. **Ext4 事务 worker / 持久化与 QoS 重构**：J0、J1、J2、J3、J4，以及更强故障注入、
   dtime/truncate 竞态修复、LA64 工具链与验证补齐。
2. **`feat/process-lifecycle` Stage 3–18 移植到当前 `ProcessMemory` 架构**：caller-context fork、
   共享地址空间、vfork、exec handoff/收敛、ImageStack、clone exit、auto-reap/过继、
   probe、credentials、FP/FD/spawn 等，最终双架构 `process_fork_abi` 与 RV64
   `PROCESS_PROBE=1 process_probe` 均通过。

两类工作共享同一个内核工作树；最终 HEAD 已重新构建 RV64/LA64 并完成当前 HEAD 的
代表性跨子系统回归。

---

## 2. Ext4 事务 worker 重构 J0–J4

### J0：单 owner 事务 worker + 有界队列

- 新增 `os/src/fs/ext4/txn.rs`：`Ext4Job` / `JobKind` / `JobResult` / 有界 `TxnQueue`。
- 单 worker 通过 `spawn_kernel_worker` 启动；调用者提交 job 后等待自己的结果，不再在
  调用线程持有 Ext4 全局 `write_lock`。
- 迁移全部写入口：`WriteRange`、`Truncate`、`UpdateMeta`、`Fallocate`、`Create`、
  `CreateSymlink`、`Link`、`Unlink`、`Rename`、`ReclaimInode`。
- 启动阶段无 TCB 时采用协作式 `run_one()` 排空队列。
- 队列按 `Critical → Normal → Background` 调度，带背景防饥饿上限；host 测试覆盖容量、
  优先级、barrier、结果唤醒、重复完成。

### J1：锁外块 I/O

- worker 成为唯一 Ext4 变更执行者；删除 10 处 `lock_write()` 临界区获取。
- 修复 `Ext4Inode::write_at` 的 `live_size`/inode size 发布竞态：先发布 size，再标脏并
  唤醒后台回写，避免页写满边界丢最后记录。

### J2：fsync barrier + 异步有序 FLUSH

- `sync_data` / `sync_range` / `sync_all_inodes` 改走 `sync_device_barrier(ino)`。
- 无同 inode 旧 job 时快路径直接发起有序 FLUSH；有旧 job 时入队 `Barrier`。
- 本地 `third_party/virtio-drivers` 增加 `flush_blocks_nb` / `complete_flush_blocks`，
  `virtio_blk.rs` 用请求顺序号保证 FLUSH 覆盖更早写请求；后续写在软件队列等待 FLUSH。

### J3：异步 dirty throttle，解除调用者/ reservation 耦合

- `InodePageCache` 增加 `CacheTxnOps` 抽象，Ext4 通过 `Ext4CacheOps` 提交
  flush/evict/truncate job。
- Ext4 offload 路径调用线程不再自己做块 I/O、不持页缓存 writeback reservation；
  内部路径一律 `reserve=false`。
- 后台回写通过 `txn_job_active` / host depth 识别 worker 内执行，避免嵌套自锁。
- `throttle_dirty` 只检查阈值、唤醒后台 worker、在 `DIRTY_EVICT_WAITERS` 等待回落，
  不取 reservation、不持 Ext4 锁。
- 修复 `Ext4Inode::truncate` 的 live_size / inode size 发布竞态；修复
  `write_inode_locked` 在 `link_count == 0` 时写非零 `i_dtime`、重用 inode 清零，
  改善强杀后 e2fsck 恢复。

### J4：批写、连续分配、多 in-flight 块 I/O

- `InodePageCache` 增加 `batch_flusher`；Ext4 新增 `write_file_pages_batch_locked`：
  一次批量写最多 8 页共享一次 inode 加载/inode 表写回。
- 后台 eviction 切成 4 页 `EvictPages` job 异步提交并批量等待，保持 Critical 可插入。
- 新增 `alloc_blocks_contiguous_locked`：批量 full-block 写查找连续空闲块，一次更新
  bitmap/group descriptor/superblock，跳过新建块同步清零。
- `BlockDevice` 增加 `write_blocks_batch`；`VirtIOBlock` 支持多请求同时入 virtqueue 再
  逐个等待，保持 block class/顺序号/FLUSH 语义。

---

## 3. ProcessLifecycle Stage 3–18 → ProcessMemory 架构

### 3.1 已完成的关键能力

- **Stage 3**：fork 从调用线程构造；复制调用者 trap/FPU/TLS/signal mask/alt stack/
  affinity/sched/files/fs；非 leader fork 正确；CoW-safe parent TID copyout。
- **Stage 4**：`ProcessMemory` 使用 `Arc<IrqSpinLock<ProcessMemory>>` 跨线程组共享；
  共享子进程退出不再误回收父地址空间；共享 VM 跨组 clone/clone3、sighand/FS cross-page
  路径通过。
- **Stage 5 vfork**：per-clone `VforkCompletion`，子进程退出或成功 exec 唤醒等待者；
  termination-only wait，普通信号不提前中断，SIGKILL 可取消；raw clone/clone3 vfork
  与 vfork sibling 用例通过。
- **Stage 6A/B/C exec**：
  - 可逆镜像验证/准备，坏 ELF 在 shared group 下先返回 `ENOEXEC`；
  - 存活 sibling 收敛：安全点 `exec_terminate`、`trap_return`/park 检查；
  - 阻塞 sibling 不再直接丢弃 TCB：安装 kernel retire trampoline 并重新入队，经正常
    `exit_current_and_run_next` 完成 groups/files/TID 清理、`clear_child_tid`/robust list
    与 `PostSwitch::Recycle`；
  - exec 重新绑定自己的 `ProcessMemory` Arc，不原地修改 `CLONE_VM` 共享空间；仅独占时
    detach 旧 shm；
  - 调用线程 leader 槽提升、旧 TID 释放、TID0 不重复释放；exec convergence race 全通过。
- **Stage 6 ImageStack**：`VmaBacking::ImageStack` / `MemorySet::prepare_image_stack`，
  保留完整栈地址范围、预缺页顶部工作集，load/format/mremap/replace guard。
- **Stage 10 auto-reap/过继**：SIGCHLD `SIG_IGN` / `SA_NOCLDWAIT` 自动回收、init 过继、
  reaped PID 过滤、并发 waiters claim 处理。
- **Stage 11/12**：legacy clone exit signal、clone/clone3 flags 校验、exec reset
  `exit_signal=17` 并唤醒等待父进程。
- **Stage 14 probe**：`process_probe` feature、Task probe 身份、syscall 1099、
  STACK/CONTEXT/PUBLISH/PAIR/INSTALL ENOMEM 注入、trace records（fail/install/cancel/
  wait/spawn/exit/exec）。
- **Stage 15 credentials**：per-task `Credentials` 成为单一凭据来源；移除
  `ProcessControlBlockInner` legacy uid/gid/suid/fsuid/.../caps/keepcaps/no_new_privs/
  groups 字段及 leader 镜像同步；权限检查迁移到 `current_credentials()` 或
  `leader_cred`；procfs 按 `tid==pid` 选 leader 快照，否则选目标线程快照。
- **LA64 trap context 支持**：`trap_slot` 与进程内 TID 解耦；共享 mm 任务分配唯一
  trap slot；slot 使用可回收池并在映射释放时归还；exec 使用 launch TID 映射的页不进入
  共享池；`trap_cx_ppn` 对尚未 materialize 的 slot 页面懒创建。
- **LA64 专属编译修复**：memory binding replacement 改用 `ptr::addr_of!` +
  `ptr::replace`，通过 Rust 1.98 `invalid_reference_casting` 检查。

### 3.2 关键提交

| 提交 | 内容 |
|---|---|
| `e8bd096f` | Stage 6 ImageStack |
| `2d2cbdd9` | Stage 11/12 clone exit/reset |
| `7ffb7079` | Stage 3 caller fork |
| `ca6b4356` | Stage 4 Arc 共享地址空间 |
| `7064d87c` | 共享 mm 子进程退出不回收父空间 |
| `13041e26` | Stage 6A bad exec 校验顺序 |
| `90986252` | Stage 6B/C exec 收敛 + 地址空间 detach |
| `7cdbeb0f` | Stage 5 vfork completion |
| `bf316a5e` | Stage 15 per-task credentials |
| `61881e46` | Stage 10 auto-reap/过继 |
| `8c67c72f` | Stage 14 process_probe |
| `94450666`、`fdb6f210`、`a1162101` | LA64 编译修复、共享 trap slot、懒映射 |
| `074df17b` | LA64 trap slot 回收入口 |
| `779647c6` | exec 阻塞 sibling 正常退出 trampoline |
| `e4f788e2` | 移除 legacy credential mirror |
| `17731704` | 当前 HEAD 代表性跨子系统回归日志 |

### 3.3 Stage 过程中修复的典型竞态

- 共享 `ProcessMemory` 子进程退出时不能回收父地址空间。
- exec sibling 唤醒后可能重新进入等待循环；改为正常退出 trampoline 路径。
- exec 不能原地修改 `CLONE_VM` 共享 `MemorySet`，必须重绑本 PCB 的 Arc。
- exec 成功时旧共享 `shm_attachments` 仅在独占时 detach。
- vfork completion 的竞态：注册先于子任务发布；完成与 park wake permit 协同。
- 凭据与 leader 镜像同步移除后，permission checks 必须读当前任务凭据或目标
  `leader_cred`。

---

## 4. 当前 HEAD 验证结果

### 4.1 当前内核产物与 sha256

| 内核 | 路径 | sha256 |
|---|---|---|
| RV64 默认 | `/home/rc/wt/qos-eval/port/kernel-g1` | `d9b68399d0f64d4774b260ddf7821a46871936f9fbd44ab85638c471263d5ec8` |
| RV64 PROCESS_PROBE=1 | `/home/rc/wt/qos-eval/port/kernel-probe` | `f7c971feaacca5583f02932ee97a1ab81507016e0e3c3976e17896b95c37ed5a` |
| LA64 默认 | `/home/rc/wt/qos-eval/port/kernel-la` | `64be28819727d0f90a42ac10f9a1dfeea36ddad7887bf9a3153f5af976990e23` |
| LA64 PROCESS_PROBE=1 | `/home/rc/wt/qos-eval/port/kernel-probe-la` | `ac07143d3320c2fffe0591da658159fa935b2f7b4b7ea505c610fe467da95578` |

### 4.2 进程/内存专项回归（当前 HEAD，RV64 + LA64）

全部 PASS：

- `fork_cow`
- `mmap_vma`
- `process_fork_abi`
- `PROCESS_PROBE=1 process_probe`（RV64、LA64）

RV64 最终日志：`eval/qos/raw/process-port/g26-final-green/`、`g25-credentials-single/`  
LA64 最终日志：`eval/qos/raw/process-port/g24-final/`、`g22-la-full/`  
当前 HEAD 全绿证据：`g26-final-green/`、`g27-vfs-net-ext4-rep/`

### 4.3 代表性跨子系统回归（当前 HEAD）

- **VFS ABI**
  - RV64：PASS（`vfs-abi-test-ok`）
  - LA64：PASS（`vfs-abi-test-ok`）
- **Network ABI**
  - RV64 SMP2：PASS（`[net-abi] PASS`）
  - LA64 SMP1：PASS（脚本限制 LA 仅单核）
- **Ext4 host probe**：PASS
  - txn queue bounds / priority / barrier / wakeup / duplicate completion
  - sparse/unwritten/extent 读取与 tree/dense 校验
- **fs_latency**（RV64）：PASS（`fs-latency-ok`；本次 dirty_throttle count=0）
- **page_cache_reclaim**（RV64）：PASS（`page-cache-reclaim-ok`）

日志：`eval/qos/raw/process-port/g27-vfs-net-ext4-rep/`

### 4.4 历史 Ext4/QoS 完整矩阵（较早内核哈希）

> 以下是 J0–J4 交付时在基线/最终矩阵内核上的结果；**当前 HEAD 尚未重新跑完整长时
> Ext4/QoS 压力矩阵**，当前 HEAD 只完成上述代表性回归。

RV64 最终 J3/J4 内核 sha256：`d55ae0ca69cecfc1e96e5726ae0613bc8d050abf444bd121a3cfd08ff304f0fc`  
LA64 最终 J3/J4 内核 sha256：`31ad97c73d5abf4bb4664a4f660cf4e30db1bacfbfea39a4e2e18a72a1c754a9`

- 易失写缓存耐久性测试（RV64 最终 J3/J4 内核）：
  - 30 轮单文件 append+fsync 强杀重启：**30/30 PASS**
  - 更强故障注入（覆盖/并发/截断/rename 元数据）15 轮：**15/15 PASS**
- 正式性能矩阵（RV64 SMP2、256MiB、写限 2MiB/s，5 轮/组）：

| 组（mask） | 内核 | Critical fsync p50 (µs) | p99 (µs) | 后台吞吐 (MiB/s) | 后台最长间隔 (ms) |
|---|---:|---:|---:|---:|---:|
| A0 (7) | j3final | 11084.7 | 23816.2 | 14.24 | 113.7 |
| A4 (4) | j3final | 11079.8 | 23908.6 | 14.27 | 123.0 |
| A1 (0) | j3final | 11117.1 | 17607.0 | 4.82 | 68.7 |
| A0 (7) | j3base | 8025.1 | 16767.4 | 13.44 | 298.7 |
| A4 (4) | j3base | 8381.6 | 15700.8 | 13.40 | 251.5 |
| A1 (0) | j3base | 10034.6 | 49926.4 | 8.81 | 2469.5 |

- A1 严格 dirty cap 的吞吐权衡是有意结果：p99 从基线 A1 的 49.93 ms 降至
  17.61 ms，但严格配额下后台吞吐 4.82 MiB/s 低于关闭配额组；报告中已如实记录。
- J3 机制计数：最终 A0/A4/A1 的 `reservation_foreground_immediate` /
  `foreground_waits` / `background_taken` / `background_yields` 全部为 0；基线 A1 为
  2322 / 18 / 3051 / 1393。
- LA64 Ext4 压力（较早 J3/J4 内核）：`run_pressure_la64.sh` PASS；Critical errors=0，
  Normal errors=0，LA64 C `fs_latency` / `page_cache_reclaim` PASS，`vfs_abi` /
  `persistent_fs` PASS。

原始报告与日志：
- J0/J1/J2：`eval/qos/J0_J1_J2_REPORT.md`，`eval/qos/raw/j2/`
- J3/J4：`eval/qos/J3_J4_REPORT.md`，`eval/qos/raw/j3/`、`eval/qos/raw/j3-strong/`
- 结果矩阵：`eval/qos/results/j3final/`、`eval/qos/results/j3base/`

---

## 5. 已知边界与剩余风险

1. **完整长时 Ext4/QoS 矩阵未在当前 HEAD 重跑**
   - 当前 HEAD 已通过 VFS、网络、Ext4 host、fs_latency、page_cache_reclaim 代表性回归；
   - J3/J4 的 30 轮/15 轮故障注入和完整 5×3 组矩阵是较早内核哈希的结果；
   - 若要最终发布认证，应在当前 HEAD 重新跑完整矩阵并记录新内核 hash。

2. **probe 的部分计数是适配实现**
   - `live_stacks()` 目前返回稳定基线 1（当前架构没有旧的 live stack recycler 语义）；
   - op3 context count 使用 PID 表长度近似；
   - PAIR/INSTALL 注入点在 `sys_pipe` 的早期检查；
   - `process_probe` 行为测试通过，但这些计数不等同于原架构的完整诊断精度。

3. **LA64 shared trap slot 的 exec 迁移存在可见的槽位池策略边界**
   - 普通释放/回收已实现并使用可回收池；
   - exec 使用 launch TID 的 trap 页不进入共享池；
   - 对共享 mm 子进程 exec 后的旧共享 slot 物理页回收尚未做额外的精细回收验证，
     仅通过了当前回归。

4. **exec 阻塞 sibling 现在是正常退出 trampoline 方案**
   - 不再直接丢弃 TCB，且通过正常 `exit_current_and_run_next` 清理；
   - 但不同于旧分支完整的 `exec_owner / accepts_new_tasks / siblings_quiescent` 状态
     机，长期演进时应关注并发新任务/停止/继续/并发信号竞态的进一步形式化验证。

5. **LA64 网络测试仅单核**
   - 当前 `test_net_abi.sh` 对 LoongArch 仅支持 SMP=1；LA64 SMP2 的完整网络压力未做。

6. **无物理真机/真实掉电**
   - 故障注入是 QEMU 易失写缓存强杀重启验证，不等同于硬件掉电。

---

## 6. 结论

- **Ext4 事务 worker J0–J4**：实现、host 验证、故障注入、矩阵、LA64 验证已完成并
  记录在报告中。
- **ProcessLifecycle Stage 3–18 到 ProcessMemory 的移植**：双架构 `process_fork_abi`、
  `fork_cow`、`mmap_vma`、`PROCESS_PROBE=1 process_probe` 全部通过；凭据单一事实来源、
  LA64 trap slot、exec sibling 正常退出路径、vfork/exec/auto-reap 均已落地。
- **当前 HEAD 的跨子系统代表性回归**：VFS RV64/LA64、网络 RV64/LA64（LA 单核）、
  Ext4 host probe、fs_latency、page_cache_reclaim 均 PASS。
- **主要未完成项**：在最终 HEAD 上重跑完整长时 Ext4/QoS 压力矩阵，并对 probe 简化计数、
  LA exec slot 回收策略和 exec sibling 状态机进一步硬化。
