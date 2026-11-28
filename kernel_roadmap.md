# HeXiXi 模块化演进与赛事冲分执行计划 V3.1（PR-27 ~ PR-33 · 轻量基座先行版）

> **阶段复盘（PR-22 ~ PR-26 已圆满完成）**：
> - **性能与基础能力**：位图帧分配器 + 单页 TLB 刷新（PR-22）；64 位信号、作业控制、`faccessat`/DAC、tty `ioctl`（PR-23）；`AF_UNIX`/`socketpair`、`EPOLLET`、`TCP_INFO`（PR-24）；定位/向量 I/O、`sendfile`、`fallocate`、`mremap`、`RLIMIT_CPU`、`setitimer`、robust futex、`/proc/<pid>/*`（PR-25）；`eventfd`/`timerfd`/`signalfd`/`memfd_create`、`fcntl`/`flock`、硬链接/`splice`/`copy_file_range`、SysV IPC、全量 24 项判分基线（PR-26）。
> - **当前实测基线**（2025 初赛原盘，QEMU 11.1.3 单核 1 GiB，`--legacy-image --timeout 120`，全矩阵 0 panic，详见 [docs/TEST_STATUS.md](docs/TEST_STATUS.md#pr-26-全量原盘判分复测)）：
>   - `basic`：**102/102**（双架构双库）；`busybox`：**54/55**（双架构双库，原盘命令全过）；`lua`：**9/9**；`netperf`：**5/5**；`iperf`：**6/6**（单测稳定）；
>   - `libctest`：musl **217/220**、glibc **179/220**（双架构一致）；`iozone`：**23.81 ~ 39.57**；
>   - `ltp`：双架构四组全部跑完 1,394 项，退出码 0 达 **699 ~ 707 项**（+ ~303 `TCONF`），`Summary.passed` **3,599 ~ 3,731**；
> - **架构转折与务实策略**：
>   - 代码已近 3 万行，全耦在单 crate `os/` 中：`#[cfg(target_arch)]` 散落 17 个文件 77 处，`UPSafeCell` 分布在 42 个文件，`fs/mod.rs`（2,270 行）反向耦合 `net`/`syscall`。
>   - 依据 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 确立的“**轻量基座先行 + 上层子系统按需剥离**”路线：**Phase A 用 3 个精悍 PR（PR-27 ~ PR-29）立起 6 个核心基座 Crate**（`hx-abi`、`hx-sync`、`hx-mm-types`、`hx-arch`、`hx-driver-core`、`hx-vfs-core`），避免为形式整齐强拆 15 个上层 Crate 的胶水返工，第一时间进入 **Phase B（PR-30 ~ PR-33）** 的可写 EXT4、真多核并行、外部中断与 LoongArch64 SMP 冲刺。

---

## 全局执行规范（Codex / Antigravity 统一约束）

1. **架构与合规红线**：
   - 严格遵守 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 的五层 DAG 依赖规则、Trait 契约与全局锁序（Level 0 ~ Level 7），**禁止逆向依赖与新增 `UPSafeCell`**。
   - 仅参考公开 OS 通用设计思想（ArceOS / NoAxiom / Phoenix / Asterinas / DragonOS / Linux），**禁止复制粘贴其他参赛内核源码**；引入开源 `no_std` crate 需在对应 `Cargo.toml` 与 [docs/REFERENCES.md](docs/REFERENCES.md) 登记。
2. **每个 PR 的交付门禁**：
   - `make all`、`make all SMP=1`、`make kernel-la` 零告警通过，评测产物 `./kernel-rv` 与 `./kernel-la` 契约不变。
   - Layer 0 基座宿主机单测（`cargo test`）全绿 + 对应专项回归脚本 + 双架构单核 `basic`（102/102）无回退（PR-27 起同时纳入 RV64 `SMP=1` `basic` 102/102 门禁）。
   - 同步更新 [docs/TEST_STATUS.md](docs/TEST_STATUS.md) 与对应 `docs/design/<module>.md`，提交清晰 commit 便于多 Agent 接力。

---

## 总览路线图（Phase A 轻量基座先行 → Phase B 高收益能力冲刺）

```mermaid
flowchart TD
    subgraph PhaseA["Phase A：轻量基座先行（立起 6 个核心基座 Crate，最小成本打通所有后续阻塞）"]
        P27["PR-27 (基座 S1): 根 Workspace + hx-abi + hx-sync<br/>IrqSpinLock / PerCpu / 回调式 WaitQueue + 根治双核串口交错(SMP 102/102)"]
        P28["PR-28 (基座 S2): hx-arch 双架构 HAL + hx-mm-types<br/>收口 17 文件 77 处 target_arch 与底层 unsafe"]
        P29["PR-29 (基座 S3): hx-driver-core + hx-vfs-core<br/>4KiB多扇区 BlockDevice + 五层 VFS/动态挂载/PageCache 契约 + 瘦身 fs/mod.rs"]
    end

    subgraph PhaseB["Phase B：新基座上的存储 / 并发 / 中断 / 双架构 SMP 冲刺（上层按需剥离）"]
        P30["PR-30: 统一 VirtIO 驱动 + 真可写 EXT4 + 脏页回写<br/>(攻克 iozone / 持久化 / FS 类 LTP)"]
        P31["PR-31: 进程资源锁解耦 + 移除大内核锁(BKL)与残留 UPSafeCell<br/>(RV64 真多核并行 + 跨核调度 + 精确远程 TLB shootdown)"]
        P32["PR-32: 外部中断(PLIC / LA EIOINTC) + 事件驱动 epoll/net<br/>(接入 Pollable 回调 + wfi/idle 低功耗等待)"]
        P33["PR-33: LoongArch64 SMP 多核 + 上层按需收口 + 全量 24 项基准与答辩收官"]
    end

    P27 --> P28 --> P29 --> P30 --> P31 --> P32 --> P33
```

---

## Phase A：轻量基座先行（P0 · 3 个精悍 PR 解决全部架构阻力）

### PR-27（基座 S1）：根 Cargo Workspace + `hx-abi` + `hx-sync` + 根治双核串口交错
* **分支建议**：`feat/pr27-workspace-abi-sync`
* **核心目标**：建立根 Workspace 骨架，落地统一错误码与并发/事件原语基座，并立刻拿下 RV64 双核 `basic` 102/102。
* **具体步骤**：
  1. **建立根 Workspace**：在仓库根目录创建 `Cargo.toml`（`exclude = ["user", "easy-fs-fuse"]`），更新根 [Makefile](Makefile) 与 [os/Makefile](os/Makefile) 构建路径，验证 `make all`、`make all SMP=1`、`make kernel-la` 无缝产出 `kernel-rv` / `kernel-la`。
  2. **抽出 `crates/hx-abi`**：定义统一 `Errno`、`SysResult<T>` 与公共 Linux ABI 常量/结构体，开启 `#![forbid(unsafe_code)]` 并附带宿主机单测。
  3. **抽出 `crates/hx-sync`**：实现 `IrqSpinLock<T>`（带每核 IRQ 嵌套计数）、`RwSpinLock<T>`、`SleepMutex<T>`、`PerCpu<T>`，以及支持自定义 `WakeCallback` 的回调式 `WaitQueue` 与 `Pollable` / `PollEvents` Trait。
  4. **根治双核串口交错**：用 `IrqSpinLock` 保护 [os/src/console.rs](os/src/console.rs) 与 [os/src/fs/stdio.rs](os/src/fs/stdio.rs) 的整次输出，替换裸 `console_putchar` 循环。
  5. **设计文档**：补充 `docs/design/sync.md`。
* **验收标准**：
  * `cargo test -p hx-abi -p hx-sync` 宿主机全绿；
  * `make all`、`make all SMP=1`、`make kernel-la` 零告警通过；
  * **RV64 `SMP=1` 下 `basic-musl` / `basic-glibc` 连续 5 次达到 `102/102`**；双架构单核 `basic` 保持 `102/102`。

---

### PR-28（基座 S2）：`hx-arch` 双架构 HAL 收口 + `hx-mm-types`
* **分支建议**：`feat/pr28-arch-hal-mm-types`
* **核心目标**：将散落在 17 个文件共 77 处的 `#[cfg(target_arch)]` 与底层硬件 `unsafe` 全部收口进 `hx-arch` 与 `hx-mm-types`。
* **具体步骤**：
  1. **抽出 `crates/hx-mm-types`**：迁移 `PhysAddr`、`VirtAddr`、`PhysPageNum`、`VirtPageNum`、`VPNRange`、`PTEFlags`/`MapPermission` 与架构无关页表遍历抽象，附带宿主机单测。
  2. **抽出 `crates/hx-arch`**：按 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#33-hx-arch双架构-hal-契约rv64--la64) 实现 RV64 与 LA64 的 `ArchCpu`、`TrapFrameOps`、`ArchMmu`、`ArchUserAccess`、`ArchSignalFrame` 及 `ArchIrqController` 桩接口。
  3. **清理上层架构耦合**：
     - 将 [os/src/trap/context.rs](os/src/trap/context.rs)（9 处 cfg）、[os/src/mm/user_access.rs](os/src/mm/user_access.rs)（8 处 cfg / 11 处 unsafe）、[os/src/syscall/signal/frame.rs](os/src/syscall/signal/frame.rs)（9 处 cfg）、[os/src/mm/memory_set.rs](os/src/mm/memory_set.rs)（10 处 cfg）中的条件编译全部下沉到 `hx-arch`。
     - 统一 `TrapCause`（去掉 `#[cfg(target_arch = "loongarch64")]` 变体），预留 `ExternalInterrupt(u32)` 与 `SoftwareInterrupt`。
  4. **设计文档**：补充 `docs/design/arch.md`。
* **验收标准**：
  * `os/src/` 业务代码中（不含 `boards` / 链接脚本）`#[cfg(target_arch)]` 基本归零；
  * `cargo test -p hx-mm-types` 宿主机全绿；双架构单核 + RV64 双核 `basic` 均 `102/102`，`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_loongarch_boot.sh`、`test_smp.sh` 全绿。

---

### PR-29（基座 S3）：`hx-driver-core` + `hx-vfs-core` 五层 VFS 与 `PageCache` 契约
* **分支建议**：`feat/pr29-driver-vfs-core`
* **核心目标**：建立多扇区块设备抽象与五层 VFS 契约，打破 `fs/mod.rs` 反向耦合 `net`/`syscall` 的局面，为 PR-30 可写 EXT4 做好即插即用准备。
* **具体步骤**：
  1. **抽出 `crates/hx-driver-core`**：定义支持多扇区 4 KiB 读写与 `flush` 的 `BlockDevice`、`NetDevice`、`CharDevice`、`IrqHandler`，解除主内核对 `easy_fs::BlockDevice` 的直接耦合（仅为 `easy-fs` 保留极薄适配器）。
  2. **抽出 `crates/hx-vfs-core`**：按 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#35-hx-vfs-core五层-vfs--统一-pagecache) 定义 `FileSystemType`、`FileSystem`、`Dentry`（含 `dcache` 与挂载点穿越）、`Inode`、`OpenFile`（`as_any()` + `pollable()`）及 `PageCacheView` 契约，开启 `#![forbid(unsafe_code)]`。
  3. **替换封闭挂载枚举与瘦身 `fs/mod.rs`**：
     - 将 [os/src/fs/mount.rs](os/src/fs/mount.rs) 的 `enum MountBackend` 替换为动态 `FileSystemType` 注册表。
     - 删除旧 `File` trait 上的 `socket()`/`unix_socket()`/`epoll()`/`pipe()`/`timerfd()`/`signalfd()` 反向方法，改由 `OpenFile::as_any()` 与 `Pollable` 接入。
     - 将现有 `ext4`、`overlay`/`tmpfs`、`procfs`、`devfs`、`persistent` 接入新 VFS 契约，切碎 2,270 行的 `fs/mod.rs`。
  4. **设计文档**：补充 `docs/design/vfs.md`。
* **验收标准**：
  * `cargo test -p hx-driver-core -p hx-vfs-core` 宿主机全绿（含内存文件系统挂载、路径解析、符号链接、rename 单测）；
  * 双架构 `basic` 102/102、`test_vfs_abi.sh`、`test_overlay_fs.sh`、`test_persistent_fs.sh`、`test_page_cache_policy.sh`、`test_net_abi.sh` 全绿。

---

## Phase B：新基座上的高收益功能与并发冲刺（P0 ~ P2）

> 说明：上层业务模块（`mm`、`drivers`、`fs`、`net`、`ipc`、`task`、`syscall`）先在 `os/src/` 内按 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 的逻辑边界治理；在 Phase B 改造对应子系统时，仅当独立成 crate 带来明确单测或复用收益时顺手剥离（如 `hx-sched`）。

### PR-30：统一 VirtIO 驱动栈 + 真可写 EXT4 + 脏页回写（P0 · 客观分与工程双赢）
* **分支建议**：`feat/pr30-writable-ext4`
* **架构红利**：直接基于 PR-29 的 `hx-driver-core`（多扇区 4 KiB I/O）与 `hx-vfs-core`（动态 FS 插件 + `PageCacheView`）接入，零侵入 VFS 核心。
* **修改范围**：
  1. **统一 VirtIO 驱动**：将 RV64 MMIO 与 LA64 PCI 统一升级到同一版 `virtio-drivers`（`>=0.7`），在 `BlockDevice` 实现 4 KiB 多扇区批量读写。
  2. **接入可写 EXT4**：引入成熟开源 `no_std` EXT4 读写库（推荐 `ext4_rs` 或 `lwext4_rust`），对接统一 `PageCache`（保留 `lru`/`adaptive`/`none` 与 `/proc/page_cache`），补齐脏页回写（`fsync`/`fdatasync`/`sync`/淘汰写回）。
  3. **保留只读保护模式**：在 `--legacy-image` 或 `MS_RDONLY` 下继续叠加 Overlay 保护宿主机原盘镜像；普通 EXT4 盘默认直接持久化读写。
* **验收标准**：
  * `iozone` 大文件读写显著提分且不触发 128 MiB Overlay OOM；EXT4 写入数据重启后完整保留；FS 类 LTP 通过数进一步提升；双架构单核与 RV64 双核 `basic` 保持 `102/102`。

---

### PR-31：进程资源锁解耦 + 移除大内核锁（BKL）与残留 `UPSafeCell`（P1 · 真多核并行）
* **分支建议**：`feat/pr31-fine-grained-smp`
* **架构红利**：依托 PR-27 的 `hx-sync` 与 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#4-全局锁序约束lock-ordering与并发红线) 的 8 级锁序，稳步撤掉 BKL。
* **修改范围**：
  1. **拆解 `ProcessControlBlockInner`**：将 [os/src/task/process.rs](os/src/task/process.rs) 中的 40+ 个字段拆为独立锁域（`AddressSpace`、`FdTable`、`FsContext`、`SignalHandlers`、`Cred`），解除 `TaskControlBlockInner` 对具体 `fs`/`syscall` 类型的紧耦合。
  2. **按锁序消灭 `UPSafeCell`**：按 Level 7 → Level 0 顺序（`FrameAllocator`/`Heap`/`Console` → `Scheduler` → `WaitQueue` → `Net`/`Block`/`Pipe` → `FdTable`/`FsContext`/`Signal` → `PageCache` → `AddressSpace` → `VFS`/`PID2PROCESS`）逐层替换为 `IrqSpinLock` / `RwSpinLock` / `SleepMutex` / `PerCpu`。
  3. **移除全局 `kernel_lock` 与跨核调度**：删除 `enter_kernel`/`leave_kernel`，解除“同进程线程死绑单核”限制，按需抽出 `crates/hx-sched` 支持跨核调度与精确远程 TLB shootdown。
* **验收标准**：
  * 全仓库 `UPSafeCell` 与全局 `kernel_lock` 彻底清零；
  * RV64 `SMP=1` 下 `basic-musl` / `basic-glibc` 连续 5 次 **102/102**；
  * `test_smp.sh`、`test_pipe_wait.sh`、`test_pthread_abi.sh`（16×8 并发线程）、`test_net_abi.sh --virtio --smp 2` 全绿，多核压测体现真实并发加速。

---

### PR-32：外部中断（RISC-V PLIC + LoongArch EIOINTC）+ 事件驱动 `epoll`/网络（P1）
* **分支建议**：`feat/pr32-irq-event-io`
* **架构红利**：在 `hx-arch` 中实现 `ArchIrqController`，通过 PR-27 的 `Pollable` + 回调式 `WaitQueue` 直接驱动 `epoll`/`ppoll`。
* **修改范围**：
  1. 在 `hx-arch` 中实现 RISC-V PLIC 与 LoongArch EIOINTC/PCH-PIC 驱动，在 `TrapCause::ExternalInterrupt(irq)` 分发至 `IrqHandler` 注册表。
  2. 将 VirtIO 网卡/块设备、UART 串口、Pipe、Socket、`eventfd`/`timerfd`/`signalfd` 全部切到事件回调唤醒，彻底移除 `epoll` 与网络栈轮询热循环。
  3. 空闲核在无就绪任务时调用 `ArchCpu::wait_for_interrupt()`（`wfi` / `idle 0`）等待时钟、外部中断或 IPI 唤醒。
  4. 视时间顺手升级 `smoltcp` 并开启 IPv6。
* **验收标准**：`test_net_abi.sh --virtio`、`iperf`、`netperf`、`test_pipe_wait.sh` 全绿，空闲核不再忙等，网络延迟与吞吐优于基线。

---

### PR-33：LoongArch64 SMP 多核 + 上层按需收口 + 全量 24 项基准与答辩收官（P2）
* **分支建议**：`feat/pr33-loongarch-smp-final`
* **修改范围**：
  1. 在 `hx-arch` 的 `loongarch64` 实现中补齐从核唤醒（IOCSR / IPI 邮箱）、每核 `cpu_id()`（`$r21` / `cpuid`）、IPI 远程 TLB 失效与 `PerCpu` 映射，直接复用 PR-31/32 的细粒度锁与调度器。
  2. 按需清理高层非必要 `unsafe`（如 `fs/overlay.rs`、`syscall/fs.rs`、`net/unix.rs`），视需要进一步剥离高内聚上层 crate 并补齐 `docs/design/*.md`。
  3. 全量复跑双架构单核/双核 24 项官方矩阵与性能基准，定稿 [docs/TEST_STATUS.md](docs/TEST_STATUS.md) 与答辩技术文档。
* **验收标准**：LoongArch64 `SMP=1` 通过 `basic`（102/102）与 `test_smp.sh` 同级别双核回归；全量 24 项矩阵数据归档完备。

---

## Codex / Antigravity 接力 Prompt 模板

下达下一个任务时直接贴：

> 请读取 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 与 [kernel_roadmap.md](kernel_roadmap.md) 中的 **PR-27** 要求并执行：
> 1. 先检查 `git log -n 5` 和 `docs/TEST_STATUS.md` 确认当前基线。
> 2. 严格遵守 `docs/ARCHITECTURE.md` 中的 Workspace 分层 DAG、Trait 契约与锁序规范，保证 `make all`、`make all SMP=1`、`make kernel-la` 零告警且产物契约不变。
> 3. 完成后跑通宿主机单测与对应 QEMU 回归，更新 `docs/TEST_STATUS.md` 与 `docs/design/<module>.md` 并提交清晰 commit。

切换 Agent 继续时直接发：**“接着做 PR-XX”** 即可无缝接力。
