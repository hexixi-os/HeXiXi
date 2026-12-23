# HeXiXi OS 系统设计手册

> **Operating System Design Manual**
>
> 基于 Rust 的双架构模块化宏内核操作系统（RISC-V64 / LoongArch64，支持 2 / 4 / 8 核 SMP）
>
> 仓库地址：[https://github.com/hexixi-os/HeXiXi](https://github.com/hexixi-os/HeXiXi)

> **版本说明（2026-12-22）**：本手册保留基础架构、主要模块与 PR-42 时点的历史测量，适合查阅内核设计细节；其中部分能力、性能数字和状态早于后续 QoS、Ext4 事务 worker J0–J4 与 ProcessLifecycle Stage 3–18 移植。面向当前提交的主线、证据版本与限制请看[参赛设计文档](../submission/设计文档.pdf)和[项目总总结](evidence/PROJECT_SUMMARY.md)。冲突时不把本手册的旧数字当作当前 HEAD 结果。

---

## 目录

- [一、概述](#一概述)
  - [1.1 系统简介与核心路线](#11-系统简介与核心路线)
  - [1.2 系统整体架构](#12-系统整体架构)
  - [1.3 系统完成情况](#13-系统完成情况)
- [二、并发基座与任务调度](#二并发基座与任务调度)
  - [2.1 同步原语与 Per-CPU 隔离](#21-同步原语与-per-cpu-隔离)
  - [2.2 回调式等待队列与统一事件模型](#22-回调式等待队列与统一事件模型)
  - [2.3 无大内核锁、全局锁序与运行时 Lockdep](#23-无大内核锁全局锁序与运行时-lockdep)
  - [2.4 模块化 SMP 调度器与核亲和性](#24-模块化-smp-调度器与核亲和性)
  - [2.5 多核控制台双层串行化](#25-多核控制台双层串行化)
- [三、进程管理](#三进程管理)
  - [3.1 进程与线程控制块](#31-进程与线程控制块)
  - [3.2 任务状态与转换关系](#32-任务状态与转换关系)
  - [3.3 任务间关系](#33-任务间关系)
  - [3.4 任务创建与程序加载](#34-任务创建与程序加载)
  - [3.5 任务运行切换与 PostSwitch 延迟交接](#35-任务运行切换与-postswitch-延迟交接)
  - [3.6 任务资源释放](#36-任务资源释放)
- [四、内存管理](#四内存管理)
  - [4.1 地址空间结构](#41-地址空间结构)
  - [4.2 简化 SLUB 内核堆与 Binary Buddy 物理页帧管理器](#42-简化-slub-内核堆与-binary-buddy-物理页帧管理器)
  - [4.3 地址空间维护与定向 TLB Shootdown](#43-地址空间维护与定向-tlb-shootdown)
  - [4.4 延迟分配与两阶段无持锁缺页](#44-延迟分配与两阶段无持锁缺页)
  - [4.5 安全用户态访存](#45-安全用户态访存)
- [五、指令集架构抽象层](#五指令集架构抽象层)
  - [5.1 双架构支持概览与解耦设计](#51-双架构支持概览与解耦设计)
  - [5.2 硬件初始化与 SMP 多核引导](#52-硬件初始化与-smp-多核引导)
  - [5.3 页表管理与双架构 PTE 编解码](#53-页表管理与双架构-pte-编解码)
  - [5.4 异常处理与外部中断分发](#54-异常处理与外部中断分发)
  - [5.5 上下文与浮点状态维护](#55-上下文与浮点状态维护)
- [六、设备抽象层与驱动](#六设备抽象层与驱动)
  - [6.1 设备抽象设计](#61-设备抽象设计)
  - [6.2 总线探测与统一 VirtIO 驱动栈](#62-总线探测与统一-virtio-驱动栈)
  - [6.3 异步块设备驱动](#63-异步块设备驱动)
  - [6.4 外部中断控制器](#64-外部中断控制器)
- [七、文件系统与页缓存](#七文件系统与页缓存)
  - [7.1 五层 VFS 架构](#71-五层-vfs-架构)
  - [7.2 16 分片动态自适应页缓存](#72-16-分片动态自适应页缓存)
  - [7.3 文件系统实例](#73-文件系统实例)
  - [7.4 虚拟文件系统](#74-虚拟文件系统)
  - [7.5 管道、I/O 多路复用与权限管理](#75-管道io-多路复用与权限管理)
- [八、信号与进程间通信（IPC）](#八信号与进程间通信ipc)
  - [8.1 信号管理与跨架构信号帧](#81-信号管理与跨架构信号帧)
  - [8.2 可中断系统调用与 SA_RESTART](#82-可中断系统调用与-sa_restart)
  - [8.3 同步与 IPC 机制](#83-同步与-ipc-机制)
- [九、网络模块](#九网络模块)
  - [9.1 网络协议栈结构](#91-网络协议栈结构)
  - [9.2 全局网络状态与中断驱动轮询](#92-全局网络状态与中断驱动轮询)
  - [9.3 套接字抽象与本地域套接字](#93-套接字抽象与本地域套接字)
- [十、系统验证与性能评估](#十系统验证与性能评估)
  - [10.1 双架构与多核评测结果](#101-双架构与多核评测结果)
  - [10.2 关键性能基准](#102-关键性能基准)
- [十一、参考文献](#十一参考文献)

---

## 一、概述

### 1.1 系统简介与核心路线

**核夕夕（HeXiXi OS）** 是一款基于 Rust 语言开发的模块化宏内核操作系统，起源于教学内核 [rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)，面向全国大学生操作系统比赛（OSComp）双架构多核评测环境持续演进，目前可在 QEMU 的 **RISC-V64（单核 / 2・4・8 核 SMP）** 与 **LoongArch64（单核 / 2・4・8 核 SMP）** 平台上稳定运行 Linux musl 与 glibc 用户态生态。

在长期演进中，HeXiXi 确立了四条清晰的技术路线：

1. **有栈内核线程 + 回调式事件底座**：保留每任务独立 16 KiB 内核栈与寄存器上下文切换模型，控制流直观、无跨 `.await` 持锁风险；在此之上构建统一的 `Pollable` 与回调式 `WaitQueue` 事件模型，使管道、Socket、`epoll`/`ppoll`、`eventfd`/`timerfd`/`signalfd` 与外部中断全部事件驱动，彻底消除忙等。
2. **七大独立核心基座 Crate 与严格 DAG 分层**：将底层契约、纯算法与硬件/并发基座拆分为 7 个独立 Workspace Crate（`hx-abi`、`hx-mm-types`、`hx-driver-core`、`hx-vfs-core`、`hx-sched`、`hx-arch`、`hx-sync`）。Layer 0 五个契约与算法 Crate 全部开启 `#![forbid(unsafe_code)]`，支持在宿主机直接运行 `cargo test`。
3. **集中收拢 `unsafe` 与双架构差异**：全部硬件寄存器、汇编入口、页表编解码、TLB 同步、信号栈帧与安全用户态访存统一封装在 `hx-arch` 中；锁原语、Per-CPU 隔离与锁序校验统一封装在 `hx-sync` 中。
4. **真多核可扩展并发（BKL-Free + Per-CPU 调度 + 分片动态页缓存）**：全仓彻底移除大内核锁（BKL），通过显式 8 级全局锁序、运行时 Debug Lockdep（`LOCKDEP=1`）、Per-CPU RunQueue + Work Stealing、`PostSwitch` 安全切栈交接、定向 TLB Shootdown、Per-CPU Frame Magazine 与 16 分片内存压力感知页缓存，保障双架构 2/4/8 核并发的正确性与扩展性。

### 1.2 系统整体架构

HeXiXi 自底向上划分为五个逻辑层次：**机器层（Machine Layer）**、**Layer 0 纯契约与算法层**、**Layer 1 硬件与并发基座层**、**Layer 2~4 内核子系统与装配层**以及**用户应用层（User Layer）**。

```mermaid
flowchart TB
    USER["用户应用层 (User Apps / musl & glibc / oscomp_runner)"]

    subgraph KERNEL["HeXiXi 内核 (os + crates/)"]
        SYS["Layer 3: 系统调用层 (os/src/syscall: 200+ Linux Syscalls)"]

        subgraph SUBSYS["Layer 2 & 4: 内核子系统与装配层 (os/src/)"]
            direction LR
            TASK["进程与调度<br/>task / trap / timer"]
            MM["内存管理<br/>mm (VMA/CoW/ELF/Magazine)"]
            FS["文件系统与页缓存<br/>fs (EXT4/Overlay/tmpfs/EasyFS)"]
            DRV["设备驱动<br/>drivers (VirtIO 0.7.0)"]
            NET["网络协议栈<br/>net (smoltcp/AF_UNIX)"]
            IPC["信号与 IPC<br/>signal / futex / SysV / epoll"]
        end

        subgraph L1["Layer 1: 硬件与并发基座 (集中封装 unsafe 与 target_arch)"]
            ARCH["hx-arch<br/>RV64 / LA64 HAL & SMP & IRQ"]
            SYNC["hx-sync<br/>IrqSpinLock / RwSpinLock / SleepMutex / PerCpu / WaitQueue / Lockdep"]
        end

        subgraph L0["Layer 0: 纯契约与算法层 (#![forbid(unsafe_code)], 宿主机可单测)"]
            ABI["hx-abi<br/>Errno / Linux ABI"]
            MMT["hx-mm-types<br/>Addr / PPN / VPN / GenericPageTable"]
            DRVC["hx-driver-core<br/>BlockDevice / NetDevice / IrqHandler"]
            VFSC["hx-vfs-core<br/>FS / Dentry / Inode / OpenFile / PageCacheView"]
            SCHED["hx-sched<br/>RunQueue / RoundRobin / select_cpu"]
        end
    end

    HW["机器层 (QEMU RISC-V64 / LoongArch64, UP & SMP)"]

    USER --> SYS
    SYS --> SUBSYS
    SUBSYS --> L1
    SUBSYS --> L0
    L1 --> L0
    L1 --> HW
```

各层次对应的 Workspace 目录与职责边界如表 1 所示：

| 层级 | 目录 / Crate | 核心职责 | `unsafe` 与架构策略 |
|---|---|---|---|
| **L0** | `crates/hx-abi` | POSIX `Errno`、`SysResult<T>` 与 LP64 `#[repr(C)]` ABI 结构 | `#![forbid(unsafe_code)]`，零架构依赖 |
| **L0** | `crates/hx-mm-types` | `PhysAddr`/`VirtAddr`/`PPN`/`VPN`、`PteFlags` 与三层通用页表算法 | `#![forbid(unsafe_code)]`，零架构依赖 |
| **L0** | `crates/hx-driver-core` | 4 KiB 多扇区 `BlockDevice`、`NetDevice`、`CharDevice`、`IrqHandler` | `#![forbid(unsafe_code)]`，零架构依赖 |
| **L0** | `crates/hx-vfs-core` | 五层 VFS Trait、`FileSystemRegistry`、路径解析与 `PageCacheView` | `#![forbid(unsafe_code)]`，零架构依赖 |
| **L0** | `crates/hx-sched` | 零堆分配侵入式 `FifoRunQueue`、`RoundRobin` 时间片与局部性选核 | `#![forbid(unsafe_code)]`，零架构依赖 |
| **L1** | `crates/hx-arch` | RV64 / LA64 双架构 HAL、汇编入口、MMU/TLB、PLIC/EIOINTC、SMP 与信号帧 | 集中封装硬件 `unsafe` 与 `target_arch` |
| **L1** | `crates/hx-sync` | 嵌套关中断锁、写者优先读写锁、可睡眠锁、`PerCpu`、`WaitQueue` 与 Lockdep | 仅锁原语与 Per-CPU 内部使用 `unsafe` |
| **L2~4** | `os/src/` | 内核装配（`main.rs`）、`mm`/`task`/`trap`/`fs`/`drivers`/`net`/`syscall` | 消费 L0/L1 安全原语，禁止反向依赖 |
| **辅助** | `easy-fs/` & `user/` | EasyFS 持久化文件系统库、内嵌评测启动器 `oscomp_runner` 与专项测例 | 独立测试与持久化盘工具 |

当底层 Crate 需要回调上层能力时（严禁引入反向 Cargo 依赖），HeXiXi 采用**静态函数指针表注入**（如 `hx-sync::hooks::{ArchHooks, TaskHooks}`）或**显式函数指针参数**（如 `hx-arch` 的 `install_kernel_trap`、`boot_secondary_cpus`），保持严格的 DAG 拓扑。

### 1.3 系统完成情况

截至 PR-55，HeXiXi 共实现 **200+ 条 Linux 系统调用**（212 个系统调用号定义、204 条分发入口），覆盖进程线程、内存映射、文件系统、网络套接字、信号处理、I/O 多路复用与 SysV IPC。在 RISC-V64 与 LoongArch64 双架构单核、2/4/8 核多核验证中均实现 **0 次内核 panic**，双架构 4 核核心组 **20/20** 全通过，四组官方 LTP（1,394 项清单）达到 **741 ~ 755 项退出码 0 通过**；PR-43 ~ PR-55 进一步完成 RISC-V64 Sv39 共享高半核、`ProcessMemory` 独立锁、Order 0–10 Binary Buddy、静态连续 `Page` 描述符数组、简化 SLUB 堆分配器、用户 OOM 内核应急帧保留、`O(log V + K)` VMA 区间查询、`fork` 驻留页游标复用、按叶页表分组回收以及可选共享零页演进。各子模块完成情况汇总如表 2 所示：

| 子模块 | 核心实现情况 |
|---|---|
| **并发基座 (`hx-sync`)** | 全面移除 BKL；8 级全局锁序与零分配运行时 Debug Lockdep（`LOCKDEP=1`）；`IrqGuard` / `IrqSpinLock` / `RwSpinLock` / `SleepMutex` / `PerCpu`；回调式 `WaitQueue` 与 `Pollable`；多核控制台双层串行化 |
| **任务调度 (`hx-sched`)** | 64B 对齐 Per-CPU RunQueue + 预分配侵入式 `ReadyNode`；`RoundRobin` 5 ms 时间片；局部性优先选核；非阻塞 `try_lock` 队尾 Work Stealing；真实 `sched_setaffinity` 跨核迁移与精准 IPI 唤醒；`/proc/schedstat` 观测 |
| **进程管理 (`task`)** | `ProcessControlBlock`（资源容器）与 `TaskControlBlock`（线程执行流）解耦；`ProcessMemory`（地址空间/`brk`/`mmap_top`/SysV SHM）独立锁；`group_exited` 与 `cached_user_token` 原子快路径免锁返回；完整 `fork` / `clone` / `clone3` / `execve` / `execveat(AT_EMPTY_PATH)` / `wait4` / `waitid` / `pthread` 线程组；`PostSwitch` 安全切栈交接与 `wfi`/`idle 0` 低功耗等待 |
| **内存管理 (`mm`)** | 4 MiB 启动早期堆 + 简化 SLUB（11 档 Size Class + 空闲整页归还 + 大对象 Exact Page 后端）；Order 0–10 Binary Buddy（`alloc_pages` / `alloc_pages_exact` / `FrameRange`）+ 静态连续 `Page` 描述符数组 + Per-CPU 64 帧 `FrameMagazine` + 三级水位联动回收（SLUB 空闲页 + 页缓存 + Magazine 排空）与 `wmark_min` 应急帧保留；三层通用页表与按叶页表分组回收（`unmap_leaf`）；定向/批量 TLB Shootdown；两阶段无持锁缺页、按需 ELF、CoW 未清零快速拷贝、可选共享零页（`SHARED_ZERO_PAGE=1`）、`VmaSpace::intersecting` `O(log V + K)` 区间查询、VMA 拆分与相邻匿名合并、`mremap` 与 `madvise(MADV_REMOVE)` |
| **架构抽象层 (`hx-arch`)** | 统一 RV64 / LA64 六大 HAL Trait；RV64 Sv39 共享高半核（`0xffff_ffc0_8020_0000`，移除 `trap.S` 双 `satp` 与双 `sfence.vma`）；双架构 2/4/8 核 SMP 启动与远程 TLB 失效；RV64 按 `sstatus.FS` 脏位懒保存 32 个 FP 寄存器与 `fcsr`；PLIC 与 EIOINTC+PCH-PIC 外部中断控制器 |
| **设备驱动 (`drivers`)** | 统一 `virtio-drivers 0.7.0`（RV64 MMIO + LA64 PCIe ECAM）；`VirtioHal` 线性直映射零拷贝 DMA；4 KiB 多扇区异步 `VirtIOBlock`（RV64 PLIC IRQ + `WaitQueue` / LA64 释锁让权）与 `FLUSH` 刷盘；VirtIO 网卡中断接入 |
| **文件系统 (`fs`)** | 五层 VFS + 动态 `FileSystemRegistry` + 文件系统级 `namespace_write` 锁（支持 `renameat2(RENAME_EXCHANGE/NOREPLACE)`）；原生可写 EXT4（`e2fsck -fn` 5 Pass 零错误）、只读 EXT4 + OverlayFS、`tmpfs`、EasyFS `/persist`、`/proc`、`/dev`；16 分片动态自适应页缓存（Active/Inactive + `Adaptive` + Single-flight + 脏页版本校验回写） |
| **信号与 IPC** | 64 位双层待决信号与跨架构 `rt_sigframe` 跳板；`SA_RESTART` 可中断系统调用重启；私有/共享 `futex` + `robust_list`；独立 inode 匿名管道与命名 FIFO；SysV SHM/SEM/MSG；`eventfd`/`timerfd`/`signalfd`/`memfd_create`；`flock`/`fcntl` 文件锁 |
| **网络模块 (`net`)** | `smoltcp` IPv4 TCP/UDP（回环 + VirtIO 网卡）；`AF_UNIX`（流式/数据报/顺序包、抽象命名空间、`SO_PEERCRED`）；非阻塞中断驱动轮询 `poll_from_irq()`；`ppoll` 与水平/边沿触发 `epoll` |

---

## 二、并发基座与任务调度

### 2.1 同步原语与 Per-CPU 隔离

`crates/hx-sync` 为多核宏内核提供完整的并发同步原语。为保持零反向依赖，`hx-sync::hooks` 定义两组函数指针表，在 `rust_main` 启动早期通过 `os/src/sync/mod.rs::init_hooks()` 一次性注入（宿主机 `cargo test` 下自动切换至线程局部 Mock 实现）：

| 钩子表 | 核心接口 | 语义契约 |
|---|---|---|
| `ArchHooks` | `cpu_id` / `irq_enabled` / `irq_disable` / `irq_restore` | 查询逻辑核号、读写并恢复本核硬件中断屏蔽状态 |
| `TaskHooks` | `current_waker` / `park_current` / `check_interrupted` / `monotonic_time_ns` | 构造当前任务唤醒句柄、执行带超时与信号中断的阻塞切换 |

基于这两组钩子，`hx-sync` 向上层提供五类核心原语：

- **`IrqGuard`**：每核维护 `(depth, saved_irq)` 嵌套计数，支持乱序（非 LIFO）释放，仅在 `depth` 从 `1` 归零时按最外层 `saved_irq` 恢复硬件中断。
- **`IrqSpinLock<T>`**：结合 `IrqGuard` 的关中断自旋锁，持锁期间屏蔽本核中断，防止进程上下文与中断处理例程重入死锁。
- **`RwSpinLock<T>`**：写者优先读写自旋锁（通过 `WRITER_WAITING` 位阻止新读者插队），适用于 `PID2PCB`、`Dentry`、挂载表等读多写少路径。
- **`SleepMutex<T>`**：不屏蔽中断的可睡眠互斥锁，慢路径挂入内部 `WaitQueue`，适用于可能触发缺页或块设备 I/O 的临界区（如 VFS `namespace_write`、OverlayFS 写锁）。
- **`PerCpu<T>`**：利用 `#[repr(align(64))]` 的 `CachePadded<T>` 按缓存行隔离每核槽位（`MAX_CPUS = 8`），彻底消除多核伪共享（False Sharing），承载每核 `Processor`、本地就绪队列、帧缓存 Magazine 与中断计数。

### 2.2 回调式等待队列与统一事件模型

为避免同步有栈内核中常见的忙等轮询（`yield` 空转导致多核调度爆炸），`crates/hx-sync/src/wait_queue.rs` 实现了回调式 `WaitQueue` 与统一的 `Pollable` Trait：

```rust
// crates/hx-sync/src/wait_queue.rs
pub trait WakeCallback: Send + Sync {
    fn wake(&self, events: PollEvents);
}

pub trait Pollable: Send + Sync {
    fn poll(
        &self,
        events: PollEvents,
        waiter: Option<(&Arc<dyn WakeCallback>, &mut Vec<WaitToken>)>,
    ) -> PollEvents;

    fn poll_generations(&self) -> (u64, u64) {
        (0, 0)
    }
}
```

- **持久回调注册**：`WaitQueue::register_callback(events, cb)` 返回 RAII 句柄 `WaitToken`（析构时自动从队列注销），使 `epoll` 与 `ppoll` 能够统一监听管道、Socket、`eventfd`、`timerfd` 与 `signalfd`。
- **零丢唤醒（Zero Lost-Wakeup）阻塞**：`WaitQueue::wait_until(timeout_ns, cond)` 在条件复检前先登记一次性 `WaitEntry`，并与 `TaskControlBlock::wake_permit` 原子许可位配合，关闭“条件检查到切出挂起”之间的竞态窗口；唤醒批处理使用栈上定长数组（`BATCH = 8`）摘取回调并先释放 Level 6 锁再回调，满足中断路径零堆分配要求。

```mermaid
sequenceDiagram
    participant Waiter as 等待线程 (wait_until)
    participant WQ as WaitQueue (Level 6)
    participant TCB as TaskControlBlock (wake_permit)
    participant Waker as 唤醒方 (对端线程 / IRQ)

    Waiter->>TCB: current_waker() 清空 wake_permit = false
    Waiter->>WQ: 插入一次性 WaitEntry(waker)
    Waiter->>Waiter: 复检条件 cond() == false
    par 竞态窗口：唤醒早于入睡
        Waker->>WQ: wake_one/all 取出回调并释放 Level 6 锁
        Waker->>TCB: 置 wake_permit = true 并尝试唤醒
    and 准备阻塞切换
        Waiter->>TCB: 持 TCB 锁检查 wake_permit
        Note over Waiter,TCB: 若 wake_permit == true 则消费许可直接返回；否则置 Blocking 并切出
    end
```

### 2.3 无大内核锁、全局锁序与运行时 Lockdep

HeXiXi 已彻底移除大内核锁（BKL），所有多核并行路径必须严格遵循 **Level 0 → Level 7** 的单向加锁偏序，严禁逆序加锁：

| 锁级别 | 典型锁类型 | 覆盖对象 | 允许嵌套的下层锁 |
|---|---|---|---|
| **Level 0** | `RwSpinLock` / `SleepMutex` | `PID2PCB`、`FS_REGISTRY`、`MOUNTS` 挂载表 | Level 1 ~ 7 |
| **Level 1** | `RwSpinLock` / `SleepMutex` / `IrqSpinLock` | VFS `Dentry` 子节点与挂载栈、`namespace_write`、`Ext4Storage::write_lock` | Level 2 ~ 7 |
| **Level 2** | `IrqSpinLock` | `ProcessControlBlockInner`（`fd_table`、凭证、信号处理器等）、`KERNEL_SPACE` | Level 3 ~ 7 |
| **Level 3** | `IrqSpinLock` | 独立进程地址空间 `ProcessMemory`（`MemorySet`、`brk`、`mmap_top`、SysV SHM，PR-45a 拆出）、16 分片 `PageCache` 索引与 `DIRTY_CACHES` | Level 4 ~ 7 |
| **Level 4** | `IrqSpinLock` | 文件/子系统内部元数据锁 | Level 5 ~ 7 |
| **Level 5** | `IrqSpinLock` | I/O 对象内部状态（`Pipe`、`NETWORK`、`VirtIOBlock`、`VirtioNetDevice`、`Epoll`） | Level 6 ~ 7 |
| **Level 6** | `IrqSpinLock` | `WaitQueue`、`TaskControlBlockInner`、定时器队列 | Level 7 |
| **Level 7** | `IrqSpinLock`（叶子锁） | Per-CPU `RUN_QUEUES`、`Processor`、`FRAME_ALLOCATOR.buddy`、`SLUB`、`BOOT_HEAP`、`CONSOLE_LOCK` | **无（叶子）** |

全仓强制执行四条并发红线：
1. **禁止持自旋锁睡眠**：进入阻塞/调度点前要求本核 `irq_depth == 0`。
2. **禁止持锁访问用户态地址**：先将用户态路径或缓冲区拷入内核缓冲（或先完成两阶段缺页 Pin 帧），再获取 Level 1~5 子系统锁。
3. **同级双锁按地址升序加锁**：跨目录 `rename` 等同级多对象加锁按 `Arc::as_ptr` 地址升序执行，消除 AB-BA 死锁。
4. **中断上下文红线**：Timer、外部设备 IRQ 与 IPI 处理路径仅允许获取 Level 5~7 关中断自旋锁且不阻塞。

为将静态规范落到运行时验证，`crates/hx-sync/src/lockdep.rs` 实现了**零分配运行时 Debug Lockdep**（通过 `LOCKDEP=1` 开启，默认构建零开销）：每核维护 16 层固定深度持锁栈，实时检测逆序加锁、同锁递归获取、持自旋锁进入阻塞点及硬中断上下文非法加锁；线程切出时自动将仍持有的睡眠锁记录保存至内核栈（`SavedLocks`），跨核切回时完整恢复。PR-42 即通过 `LOCKDEP=1` 捕获并消除了 `accept` 在持有网络锁期间检查 fd 上限导致的反向加锁。

### 2.4 模块化 SMP 调度器与核亲和性

调度算法位于 Layer 0 纯安全 crate `crates/hx-sched/src/lib.rs`，定义了侵入式零堆分配队列 `RunQueue<T>` 与时间片策略 `Scheduler`：

```rust
// crates/hx-sched/src/lib.rs
pub struct QueueEntry<T>(LinkedList<T>);

pub trait RunQueue<T> {
    fn enqueue(&mut self, entry: QueueEntry<T>);
    fn dequeue(&mut self) -> Option<QueueEntry<T>>;
    fn remove(&mut self, pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>>;
    fn steal_back_matching(&mut self, pred: impl FnMut(&T) -> bool) -> Option<QueueEntry<T>>;
    fn len(&self) -> usize;
}

pub trait Scheduler {
    fn on_dispatch(&mut self, now: usize);
    fn on_tick(&self, now: usize) -> bool;
}
```

在内核侧（`os/src/task/manager.rs`），全局单一 FIFO 队列已演进为每核 64 字节对齐的 **`RUN_QUEUES: PerCpu<IrqSpinLock<LocalRunQueue>>`**（Level 7 叶子锁）：

- **零分配入出队**：每个 TCB 创建时预分配可复用的 `ReadyNode = QueueEntry<Option<Arc<TaskControlBlock>>>`，调度热路径零堆分配、零 `Arc` 析构。
- **局部性优先选核（`select_cpu`）**：负载定义为 `队列长度 + 当前运行任务数`；入队时在 `cpu_affinity & online_hart_mask()` 中选择最轻核，当上次运行核（`last_cpu`）仅比最轻核多 1 个任务且最轻核非空时保留原核局部性。
- **无死锁 Work Stealing**：本核队列为空时，轮询其他在线核并以**非阻塞 `try_lock()`** 仅窃取队尾满足 `ready_affinity` 的任务（每次至多持有一把队列锁），出队后再于 Level 6 TCB 锁内复核权威 `cpu_affinity`。
- **精准 IPI 唤醒与真实亲和性**：远端入队命中处于空闲等待态的目标核（`is_idle == true`）或忙核首次非空时，释放队列锁后立即调用 `arch::send_ipi` 唤醒目标核；`sched_setaffinity` 更新掩码后，若排除了当前运行核则立即经 `PostSwitch::Requeue` 迁移，若作用于远端运行线程则发送 IPI 触发下一次返回边界迁移。每核 `dispatches`/`steals`/`ipi_wakes`/`migrations`/`idle_entries` 通过 `/proc/schedstat` 实时暴露。

### 2.5 多核控制台双层串行化

多核并发执行 `write(1, ...)` 时，分段输出极易跨核交错。HeXiXi 采用**进程级 TTY 行缓冲（`ProcessControlBlockInner::tty_line_buf`，上限 1024 B，遇 `\n` 或在 `fork`/`exec`/退出/阻塞前显式 `flush_tty`）+ Level 7 `CONSOLE_LOCK` 串口叶子锁**的双层串行化设计；而内核 `panic` 路径使用独立无锁 `RawConsole` 直接写串口，杜绝持锁崩溃导致自死锁。

---

## 三、进程管理

### 3.1 进程与线程控制块

HeXiXi 将**进程级共享资源容器（`ProcessControlBlock`）**与**线程级执行流（`TaskControlBlock`）**分离，分别由 Level 4 与 Level 6 的 `IrqSpinLock` 保护，PID/TID 通过 RAII 句柄 `PidHandle` 自动回收：

```rust
// os/src/task/process.rs
pub struct ProcessControlBlock {
    pub pid: Arc<PidHandle>,                        // 不可变进程号
    inner: IrqSpinLock<ProcessControlBlockInner>,   // Level 4 进程锁
}

// os/src/task/task.rs
pub struct TaskControlBlock {
    pub process: Weak<ProcessControlBlock>,         // 所属进程弱引用
    pub kstack: KernelStack,                        // 16 KiB 独立内核栈（含保护页）
    linux_tid: Option<PidHandle>,                   // 非主线程 Linux TID
    pub(super) linux_thread: bool,
    pub(crate) wake_permit: AtomicBool,             // 零丢唤醒许可位
    pub(super) ready_affinity: AtomicUsize,         // 供 RunQueue 无锁过滤的亲和性镜像
    inner: IrqSpinLock<TaskControlBlockInner>,      // Level 6 线程锁
}
```

核心成员职责汇总如表 3 所示：

| 所属控制块 | 字段 | 职责说明 |
|---|---|---|
| `PCBInner`（Level 4） | `memory_set` / `brk_base` / `brk` / `mmap_top` | 进程地址空间（页表、固定段、VMA 与定向 TLB 活跃位图） |
| `PCBInner`（Level 4） | `parent` / `children` / `child_waiters` / `is_zombie` / `group_exit` | 进程父子树、僵尸等待队列与线程组退出码裁决 |
| `PCBInner`（Level 4） | `pgid` / `sid` / `job_stopped` / `job_wait_status` | 进程组、会话与作业控制状态 |
| `PCBInner`（Level 4） | `uid`/`euid`/`suid`/`fsuid`、`gid` 系列、`groups`、`caps`、`cap_bounding` | 完整 POSIX 凭证、附属组与 Linux Capability |
| `PCBInner`（Level 4） | `fd_table` / `close_on_exec` / `cwd` / `root` / `umask` | 文件描述符表、执行期关闭集、工作目录与 `chroot` 根 |
| `PCBInner`（Level 4） | `signal_actions` / `signal_pending` / `itimers` / `resource_limits` | 64 位信号处理器表、进程级待决信号、间隔定时器与 `rlimit` |
| `TCBInner`（Level 6） | `trap_cx_ppn` / `task_cx` / `res` | 用户陷入上下文页帧、内核切换上下文与用户栈/TrapContext 映射 |
| `TCBInner`（Level 6） | `task_status` / `on_cpu` / `pending_wakeup` / `ready_node` | 调度状态、多核切栈防重入标记与预分配就绪节点 |
| `TCBInner`（Level 6） | `cpu_affinity` / `last_cpu` / `queued_cpu` / `sched: SchedAttr` | 权威核亲和性、调度局部性与 `sched_setattr/getattr` 属性 |
| `TCBInner`（Level 6） | `signal_mask` / `pending_signals` / `alt_stack` / `clear_child_tid` / `robust_list` | 线程级信号掩码/备用栈与 `pthread` 退出清理、`futex` 健壮锁链表 |

### 3.2 任务状态与转换关系

线程在其生命周期内在 `Ready`、`Running`、`Blocking` 与退出态（`exit_code: Some(_)` / 进程 `is_zombie`）之间流转：

```mermaid
stateDiagram-v2
    [*] --> Ready: fork / clone / initproc
    Ready --> Running: manager::fetch_task() 派发至 Hart
    Running --> Ready: 时间片到期 / sched_yield (PostSwitch::Requeue)
    Running --> Blocking: WaitQueue / futex / sleep / 作业暂停 (PostSwitch::Parked)
    Blocking --> Ready: wake_blocked_task() / 信号打断
    Running --> Exited: exit / exit_group (PostSwitch::Recycle)
    Exited --> [*]: 线程自回收 / 父进程 wait4 回收僵尸进程
```

### 3.3 任务间关系

- **父子进程树**：`PCBInner` 通过 `children: Vec<Arc<ProcessControlBlock>>` 持有子进程强引用，防止子进程在被 `wait4`/`waitid` 回收前提前析构，并通过 `parent: Option<Weak<PCB>>` 反向引用父进程。针对无 BKL 下 `waitpid` 与子进程 `exit` 并发可能引发的 `parent ↔ child` AB-BA 死锁，系统统一约定锁序，子进程退出后将退出状态写入自身并唤醒父进程的 `child_waiters` 等待队列。
- **线程组与进程组**：同一进程下的线程挂载在 `PCBInner::tasks` 数组中，主线程 TID 等于进程 PID，非主线程持有独立 `linux_tid`；进程组号 `pgid` 与会话号 `sid` 采用 `Arc<PidHandle>` 持有，即使原始组长进程退出，只要组内仍有存活成员，组号仍保持保留不被复用。

### 3.4 任务创建与程序加载

- **初始进程加载**：评测构建开启 `oscomp_runner` feature，将用户态启动器 ELF 内嵌至内核镜像，引导完成后由 `task::add_initproc()` 创建初始进程，自动识别官方 EXT4 原盘并按启动参数运行对应测试组，首进程以 0 退出后执行平台关机。
- **`fork` / `clone` / `clone3`**：`fork` 复制地址空间并启用 CoW；`clone` 与 `clone3` 按标志位支持 `CLONE_VM`、`CLONE_THREAD`、`CLONE_SETTLS`、`CLONE_PARENT_SETTID`、`CLONE_CHILD_CLEARTID`、`CLONE_CLEAR_SIGHAND` 及显式 TID 分配，完整兼容 musl/glibc `pthread` 与 `posix_spawn`。
- **`execve` / `execveat`**：解析目标 ELF（含 `PT_INTERP` 动态解释器，PR-42 新增对 `execveat(AT_EMPTY_PATH)` 从已打开 inode 直接执行 ELF 的支持），构建新地址空间、关闭 `close_on_exec` 描述符、重置非忽略信号处理器，并在释放任务状态锁后按 System V ABI 构造用户初始栈（`argc` / `argv` / `envp` / `auxv`）。

### 3.5 任务运行切换与 `PostSwitch` 延迟交接

在真多核无 BKL 环境下，若切出任务在**尚未离开自身内核栈**时就重新入队或释放，另一核可能立刻将其取走并并发踩踏同一内核栈。HeXiXi 在每核 `Processor` 中设计了 **`PostSwitch` 延迟交接机制**（`os/src/task/processor.rs`）：

```rust
// os/src/task/processor.rs
pub(super) enum PostSwitch {
    Requeue(Arc<TaskControlBlock>), // 时间片让出：切回 idle 栈后再入队
    Parked(Arc<TaskControlBlock>),  // 阻塞挂起：切回 idle 栈后检查 pending_wakeup
    Recycle(Arc<TaskControlBlock>), // 线程退出：切回 idle 栈后再 drop 释放内核栈
}

pub struct Processor {
    current: Option<Arc<TaskControlBlock>>,
    active_cpus: Option<Arc<AtomicUsize>>, // 当前运行地址空间的活跃 CPU 位图句柄
    post_switch: Option<PostSwitch>,
    idle_task_cx: TaskContext,
    scheduler: RoundRobin,                 // 5 ms 时间片轮转
}
```

调度主循环 `run_tasks()` 的执行逻辑如下：
1. 调用 `finish_post_switch()` 处理上一任务遗留的 `PostSwitch` 动作：此时已安全位于本核 `idle` 栈上，清除 `on_cpu = false`，随后安全执行重新入队、补唤醒（若阻塞窗口内收到 `pending_wakeup`）或释放 `Arc<TCB>`。
2. 调用 `manager::fetch_task()` 从本地 RunQueue 出队（或跨核 Work Stealing），登记该进程 `memory_set.active_cpus()` 的本核位，并调用 `__switch(idle_task_cx_ptr, next_task_cx_ptr)` 切入目标线程。
3. 若所有队列均无就绪任务，本核依次排空外部中断、检查到期定时器与报警信号、轮询活跃网络套接字；若仍空闲，则经 `manager::publish_idle()` 在关中断态发布空闲标记、装填下次定时中断，并执行 `arch::wait_for_interrupt()`（RV64 `wfi` / LA64 `idle 0`）进入低功耗等待。

### 3.6 任务资源释放

- **非主线程退出**：执行 `clear_child_tid` 清零与 `futex` 唤醒、遍历 `robust_list` 触发 `FUTEX_OWNER_DIED`，登记 `PostSwitch::Recycle` 切回 `idle` 栈后由 RAII 自动释放内核栈与 `TrapContext` 页帧。
- **进程退出与回收**：`exit_group` 或末线程退出时释放地址空间与文件描述符表、将孤儿进程托孤给初始进程、设置 `is_zombie = true` 并唤醒父进程 `child_waiters`；父进程通过 `wait4`/`waitid` 从 `children` 移除强引用后，触发 `ProcessControlBlock` 析构与 PID 回收。

---

## 四、内存管理

### 4.1 地址空间结构

HeXiXi 在双架构上均采用**高半核共享地址空间设计**，内核线性映射位于高半地址空间，用户进程仅使用低半空间，用户态陷入内核时无需切换页表或刷新 TLB：

- **内核地址空间**：
  - **RISC-V64（PR-45b 升级为 Sv39 共享高半核）**：内核链接于 `0xffff_ffc0_8020_0000`（物理加载与启动地址仍为 `0x8020_0000`，线性偏移 `KERNEL_OFFSET = 0xffff_ffc0_0000_0000`）。引导阶段由 `boot_vm.S` 建立 1 GiB 临时大页（恒等 + 高半核）开启分页并跳转高半核；`KERNEL_SPACE` 映射内核 `.text`（R+X）、`.rodata`（R）、`.data`/`.bss`（R+W）、物理 RAM 与 MMIO 外设区域。所有用户根页表创建时共享内核根页表高 256 项，`trap.S` 进出路径彻底移除 `satp` 切换与全量 `sfence.vma`（仅在调度切换至不同根页表时切换 `satp`），`TrapContext` 直接经内核高半核地址访问。
  - **LoongArch64**：配置硬件直接映射窗口（DMW0 `0x8000_0000_0000_0000` 非缓存 MMIO、DMW1 `0x9000_0000_0000_0000` 可缓存内存）直接访问物理地址，内核无需维护大规模直映页表。
- **用户地址空间排布**（`USER_END = 1 << 38`）：

| 区域 | 布局与管理方式 | 默认权限 |
|---|---|---|
| 用户程序 ELF 段（含 `PT_INTERP` 解释器） | 按 `PT_LOAD` 虚拟地址布局，支持 PIE 与高地址非 PIE，按需缺页加载 | R / R+X / R+W |
| 用户堆（`brk`） | 位于 ELF 镜像之上，按页向上扩展 | R, W |
| 内存映射区（`mmap` / SysV SHM） | 由 `VmaSpace` 管理，支持 `MAP_FIXED`、VMA 拆分与相邻匿名合并、`mremap` 与 `madvise` | 按 `prot` 指定 |
| 用户栈（`stack`） | 主线程默认 `USER_STACK_SIZE = 1 MiB` | R, W |
| 线程 `TrapContext` | RV64 高半核直接访问内核映射页；LA64 经 DMW 直映访问 | 仅内核访问 |

### 4.2 简化 SLUB 内核堆与 Binary Buddy 物理页帧管理器

PR-46 与 PR-47 将内核堆与物理页帧管理重构为现代分层架构（`Page Array + Binary Buddy + Per-CPU FrameMagazine + 简化 SLUB`），彻底消除了早期静态大堆锁死一半物理内存（1 GiB 下占走 509 MiB）的瓶颈：

- **简化 SLUB 内核堆（`os/src/mm/slub.rs`、`os/src/mm/heap_allocator.rs`）**：
  - **启动早期池（`BOOT_HEAP`）**：仅从 `ekernel` 后划出 `4 MiB` 供启动早期初始化使用；`init_frame_allocator()` 就绪后自动切换 `SLUB_READY = true`，1 GiB 内存下物理帧分配器可用页池由 509 MiB 提升至 **1,008.8 MiB（258,260 页，+98.2%）**。
  - **11 档 Size Class 与侵入式 Slab**：覆盖 `8, 16, 32, 64, 96, 128, 192, 256, 512, 1024, 2048` B，严格满足 Rust `Layout::align()` 对齐要求；每页尾部放置 `Slab` 元数据，空闲对象以侵入式链表组织。每个 Size Class 保留至多 1 个空 Slab 缓冲以防抖动，多余空页立即归还 Buddy；内存压力下通过 `reclaim_empty_slabs()` 主动回收全部空 Slab。
  - **大对象 Exact Page 后端**：超过 `2048 B` 或需要大于单页对齐的对象，直接调用 Buddy `alloc_heap_pages(count)` / `free_heap_pages(ppn, count)` 分配与归还精确连续物理页，避免 2 的幂次向上取整导致的长期外部浪费。
- **Binary Buddy、静态 `Page` 描述符数组与 Per-CPU Magazine（`os/src/mm/buddy.rs`、`os/src/mm/page_desc.rs`、`os/src/mm/frame_allocator.rs`）**：
  - **静态连续 `Page` 描述符数组**：启动时按受管理物理页数一次性预留连续 `Page` 数组（含 `ref_count`、`flags`、`order` 及侵入式空闲链索引 `prev`/`next`），按 PFN 实现 O(1) 索引与重复释放/越界检测。
  - **Order 0–10 Binary Buddy**：管理 `4 KiB ~ 4 MiB` 连续空闲块，提供 `alloc_pages(order)`、`alloc_pages_exact(count)`（立即归还向上取整产生的余页）与 RAII `FrameRange` 句柄；Order 0 单页分配继续走每核 **64 帧 `FrameMagazine`**（批量 16 页、压力下原子 `swap(0)` 无锁跨核窃取）。
  - **零冗余清零与防递归三级水位回收**：`FrameTracker::new` 使用 `write_bytes` 批量清零，CoW 专用 `frame_alloc_uninit()` 跳过冗余清零；全局维护 `WMARK_MIN`（2%）/`WMARK_LOW`（6%）/`WMARK_HIGH`（12%），低于低水位时经每核 `RECLAIMING` 防递归守卫依次触发 `reclaim_empty_slabs()`、`page_cache::reclaim_batch()` 并在触及 `WMARK_MIN` 时排空各核 `FrameMagazine`。

```rust
// os/src/mm/frame_allocator.rs
fn try_direct_reclaim(target: usize) -> usize {
    let guard = RECLAIMING.current();
    if guard.swap(true, Ordering::Acquire) {
        return 0;
    }
    let slabs = super::heap_allocator::reclaim_empty_slabs(target);
    let reclaimed = slabs + crate::fs::page_cache::reclaim_batch(target - slabs);
    if free_frame_count() <= watermarks().min {
        drain_magazines(&mut FRAME_ALLOCATOR.buddy.lock());
    }
    guard.store(false, Ordering::Release);
    reclaimed
}
```

### 4.3 地址空间维护与定向 TLB Shootdown

用户地址空间由 `MemorySet` 维护，结合固定映射区 `areas: Vec<MapArea>`、灵活区间 `vmas: VmaSpace` 与定向 TLB 状态 `AddressSpaceTlb`：

```rust
// os/src/mm/memory_set.rs
pub struct MemorySet {
    page_table: PageTable,
    areas: Vec<MapArea>,
    vmas: VmaSpace,
    tlb: AddressSpaceTlb,
}

pub(super) struct AddressSpaceTlb {
    active_cpus: Arc<AtomicUsize>, // 调度切入/切出时无锁更新，免持地址空间锁
    shared_kernel: bool,
}
```

- **定向/批量 TLB Shootdown（`TlbBatch`）**：调度器切入/切出任务时通过原子位图更新 `active_cpus`。页表修改时，单核活跃进程跳过跨核 IPI；跨核活跃时若修改页数 `≤ 16` 则按页向 `active_cpus` 掩码定向失效，若超过 16 页或拆除了中间页表页则对活跃 CPU 集合执行全刷，显著降低多核 `fork`/`munmap` 同步开销。
- **四类 VMA 后备存储（`os/src/mm/vma.rs`）**：

```rust
// os/src/mm/vma.rs
pub enum VmaBacking {
    Anonymous,
    SharedAnonymous {
        pages: Arc<IrqSpinLock<BTreeMap<usize, Arc<FrameTracker>>>>,
        offset: usize,
    },
    File {
        file: Arc<dyn OpenFile>,
        offset: usize,
        shared: bool,
        sysv: bool,
    },
    Executable {
        image: Arc<ElfImage>,
        address: usize,
    },
}
```

该抽象统一支撑了 `munmap` / `mprotect` 的任意区间 VMA 拆分与权限修改、相邻匿名私有 VMA 在权限、锁定状态、`dont_fork` 和 `wipe_on_fork` 一致时的自动合并（PR-44）、`mremap` 原地扩缩/搬迁（含 `MREMAP_FIXED` 预分配与回滚）、共享文件截断后的跨 EOF `SIGBUS` 语义，以及 `madvise(MADV_REMOVE)` 打洞与共享页就地清零。PR-45a 将 `MemorySet`、`brk`、`mmap_top` 与 SysV 共享内存挂接记录拆分为独立的 `ProcessMemory` 锁（Level 3），使缺页、匿名 `mmap`/`munmap`/`mprotect`/`brk` 不再争抢 `ProcessControlBlockInner` 进程大锁。
- **映射继承（PR-56）** 在 `VmaSpace` 管理的 `mmap` 区，`MADV_DONTFORK`（10）按区间设置 `dont_fork`，`MADV_DOFORK`（11）只清除指定范围内的该标志。默认继承。拆分和搬迁保留标志，`mremap` 跨越不同继承设置时返回 `-EFAULT`。
  - `shmat` 创建的文件 VMA 标记为 `sysv`，10 和 11 不改变其继承行为，确保映射和单独复制的 SysV 挂接记录一致。固定 `MapArea` 沿用原有复制规则，未实现按页控制继承。共享地址空间的线程继续使用同一份映射。
- **锁页统计与全部解锁（PR-60）** `VmaSpace::locked_pages` 遍历互不重叠的 VMA，对已锁定的段累加起止 VPN 之差。按需锁定涵盖未驻留页，重复锁定只计一次。部分解锁和解除映射后，统计随现存区间变化。`mincore` 单独反映驻留情况。
  - `/proc/self/status`、`/proc/<pid>/status` 和线程的 `status` 都以目标进程的地址空间为准。procfs 在 `ProcessMemory` 锁内取页数，按 `PAGE_SIZE / 1024` 换算为 `VmLck` 的 kB 值，释放锁后再读进程与线程信息。各字段可能来自不同瞬间。
  - `munlockall`（231）在地址空间锁内清除 VMA 和固定用户页的锁标志，保留映射、驻留页、内容、权限和继承属性。`fork` 子进程的锁标志初始为假。
- **累计锁页额度（PR-61）** 同一地址空间的线程共用 `RLIMIT_MEMLOCK`。普通区域沿用 VMA 锁标志。固定用户栈在 `MapArea` 的 `FramedPage` 上记录锁标志，线程释放栈映射时一并释放。只统计带 U 的固定用户区，排除内核映射和 trap 上下文。`VmLck`、额度和全部解锁使用相同记录，遍历 VMA 和固定用户页，不扫描 PTE，不维护第二份累计值。
  - `mlock` 和 `mlock2` 按页向外对齐。新增页数等于请求页数减去 `intersecting` 得到的已锁交集和已锁固定用户页。仅有效 `CAP_IPC_LOCK` 可豁免额度。无此能力时，非空请求遇到零软限额返回 `EPERM`，其余按软限额向下取整至整页，新增页超过剩余额度返回 `ENOMEM`。降低限额不撤销既有锁，解锁不受额度限制。
  - 普通锁页按进程信息锁（L2）到地址空间锁（L3）的顺序预检，释放两把锁后逐页预填充。文件读取沿用两阶段缺页路径。提交时重新读取能力和额度，在同一次地址空间持锁期间复查覆盖和新增页数，完成已有共享零页的私有化后再设置标志。`MLOCK_ONFAULT` 跳过预填充，仍按整个区间计费。失败不新增锁标志，已经完成的预填充或私有化可能保留。
  - `mremap` 对锁定区扩张检查净增页数。固定替换扣除目的区已锁交集，旧长度为零的共享别名保留源锁，按新增虚拟区间计费。超额在改动源和目的映射前返回 `EAGAIN`。缩小、移动及解映射后按实际留存的区间统计。扩张的驻留行为由源区的锁定模式决定。
- **全地址空间锁页（PR-62）** `mlockall`（230）接受 CURRENT（1）、FUTURE（2）或二者组合，可叠加 ONFAULT（4）。没有选择当前或未来范围、含未知位均返回 `EINVAL`。无有效 `CAP_IPC_LOCK` 且软额度为零时返回 `EPERM`，即使 euid 为 0。CURRENT 按全部用户映射与带 U 的固定页校验整页额度，超额返回 `ENOMEM`。同一虚拟页只计一次。
  - `Vma.lock` 和 `MemorySet.future_lock` 分别记录已有段与未来映射的模式，取值为未锁、按需、立即。CURRENT 快照实际 VMA，预填充可读或可执行的匿名、文件和 ELF 区。ONFAULT 保留冷页。两种方式都私有化已映射的共享零页，锁定后的匿名读缺页跳过共享零页。PROT_NONE 计费并限制 DONTNEED，跳过预填充。固定用户栈和用户信号页参加计费，trap 上下文、内核映射和栈间空洞排除。
  - FUTURE 单独设置时保留已有锁。新 `mmap`、跨页 `brk` 增长、`shmat` 和内核分配的线程用户栈按当时的能力与软限额计费。固定栈仍一次分配，退出释放。普通 `mmap` 和 `shmat` 超额返回 `EAGAIN`，教学线程创建失败返回 `ENOMEM`，堆增长失败保持原 break。固定替换抵扣被覆盖区的锁页。`mremap` 保留源模式，立即锁定的区扩张时预填充新增部分，原来未锁的区保持未锁。SysV 挂接仍禁止作为重映射源。
  - 额度预检和提交遵守 L2 → L3。无需 FUTURE 的匿名建图和堆调整只取 L3。预填充释放进程锁与地址空间锁，在锁外加载后备页。提交复核地址空间 token、映射版本与额度。期间换图、修改权限或丢页可使请求以 `EAGAIN` 退出。CURRENT 逐页安装，最后才设置全部锁。失败可能留下已完成的驻留变化。立即锁定的新映射先暂存页并准备目的页表路径，再覆盖旧 PTE，刷新 TLB 后释放旧帧。文件越过 EOF 或分配失败返回 `ENOMEM`，不提交新锁与未来策略。
  - 成功的 CURRENT 或 CURRENT|ONFAULT 会取消未来策略。`munlockall` 清空现有锁与未来策略。共享地址空间的线程共用策略。`fork` 复制时清锁，`exec` 使用新地址空间，两者都从未启用 FUTURE 的状态开始。
- **单次映射锁页（PR-65）** `mmap(MAP_LOCKED)`（0x2000）只锁定本次映射。有效 `CAP_IPC_LOCK` 可豁免额度，否则零软限额返回 `EPERM`，新增页超额返回 `EAGAIN`。固定替换先抵扣目标区已有锁页，检查通过后才替换。计费与发布 VMA 在同一次地址空间持锁期间完成。
  - 默认立即锁定，遇到 `MCL_FUTURE | MCL_ONFAULT` 时保留按需模式。`PROT_NONE` 计费并跳过预填充。按 [mmap(2)](https://man7.org/linux/man-pages/man2/mmap.2.html) 的语义，显式 `MAP_LOCKED` 先提交映射，再尝试逐页预填充。锁外加载后复核地址空间版本。遇到文件尾、内存不足或并发换图时停止预填充，已提交的映射仍返回成功。仅由 FUTURE 触发的立即锁定沿用 PR-62 的提交前预填充。
- **建图时预填充（PR-66）** 普通 `mmap` 带 `MAP_POPULATE`（0x8000）时，按向上取整的页数尝试预填充。`MAP_NONBLOCK`（0x10000）单独使用无效果，与 `MAP_POPULATE` 同用时取消这次请求。两者都不设置 VMA 锁标志，不占锁页额度，普通映射仍允许 `MADV_DONTNEED`。
  - `PROT_NONE` 跳过预填充。普通私有可写区按写访问预填充，通过已有的写时复制路径隔离文件内容。其余可访问区按读或执行访问处理。建图错误照常返回。成功发布后复用 `populate_ranges`，加载后备页前释放地址空间锁，安装前复核 token 和映射版本。跨 EOF、缺帧或版本变化会停止预填充，保留已完成的页，`mmap` 仍返回地址。
  - 锁页模式决定是否已安排加载。`MAP_LOCKED` 立即锁定时只在发布后尝试一次，单靠立即 `MCL_FUTURE` 锁定时仍在发布前准备页面，失败沿用原错误。`MAP_NONBLOCK` 不取消这两种锁页行为。`MCL_FUTURE | MCL_ONFAULT` 下即使指定 `MAP_POPULATE` 或 `MAP_LOCKED` 也保持冷页。各种组合均只按实际锁定区间计费一次。
- **只读驻留位（PR-67）** `/proc/self` 解析到当前 PID。只有当前进程的目录列出 `pagemap`，打开时再核对进程对象身份。直接使用自己的数字 PID 等价，其他 PID 和 `task/<tid>` 路径不提供此项。写模式或截断打开沿用 procfs 的只读限制，向只读 fd 写入返回 `EBADF`。
  - 打开文件保留原进程的弱引用。每次读查询该进程当时的地址空间。fork 继承的 fd 仍指向打开者且共享游标，子进程重新打开 self 才查自己。打开者成为僵尸或对象已释放时返回 EOF，不按 PID 重新查找。`maps`、`status` 仍在打开时生成快照。
  - 每页一个本机字节序的 `u64`，偏移为 `(va / PAGE_SIZE) * 8`。仅 bit 63 表示驻留，其他位恒零，不输出 PFN。与 `mincore` 共用 VMA 驻留记录和固定用户页的帧记录。查询不会触发目标页缺页处理。空洞返回零项，`mincore` 仍先检查完整映射范围。
  - `lseek` 沿用普通文件游标，读取时要求偏移和长度均为 8 的倍数，否则返回 `EINVAL`。`st_size` 保持 0，`pread` 单独按 `USER_END / PAGE_SIZE * 8` 裁剪且不移动游标。跨末尾短读，到达或越过末尾返回 EOF。复用最多 64 KiB 的内核中转缓冲区，允许用户缓冲区跨页，释放地址空间锁后复制给用户。多次或分段读取之间驻留情况可以变化。
- **已有映射的显式预填充（PR-68）** 按 [madvise(2)](https://man7.org/linux/man-pages/man2/madvise.2.html)，`MADV_POPULATE_READ`（22）要求读权限，`MADV_POPULATE_WRITE`（23）要求写权限。只写映射保留 Sv39 所需的读位，用 `IMPLICIT_READ` 标记该位来源，转换为 PTE 时去掉标记。只写区的 READ 返回 `EINVAL`。两种操作都不改变锁页模式或 `VmLck`。
  - `populate_advice` 按地址顺序走 `prepare_page_fault` 和 `finish_page_fault`。READ 保留已有 CoW，启用共享零页时允许未锁定私有匿名区首读共享零页。WRITE 对冷页和已驻留页都按写缺页处理，复用 `make_writable`，保留原内容。已有 CoW 页重映射并刷新 TLB 后才释放旧帧。共享文件仍共享。
  - 文件和 ELF 后备页在地址空间锁外加载。逐页检查 token 和映射版本，锁外加载后再检查一次，安装时复核权限。期间若换图、解除映射或修改权限导致版本变化，返回 `EAGAIN`，丢弃尚未安装的结果。版本号覆盖整个地址空间，其他区间的变更也可能触发重试。
  - 空洞跳到下一映射，处理完其余可访问页后报 `ENOMEM`。权限不足、越过文件最后一页、缺帧分别以 `EINVAL`、`EFAULT`、`ENOMEM` 停止，已完成的页保留。文件后备保留分配错误，普通访问的文件缺页异常仍走原 SIGBUS 路径。建图时的 `MAP_POPULATE` 继续尽力预填充，其他 advice 走原分支。
- **局部合并私有匿名映射（PR-63）** `set_locked` 和 `MADV_DONTFORK/DOFORK`、`MADV_WIPEONFORK/KEEPONFORK` 更新属性后，复用多段 `mprotect` 的遍历和 `merge_adjacent`。只消除目标区内部及两端的分界，最多吸收左右各一个紧邻段。游标按合并后的段尾推进，达到或越过右端即停止。
  - 双方必须是地址连续的私有匿名区，权限、锁定模式（未锁、按需、立即）、`dont_fork`、`wipe_on_fork` 均相同。空洞、共享匿名、文件、SysV 和 ELF 保持边界。合并只改变 VMA 元数据，保留驻留页和页表。全进程改锁与 fork 清锁不额外整理全树。
- **`O(log V + K)` VMA 区间查询（PR-50，`VmaSpace::intersecting`）**：在保持 `BTreeMap<VirtPageNum, Vma>` 结构不变的前提下，通过 `covering(&self.areas, range.start)` 定位可能跨越查询左界的前驱起始键（无覆盖则直接取 `range.start`，空区间返回空迭代器），再以 `self.areas.range(start..range.end)` 按地址升序遍历所有相交段。`mapped_file_ranges`、`check_remove_mappings` 与 `madvise` 均复用该迭代器替代全前缀过滤，在大量离散 VMA 场景下将尾段查询由线性 `O(V)` 降至 `O(log V + K)`。
- **顺序首次适配空洞查找（PR-58，`VmaSpace::find_vacant`）**：保留 `MemorySet::find_vacant(start, pages)` 原有接口、`checked_add` 溢出校验、`USER_END` 上界、固定 `MapArea` 排除及 `mmap_top`／提示地址／回退语义，不引入额外索引或持久缓存。无冲突时通过单次 `overlap_end(&range)` 直接返回；命中重叠时跳过最末相交段至 `next`，仅再经一次 `self.areas.range(next..)` 顺序向后扫描，遇到首个满足 `range.end <= addr` 的空隙即停止，再由 `MemorySet::find_vacant` 经 `framed_overlap_end` 复核固定区。在连续跨越 `N` 段碎片区间时，查树次数由 `N + 1` 降至 `2` 次（`O(log V + N)`）。
- **按叶页表分组回收（PR-54、PR-57）** `VmaSpace::retire_pages` 按 VPN 升序撤销驻留页。通过 `PageTable::unmap_leaf` 逐页清除叶 PTE 并记录刷新地址，若下一页的顶层或中间目录索引发生变化，或当前页是最后一页，就检查叶表是否为空。每张涉及的叶表只检查一次，表内仍有有效邻页时保留该表。2 MiB 对齐的 512、4096 个连续驻留页分别判空 1、8 次。旧数据帧与摘下的页表帧均保留到 `TlbBatch::flush()` 完成。
  - `unmap` 先删除区间内的 VMA，再调用该方法。`MADV_DONTNEED`（4）通过锁页校验后直接调用，保留 VMA。私有匿名页丢弃后 `mincore` 报告未驻留，再次访问读零。范围内有锁页时返回 `-EINVAL`，跨空洞时已映射部分可先丢弃，随后返回 `-ENOMEM`。

### 4.4 延迟分配与两阶段无持锁缺页

1. **按需 ELF 加载**：`execve` 仅解析 ELF 头、程序头及 `PT_INTERP` 解释器，将段区间登记为 `VmaBacking::Executable` 而不立即读盘拷贝，首次访存时按页加载并共享页缓存，使 8 MiB ELF 冷启动延迟从 `2,124.1 ms` 降至 `3.3 ms`（**643×**）。
2. **写时复制（CoW）与 `fork` 游标复用（PR-51）**：`fork` 复制可写私有页时共享 `Arc<FrameTracker>` 并将父子页表项降权为只读（保留硬件有效位，只读扫描零缺页）。发生写缺页时，若引用计数为 1 则原地恢复写权限，否则通过 `frame_alloc_uninit()`（PR-43）分配未清零新帧直接整页拷贝并重映射，消除拷贝前的 4 KiB 冗余清零。
   - `VmaSpace::fork_child()` 建立子映射，成功后 `write_protect_private()` 写保护父映射。两趟各自按 VPN 升序扫描驻留页，独立缓存当前 VMA。首个 VPN 或 `vpn >= area.end` 时调用 `covering()` 重新定位，可直接跳过空洞和未驻留的段。游标只消除同一段内的重复查找。
   - 两趟都从父表判断继承设置。`dont_fork` 生效时，子进程跳过整段 VMA 及其驻留页，`mincore` 返回 `-ENOMEM`。父页权限不变，已有的 CoW 关系仍然有效。`wipe_on_fork` 独立生效，恢复继承后若仍设有该标志，子进程保留映射，首次读取为零。
   - 设 V 为 VMA 总数，P 为驻留页数，R 为扫描实际遇到的不同 VMA 数。每趟访问 P 页、查树 R 次，查找部分的时间上界为 `O(P + R log V)`。若每段只驻留一页，R 仍可等于 P。此上界不含子进程 VMA 树构建、驻留页插入建树和页表构建成本。
3. **两阶段无持锁阻塞缺页与零锁返回路径**：为避免持地址空间自旋锁进入 OverlayFS `SleepMutex` 或块设备磁盘 I/O，全部缺页路径（`handle_user_page_fault`、`resolve_user_page`、`futex` 固定页、`mlock`）统一拆分为两阶段：
   - **Stage 1（`prepare_fault`）**：仅持 `ProcessMemory` 地址空间锁校验故障地址并克隆 `VmaBacking` 句柄，随后**立即释放地址空间锁**；
   - **Stage 2（锁外加载 + `finish_fault`）**：锁外执行页缓存/ELF/Overlay 加载，再重新获取地址空间锁复核 VMA 状态与页表项并安装映射。同时，`trap_return()` 经由 `ProcessControlBlock` 的 `group_exited` 与 `cached_user_token` 原子字段实现常规返回路径零进程锁（PR-43）。
4. **可选私有匿名首读共享零页（PR-55，`SHARED_ZERO_PAGE=1`）**：内核地址空间激活后常驻一枚已清零全局只读物理帧；开启 `shared_zero_page` 特性时，未锁定私有匿名区（`VmaBacking::Anonymous`）的首次用户态普通读缺页直接映射该只读零页，避免大范围只读扫描消耗大量物理帧。首次写入或 `mlock` 锁页复用 `make_writable` + 单页 TLB 刷新完成私有化，刷新完成后才释放零页引用；固定区、文件/ELF、共享匿名、首写与 `MLOCK_ONFAULT` 语义均保持严格隔离。

### 4.5 安全用户态访存

所有用户空间读写与清零操作均通过 `hx-arch::ArchUserAccess` 统一封装：RISC-V64 SMP 下使用单条 `lbu`/`sb`/`ld`/`sd` 内联汇编避免 Rust 内存模型未定义行为，LoongArch64 通过 DMW 直映安全访问。系统调用严格遵守“先拷贝用户路径/缓冲至内核，再获取子系统锁”的并发红线，杜绝持锁缺页引发的锁序反转。

---

## 五、指令集架构抽象层

### 5.1 双架构支持概览与解耦设计

`crates/hx-arch` 集中收口全部 RISC-V64 与 LoongArch64 硬件差异，通过编译期条件选择暴露统一的 `CurrentArch` 与六大 HAL Trait：

| Trait | 职责 | RISC-V64 实现要点 | LoongArch64 实现要点 |
|---|---|---|---|
| `ArchCpu` | 核号、本地关开中断、低功耗等待、IPI、SMP 启动与关机 | `tp` 核号、`sstatus.SIE`、`wfi`、OpenSBI HSM/sPI、`VIRT_TEST` | `CSR_CPUID`、`CRMD.IE`、`idle 0`、IOCSR Mailbox、ACPI GED S5 |
| `TrapFrameOps` | 统一访问 `pc`/`sp`/`ra`/`fp`/`tls`/系统调用号与参数/返回值 | 映射 `x[1/2/4/8/10..15/17]` + `f[32]/fcsr` + `kernel_hart` | 映射 `x[1/3/2/22/4..9/11]` + `f[32]/fcsr/fcc` |
| `ArchMmu` | 虚实直映转换、PTE 编解码、页表切换、本地与掩码 TLB 刷新 | Sv39 共享高半核（`0xffff_ffc0_0000_0000`）、根页表变更时切换 `satp`、`sfence.vma` + OpenSBI RFENCE（串行提交） | DMW `0x9000_...`/`0x8000_...`、配对页 PTE、`invtlb` + IPI 广播 |
| `ArchUserAccess` | 安全的用户态内存拷贝与 8/16/32/64 位标量原子读写 | SMP 单指令内联汇编 | DMW 直映受控访存 |
| `ArchSignalFrame` | Linux LP64 `rt_sigframe` 布局、`mcontext` 编解码与跳板指令 | 2048 B 最小栈 / 1088 B 帧，含 `sepc`、`x[1..32]` 与 `f[0..32]/fcsr` | 4096 B 最小栈 / 880 B 帧，含 `FPU_CTX` 魔数校验与浮点上下文 |
| `ArchIrqController` | 外部中断控制器初始化、使能、认领（claim）与完成（complete） | PLIC（`0x0c00_0000`）每核 S-mode 上下文 | EIOINTC + PCH-PIC 级联中断路由 |

### 5.2 硬件初始化与 SMP 多核引导

系统上电后，主核（Boot Hart）从 `_start` 汇编入口跳转至 `os/src/main.rs::rust_main()`，按顺序完成底层初始化并拉起所有从核：

```mermaid
flowchart LR
    BOOT["汇编入口 (_start)<br/>设置引导栈 / 启动映射"] --> BSS["clear_bss() &<br/>sync::init_hooks()"]
    BSS --> DTB["解析启动信息<br/>(RV64 FDT / LA64 fw_cfg)"]
    DTB --> MM["mm::init()<br/>动态堆 / 帧分配器 / 内核页表"]
    MM --> TRAP["trap::init() &<br/>PLIC / EIOINTC / 时钟"]
    TRAP --> SMP{"启用 SMP?"}
    SMP -->|是| WAKE["arch::boot_smp()<br/>RV64 OpenSBI HSM / LA64 IOCSR Mailbox"]
    WAKE -.-> SEC["从核 secondary_cpu_main()<br/>切内核页表 -> IRQ/时钟 -> run_tasks()"]
    SMP -->|否| FS["探测 EXT4/EasyFS &<br/>init_runtime_dirs() & net::init()"]
    WAKE --> FS
    FS --> INIT["add_initproc() -> run_tasks()"]
```

- **RISC-V64 SMP**：主核与从核在 `entry.S` / `smp_entry.S` 中通过 `boot_vm.S` 临时 1 GiB 页表（恒等 + 高半核）开启分页并跳转高半核；解析设备树（FDT，经 `phys_to_virt` 访问）提取 `hart_mask` 与 `timebase-frequency`，调用 OpenSBI HSM `hart_start` 传物理入口地址拉起从核；跨核 TLB 失效通过串行化提交 OpenSBI RFENCE 完成。
- **LoongArch64 SMP**：通过 QEMU `fw_cfg` 探测核数，主核借助 **IOCSR Mailbox** 与 **IPI** 唤醒从核进入 `_start_secondary`，并基于 IPI 实现跨核远程 TLB 失效广播与调度唤醒。

### 5.3 页表管理与双架构 PTE 编解码

Layer 0 `crates/hx-mm-types` 实现了纯安全（`#![forbid(unsafe_code)]`）的三层（9+9+9）通用页表 `GenericPageTable<C, M>`：
- **可插拔编解码器（`PteCodec`）**：`hx_arch::codec` 分别实现 RV64 Sv39（SMP 下预置 A/D 位）与 LA64 页表项的双向编解码，支持宿主机直接单测。
- **原子性与 OOM 回滚**：`GenericPageTable::map` 在分配缺失的中间页表时先完成分配再发布目录项；若中途物理帧耗尽（OOM），立即调用 `free_unpublished_table` 归还未发布页表帧，防止暴露半成品分支。
- **TLB 维护**：RV64 由硬件页表遍历器完成重填，软件通过 `sfence.vma` 与 OpenSBI RFENCE 维护一致性；LA64 配置 4 KiB 页大小、`pwcl`/`pwch` 与汇编 `__tlb_refill` 例程，跨核释放映射前同步等待远端用户态核退出并配合 `invtlb` 失效。

### 5.4 异常处理与外部中断分发

`hx-arch` 将两架构的硬件异常码（RV64 `scause` / LA64 `estat`）统一映射为平台无关的 `TrapCause` 枚举（`Syscall`、`LoadPageFault`、`StorePageFault`、`InstructionPageFault`、`TimerInterrupt`、`ExternalInterrupt(u32)`、`SoftwareInterrupt` 等），交由 `os/src/trap/mod.rs::trap_handler()` 分发。

外部中断在 `os/src/trap/irq.rs` 中通过 `IRQ_TABLE: IrqSpinLock<BTreeMap<u32, Arc<dyn IrqHandler>>>` 路由，并采用**单次最多 32 次的有界排空循环**防止中断风暴引发活锁：

```rust
// os/src/trap/irq.rs
pub fn dispatch_external_irqs() {
    for _ in 0..32 {
        let Some(irq) = arch::claim_irq() else { break; };
        let handler = IRQ_TABLE.lock().get(&irq).cloned();
        if let Some(handler) = handler {
            handler.handle_irq(irq);
        }
        arch::complete_irq(irq);
    }
}
```

### 5.5 上下文与浮点状态维护

`TrapFrameOps` 屏蔽了 RV64 与 LA64 寄存器编号差异（如 `sp` 分别对应 `x[2]` 与 `x[3]`、系统调用号分别对应 `x[17]` 与 `x[11]`），使系统调用与信号模块完全架构无关。

在多核抢占与跨核迁移场景下，若用户态陷入不保存硬件浮点寄存器，线程切换后同核运行的其他线程会破坏原线程的浮点状态（PR-41 四核验收曾偶发 RV64 `strtod_simple` 失败）。PR-42 已在 RV64 用户态陷入汇编（`crates/hx-arch/src/riscv64/trap.S`）、`TrapContext` 与 `ArchSignalFrame` 中全面补齐 **32 个浮点寄存器（`f[0..32]`）与 `fcsr`** 的保存与恢复，PR-44b 进一步在 trap 入口按 `sstatus.FS == Dirty` 懒保存浮点寄存器并降位为 `Clean`，兼顾跨核迁移正确性与非浮点路径效率。

---

## 六、设备抽象层与驱动

### 6.1 设备抽象设计

`crates/hx-driver-core`（Layer 0，零 `unsafe`）定义了四类统一设备契约，彻底解除主内核对具体硬件与 `easy-fs::BlockDevice` 的耦合：

```rust
// crates/hx-driver-core/src/lib.rs
pub trait BlockDevice: Send + Sync {
    fn block_size(&self) -> usize { SECTOR_SIZE }
    fn num_blocks(&self) -> u64;
    fn is_read_only(&self) -> bool { false }
    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> SysResult<()>;
    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()>;
    fn flush(&self) -> SysResult<()> { Ok(()) }
    fn read_page(&self, page_idx: u64, buf: &mut [u8; PAGE_BLOCK_SIZE]) -> SysResult<()>;
    fn write_page(&self, page_idx: u64, buf: &[u8; PAGE_BLOCK_SIZE]) -> SysResult<()>;
}

pub trait NetDevice: Send + Sync {
    fn mac_address(&self) -> [u8; 6];
    fn can_receive(&self) -> bool;
    fn receive(&self, buf: &mut [u8]) -> SysResult<usize>;
    fn transmit(&self, packet: &[u8]) -> SysResult<()>;
    fn irq_number(&self) -> Option<u32> { None }
}
```

此外，同级辅助函数 `validate_block_range()` 统一校验多扇区 I/O 的块对齐（非整块/零长返回 `EINVAL`）与容量越界（返回 `EIO`）；`CharDevice` 与 `IrqHandler` 分别抽象字符设备与外部中断回调。

### 6.2 总线探测与统一 VirtIO 驱动栈

HeXiXi 在双架构上统一采用 **`virtio-drivers 0.7.0`**（`os/src/drivers/`）：

- **双总线自动探测**：RISC-V64 探测 QEMU VirtIO MMIO 总线槽位，支持主块设备、第二块 EasyFS 持久化数据盘与 VirtIO 网卡；LoongArch64 通过 `os/src/drivers/pci.rs` 扫描 PCIe ECAM 配置空间，自动配置 BAR 地址并启用 `IO_SPACE | MEMORY_SPACE | BUS_MASTER`，构造 `PciTransport`。
- **零拷贝线性直映 DMA（`os/src/drivers/virtio_hal.rs`）**：`VirtioHal` 通过 `direct_dma_address()` 判断缓冲区是否完整落在内核线性直映射的物理连续 RAM 中（如 4 KiB 页缓存物理帧），命中时直接提交物理地址实现**零堆分配、零拷贝 DMA**；仅对内核栈或非直映射缓冲区回退至 bounce buffer。

### 6.3 异步块设备驱动

`os/src/drivers/block/virtio_blk.rs` 实现了支持**多在途请求并发（Multi In-Flight）**的非阻塞块设备驱动，短持 Level 5 队列锁提交 DMA 后立即释锁等待完成：

```rust
// os/src/drivers/block/virtio_blk.rs
struct Request {
    req: UnsafeCell<BlkReq>,
    resp: UnsafeCell<BlkResp>,
    result: IrqSpinLock<Option<Result<(), Error>>>,
    waiters: WaitQueue,
}

struct Queue {
    driver: Option<Driver>,
    in_flight: Vec<Option<InFlight>>, // 按 VirtIO token 索引在途请求
    pending: usize,
    flushing: bool,
}
```

- **RISC-V64 中断完成路径**：初始化时屏蔽 `virtio-drivers 0.7.0` 中未更新 `used_event` 的 `VIRTIO_F_RING_EVENT_IDX` 特性（防止首次完成之后抑制后续中断），向 `trap::register_irq()` 注册设备处理器；任务在 `wait_for()` 中经 `WaitQueue::wait_until_uninterruptible` 挂起，PLIC 磁盘中断到达后由 `service_queue()` 回收已完成 token 并精准唤醒对应等待者。
- **LoongArch64 与早期启动路径**：启动挂载尚未建立调度上下文前走短锁轮询；LA64 运行期在释放队列锁后轮询完成并在存在就绪任务时主动让权（`suspend_current_and_run_next`）。
- **显式刷盘屏障**：协商 `VIRTIO_BLK_F_FLUSH` 特性，支撑 `fsync`、`msync(MS_SYNC)` 与关机前脏数据落盘。

### 6.4 外部中断控制器

- **RISC-V64 PLIC（`crates/hx-arch/src/riscv64/plic.rs`）**：映射 `0x0c00_0000` 寄存器空间，为所有在线 Hart 配置 S-mode 阈值与外设中断优先级，提供标准 `claim` / `complete` 封装。
- **LoongArch64 EIOINTC + PCH-PIC（`crates/hx-arch/src/loongarch64/irq.rs`）**：完成级联中断控制器初始化、中断使能与认领路由，接入时钟与外部中断分发框架。

---

## 七、文件系统与页缓存

### 7.1 五层 VFS 架构

`crates/hx-vfs-core`（Layer 0，零 `unsafe`）构建了类 Linux 的五层 VFS 架构，以动态文件系统注册表取代了硬编码挂载枚举，并彻底切断 `OpenFile` 对网络、管道等子系统的反向依赖：

```mermaid
flowchart LR
    REG["FileSystemRegistry<br/>(动态注册表 + 挂载表)"] -->|mount| FS["FileSystem<br/>(SuperBlock)"]
    FS -->|root_dentry| D["Dentry (dcache)<br/>children / mounted_fs / mount_parent"]
    D -->|inode| I["Inode<br/>lookup / create / rename / read_at"]
    I -->|page_cache| PC["PageCacheView<br/>(4 KiB CachedPage)"]
    I -->|open| OF["OpenFile<br/>as_any() + pollable()"]
    OF -->|pollable| P["hx_sync::Pollable"]
```

核心目录项结构 `Dentry`（`crates/hx-vfs-core/src/dentry.rs`）维护正/负目录项缓存、挂载点栈与文件系统级原子命名空间写锁：

```rust
// crates/hx-vfs-core/src/dentry.rs
pub struct Dentry {
    namespace_write: Arc<SleepMutex<()>>,              // Level 1 文件系统级命名空间写锁
    location: RwSpinLock<Location>,                    // name / parent / connected
    pub fs: Weak<dyn FileSystem>,
    pub inode: IrqSpinLock<Option<Arc<dyn Inode>>>,    // None 表示负目录项缓存
    pub children: RwSpinLock<BTreeMap<String, Arc<Dentry>>>,
    pub mounted_fs: RwSpinLock<Option<Arc<dyn FileSystem>>>,
    mount_parent: RwSpinLock<Option<Weak<Dentry>>>,    // 反向挂载父指针，支持 .. 跨出挂载点
}
```

- **路径解析与挂载穿越**：`resolve_path` / `resolve_parent` 完整支持 `.`、`..` 跨出挂载点（`logical_parent()`）、末尾 `/` 强制目录检查、最多 40 层符号链接展开（超限返回 `ELOOP`）以及 `NAME_MAX = 255` / `PATH_MAX = 4096` 校验。
- **原子命名空间变更**：目录创建、删除与跨目录 `renameat2`（含 `RENAME_EXCHANGE` 与 `RENAME_NOREPLACE`）由 `namespace_write` 串行化，跨目录双锁按地址升序获取，根除 AB-BA 死锁。
- **零反向耦合**：`OpenFile` 仅提供通用 I/O、`as_any()` 向下转型与 `pollable()` 钩子，不再反向依赖 `net` 或 `epoll`。

### 7.2 16 分片动态自适应页缓存

`os/src/fs/page_cache.rs` 实现了挂接在 `Inode` 侧的 **16 分片条带化动态容量页缓存**（每分片独立 Level 3 `IrqSpinLock<Option<CacheShard>>`，支持 `lru`、`adaptive`、`none` 三种策略及 `PAGE_CACHE_FIXED_256=1` 基线模式，经 `/proc/page_cache` 与 `/proc/meminfo` 实时观测）：

```mermaid
flowchart LR
    FA["BitmapFrameAllocator<br/>FREE_FRAMES + 三级水位线"] -- "free < WMARK_LOW (防递归)" --> Reclaim["page_cache::reclaim_batch(n)<br/>16 分片非阻塞 try_lock 驱逐干净页"]
    FA -- "dynamic_capacity() 弹性容量" --> Shards["SHARDS[16] (Level 3 IrqSpinLock)<br/>(fs, inode, index) 条带化分片"]
    Shards --> Policy["Active / Inactive + Adaptive<br/>二次命中/Refault 晋升 · 顺序扫描旁路"]
    Shards -- "dirty >= 水位 / msync / fsync" --> WB["writeback_page (锁外刷盘)<br/>脏页版本号校验 + writable_mapping"]
```

- **水位驱动弹性容量（`dynamic_capacity()`）**：空闲帧 `≥ WMARK_HIGH` 时最高扩展至可用物理页的一半（上限 16,384 页 / 64 MiB）；低于 `WMARK_LOW` 时收缩至 256 页；低于 `WMARK_MIN` 时收缩至 128 页，主动让出物理内存给匿名页与进程栈。
- **Active / Inactive 与 `adaptive` 抗扫描污染**：新页默认进入 Inactive，二次命中或从幽灵历史（`History`）重入（refault）时晋升 Active；淘汰与回收优先驱逐 Inactive 尾部未固定干净页（`Arc::strong_count == 1`）。`adaptive` 模式通过 `ReadStream`（`SCAN_PAGES = 8`）识别顺序大文件扫描，分片满载时自动旁路冷页以保护热点工作集。
- **热点保护与压力回归（PR-64）** 默认策略仍为 `lru`。`lru` 和 `adaptive` 都先在分片内选择最久未用的可淘汰 Inactive 页，找不到时才考虑 Active 页。固定 256 页的 `hot_stride` 将 128 个热点预读两遍使其晋升，要求三轮跨步冷读后 384 次重访全部命中。动态容量的 `pressure` 只预读一遍，要求发生淘汰并计满 128 次重访，命中率随负载变化。两项均由 [RV64 单核回归](TEST_STATUS.md#pr-64页缓存热点与压力回归2026-12-14) 验证。
- **并发 Single-flight 与无丢脏回写**：`get_or_load` 为在途缺页登记 `LoadingPage`（内置 `WaitQueue`），同页并发 miss 仅触发一次磁盘读；回写时在**释放分片锁后**执行 Level 5 块设备写盘，通过脏页版本号校验防止回写窗口内的新写入被误清脏标，并在 `flush_range()` 中自动纳入可写 `MAP_SHARED` 映射页（`entry.writable_mapping`）。

### 7.3 文件系统实例

| 文件系统 | 挂载与定位 | 核心能力 |
|---|---|---|
| **原生可写 EXT4**（`os/src/fs/ext4/`） | 可写 EXT4 磁盘镜像 | 自主实现超级块/组描述符/extent 树生长与截断、CRC32C 元数据校验和、位图分配、目录项更新与脏页刷盘；写入关机后通过宿主机 `e2fsck -fn` 5 Pass 零错误校验 |
| **OverlayFS**（`os/src/fs/overlay.rs`） | 官方只读 EXT4 评测根盘 | 在只读下层 EXT4 上叠加可写内存层，支持大文件稀疏写、白名单删除（whiteout）、预算回收与 `MAP_SHARED`+`truncate`/`SIGBUS`，同时保持原盘只读不变 |
| **`tmpfs`** | `/tmp`、`/var/tmp`、`/dev/shm` | 内存文件系统，支持跨进程共享内存映射、`O_TMPFILE` 与 `MADV_REMOVE` 整页打洞 |
| **EasyFS**（`os/src/fs/persistent/`） | 第二块 VirtIO 盘 `/persist` | 跨重启持久化文件/目录、`rename`/`unlink`、`fsync`/`msync` 与盘上 ELF 执行 |

### 7.4 虚拟文件系统

- **`procfs`（`/proc`，`os/src/fs/procfs.rs`）**：提供全局 `/proc/meminfo`（含 `Cached` 与可回收 `MemAvailable`）、`/proc/cpuinfo`、`/proc/mounts`、`/proc/cmdline`、`/proc/page_cache`、`/proc/schedstat`、`/proc/sys/{kernel,fs,vm}`，以及进程/线程级 `/proc/self` 与 `/proc/<pid>/{cwd,exe,cmdline,stat,status,maps,mounts,fd,task}`（PR-42 修正 `/proc/<pid>/stat` 与 `task/<tid>/stat` 按所选线程报告睡眠/运行状态）。
- **`devfs`（`/dev`，`os/src/fs/devfs.rs`）**：提供 `/dev/null`、`/dev/zero`、`/dev/random`、`/dev/urandom`、`/dev/tty`、`/dev/console`、`/dev/rtc` 等设备节点。

### 7.5 管道、I/O 多路复用与权限管理

- **管道与命名 FIFO（`os/src/fs/pipe.rs`）**：默认 16 KiB 环形缓冲（支持 `F_SETPIPE_SZ` 动态扩容至最高 1 MiB，按有效 `CAP_SYS_RESOURCE` 权限判定），每条匿名管道分配独立 inode 并由读写两端共享（满足 `dup2` / `fstat` inode 一致性）；内置读写双 `HxWaitQueue` 与单调代际号，支持 `O_NONBLOCK`、EOF、`EPIPE`/`SIGPIPE` 以及 `splice`/`tee`/`vmsplice` 零拷贝传输。
- **I/O 多路复用（`os/src/syscall/epoll.rs`）**：`ppoll`/`pselect` 与 `epoll`（支持水平触发、`EPOLLET` 边沿触发与 `epoll_pwait` 临时信号掩码）全部经由 `OpenFile::pollable()` 统一接入回调事件体系。
- **权限与能力管理**：完整实现 POSIX DAC（`uid`/`gid`/`fsuid`/`fsgid`、附属组与 sticky bit 目录校验）、`chmod`/`chown`/`faccessat` 与 Linux Capability（放弃 root UID 时按 `keepcaps` 规则自动清除特权位）。

---

## 八、信号与进程间通信（IPC）

### 8.1 信号管理与跨架构信号帧

- **双层待决投递**：进程级 `PCBInner::signal_pending` 接收发往线程组的信号（`kill`），线程级 `TCBInner::pending_signals` 与 `signal_mask` 接收定向线程信号（`tgkill`/`tkill`）与同步硬件异常信号（`SIGSEGV`/`SIGBUS`/`SIGILL`/`SIGFPE`/`SIGTRAP`），并实现 `RLIMIT_SIGPENDING` 队列限额校验。
- **跨架构 `rt_sigframe` 与跳板返回**：返回用户态前检测到未屏蔽待决信号时，经 `hx-arch::ArchSignalFrame` 在用户栈（或 `sigaltstack` 备用栈）构造 Linux LP64 兼容的 `rt_sigframe`（双架构均保存通用寄存器与浮点状态），将返回地址指向 `rt_sigreturn` 跳板指令；用户处理函数返回后触发 `sys_rt_sigreturn` 完整恢复上下文与信号掩码。

### 8.2 可中断系统调用与 `SA_RESTART`

所有基于 `WaitQueue` 的阻塞系统调用（管道、Socket、`futex`、`epoll_pwait`、`ppoll`、`wait4`、`rt_sigsuspend`）均响应待决信号并返回 `Errno::EINTR`。若目标信号处理器配置了 `SA_RESTART` 标志，`trap_handler` 记录重启上下文，在用户态信号处理完成后自动回退 `pc` 与参数寄存器重新发起系统调用。

### 8.3 同步与 IPC 机制

| 机制 | 实现文件 | 核心能力 |
|---|---|---|
| **Futex** | `os/src/syscall/futex.rs` | 进程内私有键与跨进程共享物理地址键；`FUTEX_WAIT`/`WAKE`/`REQUEUE`/`CMP_REQUEUE`/`WAIT_BITSET`；`set_robust_list`/`get_robust_list` 及线程异常退出 `FUTEX_OWNER_DIED` 唤醒 |
| **SysV IPC** | `os/src/syscall/sysvipc.rs` | 共享内存（`shmget`/`shmat`/`shmdt`/`shmctl`）、信号量集（`semget`/`semop`/`semtimedop`/`semctl`）与消息队列（`msgget`/`msgsnd`/`msgrcv`/`msgctl`） |
| **事件描述符** | `os/src/syscall/eventfd.rs` | `eventfd2`、`timerfd_create`/`settime`/`gettime`、`signalfd4` 与 `memfd_create`，均实现 `Pollable` 无缝接入 `epoll` |
| **文件锁** | `os/src/syscall/lock.rs` | `flock` 与 `fcntl` POSIX 记录锁（`F_GETLK`/`F_SETLK`/`F_SETLKW`），关闭 fd 或进程退出时自动释放 |

---

## 九、网络模块

### 9.1 网络协议栈结构

网络子系统（`os/src/net/`）基于 `smoltcp` 构建 IPv4 TCP/UDP 协议栈，并独立实现了完整的 `AF_UNIX` 本地域套接字：

```mermaid
flowchart TB
    APP["用户态 Socket 系统调用 (socket/bind/listen/accept/connect/send/recv)"]
    subgraph VFS_NET["OpenFile + Pollable 统一接口"]
        SF["SocketFile (IPv4 TCP / UDP)"]
        UX["UnixSocket (AF_UNIX Stream/Dgram/SeqPacket)"]
    end
    NET["NETWORK: IrqSpinLock&lt;Option&lt;Network&gt;&gt; (Level 5)<br/>smoltcp::Interface / 端口分配 / closing 延迟队列"]
    DEV["EthernetDevice (os/src/net/device.rs)<br/>Loopback (127.0.0.1/8) + VirtIO NIC (10.0.2.15/24)"]
    IRQ["VirtIO 网卡外部中断 -> NetIrqHandler::handle_irq()"]

    APP --> SF & UX
    SF --> NET --> DEV
    IRQ -. "poll_from_irq() (try_lock)" .-> NET
```

### 9.2 全局网络状态与中断驱动轮询

`os/src/net/mod.rs` 中的 `NETWORK` 受 Level 5 `IrqSpinLock` 保护，统一管理 `smoltcp::Interface`、临时端口分配（`49152+`）、UDP 端口复用组与 `closing` 延迟挥手队列（避免对端停留在 `CloseWait`）。VirtIO 网卡初始化时自动注册 `NetIrqHandler`，中断到达后调用**非阻塞** `poll_from_irq()`：

```rust
// os/src/net/mod.rs
pub(crate) fn poll_from_irq() {
    if let Some(mut guard) = NETWORK.try_lock() {
        IRQ_POLL_PENDING.store(false, Ordering::Relaxed);
        if let Some(network) = guard.as_mut() {
            if network.socket_count != 0 || !network.closing.is_empty() {
                network.last_timer_poll = Some(timer::get_time_ms());
                network.poll();
            }
        }
    } else {
        IRQ_POLL_PENDING.store(true, Ordering::Release);
    }
}
```

若中断触发时 `NETWORK` 锁正被进程上下文持有，则仅置位原子标记 `IRQ_POLL_PENDING`，由后续 `poll()` 立即补刷，严格满足中断路径零自旋等待红线。PR-42 同步优化了 `sys_accept` 路径，将进程描述符表容量检查移至监听套接字与 `NETWORK` 锁之外，确保 `Level 4 → Level 5` 锁序在 `LOCKDEP=1` 下完全合规。

### 9.3 套接字抽象与本地域套接字

- **`SocketFile`（`os/src/net/socket.rs`）**：实现 `OpenFile` 与 `Pollable`，支持阻塞/`O_NONBLOCK` 收发、`shutdown` 半关闭、`MSG_PEEK`/`MSG_DONTWAIT`/`MSG_TRUNC` 以及 `iperf3` 所需的 `TCP_INFO`；即使 QEMU 未挂载物理网卡，内部回环（`127.0.0.1/8`）仍可完整驱动 TCP/UDP 通信。
- **`UnixSocket`（`os/src/net/unix.rs`）**：完整支持 `SOCK_STREAM`、`SOCK_DGRAM`、`SOCK_SEQPACKET`、文件系统路径绑定与抽象命名空间、`socketpair` 以及 `SO_PEERCRED` 对端凭证查询。

---

## 十、系统验证与性能评估

### 10.1 双架构与多核评测结果

本节汇总历史测量。官方盘基线截至 PR-42，后续性能对照分别标注版本与运行条件。[测试状态](TEST_STATUS.md)列出专项回归入口和内存实验记录。

**1. 2025 官方初赛原盘双架构核心矩阵（QEMU 11.1.3，1 GiB RAM，`--legacy-image --strict`，0 次内核 panic）**

| 测试组 | RISC-V64 (musl / glibc) | LoongArch64 (musl / glibc) | 验证状态（截至 PR-42） |
|---|---|---|---|
| `basic` | **102/102** / **102/102** | **102/102** / **102/102** | 单核 / 2 核 / 4 核 / `LOCKDEP=1` 均满分 |
| `busybox` | **54/55** / **54/55** | **54/55** / **54/55** | 单核 / 2 核 / 4 核一致（缺判分器硬编码项） |
| `lua` | **9/9** / **9/9** | **9/9** / **9/9** | 单核 / 2 核 / 4 核一致 |
| `libctest` | **217/220** / **179/220** | **217/220** / **179/220** | 单核 / 2 核 / 4 核全稳定（PR-42 根治 RV64 4 核 `strtod_simple`） |
| `libcbench` | **27/27 项** / **27/27 项** | **27/27 项** / **27/27 项** | 双核 5.95 s / 4.44 s（RV64）、3.11 s / 1.89 s（LA64） |
| `lmbench` | 完成（53.96 s / 51.21 s） | 完成（51.20 s / 53.69 s） | 双核与四核全通过 |
| `iozone`（20 项总分） | **28.97** / **29.00**（4 核 **32.33 / 32.91**） | **32.99** / **33.26**（4 核 **35.09 / 35.54**） | 多核吞吐持续提升 |
| `iperf` / `netperf` | **6/6** / **5/5** | **6/6** / **5/5** | 单核 / 2 核 / 4 核 20/20 全绿（PR-42 根治 LA64 4 核 `EBADF`） |
| `ltp`（1,394 项全跑完） | **741** (`3,767` pass) / **751** (`3,774` pass) | **746** (`3,759` pass) / **755** (`3,804` pass) | PR-42 四组净增 +9~+11 项，0 退化 |

**2. 专项可靠性与一致性验证**
- **可写 EXT4 一致性**：QEMU 用户态写入并关机刷盘后，宿主机 `e2fsck -fn` 5 Pass 校验 **0 错误**。
- **Debug Lockdep 回归**：双架构 4 核 `LOCKDEP=1` 内核通过 `test_exec_entry.sh`、`test_vfs_abi.sh`、`test_pipe_wait.sh`、`test_net_abi.sh --virtio`、`test_smp_scale.sh`（18/18）、`test_page_cache_reclaim.sh` 等专项回归，全程 **0 锁序违规、0 panic**。

### 10.2 关键性能基准

**1. 按需 ELF 加载与写时复制优化（RISC-V64 单核，256 MiB RAM，5 次中位数）**

| 基准场景 | 优化前基线 | 当前实现 | 提升效果 |
|---|---|---|---|
| ELF 按需冷启动（8 MiB 文件 / 32 MiB 内存） | 8,475 帧 / 16,412 扇区 / 2,124.1 ms | **268 帧 / 28 扇区 / 3.3 ms** | 冷启动延迟降低 **643×** |
| `fork → exec` CoW（40 MiB 驻留页） | 复制 10,504 页 / +41.2 MiB / 153.0 ms | **复制 1 页 / +1.1 MiB / 12.2 ms** | 延迟降低 **12.5×** |

**2. 回调式 `WaitQueue` 管道调度开销对比（RISC-V64，12 次间隔 15 ms 单字节写）**

| 模式 | 任务派发次数（轮询基线 → WaitQueue） | 主动让出重入队次数（轮询基线 → WaitQueue） |
|---|---|---|
| 单核 | 36 → **32** | 34 → **18** |
| 双核 | 207,792 → **43** | 207,790 → **29** |

**3. 双架构 2/4/8 核可扩展调度器压测对照（全局 FIFO → Per-CPU RunQueue + Work Stealing，3 轮中位数，18/18 通过，0 panic）**

| 架构与核数 | 管道与 CoW 耗时 | pthread 并发耗时 |
|---|---:|---:|
| RISC-V64 8 核 | 5,572 → **3,795 ms**（-31.9%） | 1,235 → **770 ms**（-37.7%） |
| LoongArch64 4 核 | 724 → **471 ms**（-34.9%） | 259 → **183 ms**（-29.3%） |
| LoongArch64 8 核 | 4,548 → **663 ms**（-85.4%，**6.86×**） | 4,303 → **231 ms**（-94.6%，**18.6×**） |

**4. 页缓存策略与动态分片对照（128 MiB 单核，32 MiB EXT4，512 B 扇区读取次数，越少越好）**

| 负载场景 | 固定 256 页 `none` | 固定 256 页 `lru` | 固定 256 页 `adaptive` | 动态 16 分片（`lru` / `adaptive`） |
|---|---:|---:|---:|---:|
| 32 页热点 + 顺序扫描 | 25,600 | 25,600（未命中 96） | **21,616（未命中 0）** | — |
| 128 页热点 + 顺序扫描 | 28,672 | 28,672（未命中 384） | 23,968（未命中 0） | **9,216（-67.9%，未命中 0）** |
| `reuse`（连续重读 128 页 × 3） | 3,072 | **1,024** | **1,024** | **1,024** |
| BusyBox 启动 8 次 | 1,192 | **239** | **239** | **239** |

在 4 核 128 MiB 低内存直接回收回归（`test_page_cache_reclaim.sh`）中，16 分片动态容量自动扩展至 `7,513` 页（驻留 `2,072` 页，Active `2,052` 页），匿名页分配压入低水位后自动收缩至 `259` 页并触发 `direct_reclaims=280`（LA64 双核 256 MiB 下触发 `312` 页回收），全程 **0 OOM panic**。

**5. 定向 TLB Shootdown 与 Per-CPU 帧缓存对照（双核 1 GiB，PR-39 → PR-40）**

| 平台与 libc | `lmbench` `fork+exit`（µs） | `lmbench` `fork+execve`（µs） | UnixBench `SPAWN`（lps） |
|---|---:|---:|---:|
| RV64 glibc | 942.00 → **783.29**（-16.8%） | 3,440.00 → **3,436.50** | 7,908 → **10,564**（+33.6%） |
| LA64 glibc | 959.00 → **921.17**（-3.9%） | 2,906.50 → **2,686.50**（-7.6%） | 19,197 → **19,482**（+1.5%） |
| LA64 musl | 397.50 → **385.00**（-3.1%） | 994.75 → 1,031.83 | 20,043 → **25,528**（+27.4%） |

**6. 内存子系统与 Sv39 共享高半核演进对照（RISC-V64，1 GiB，QEMU 7.2.22，PR-42 → PR-47）**

PR-43 ~ PR-47 依次落地热路径去双写/去锁、VMA 合并、独立 `ProcessMemory` 锁、Sv39 共享高半核、Binary Buddy + `Page` 描述符数组与简化 SLUB，单核与四核内存性能均实现大幅跃升：

| 基准项（`mem_bench` 16 MiB × 5 轮 / 官方 `libc-bench`） | PR-42 基线 | PR-47 实测 | 提升效果 |
|---|---:|---:|---|
| 1 GiB 可用物理帧池 | 509 MiB（130,398 页） | **1,008.8 MiB（258,260 页）** | **+98.2%**（释放静态大堆） |
| 裸 `getpid` 延迟（单核） | ~12.0 µs/call | **2.55 µs/call** | **-78.7%**（消除双 `satp` 刷新） |
| 匿名缺页延迟 / 总吞吐（单核） | 20,931 ns / 176.53 MB/s | **13,501 ns / 265.10 MB/s** | 延迟 **-35.5%**，吞吐 **+50.2%** |
| 离散 VMA 映射+触页 / 交错 `munmap`（单核） | 37,641 / 37,131 ns/vma | **23,369 / 21,736 ns/vma** | **-37.9%** / **-41.5%** |
| CoW 写缺页延迟 / 吞吐（单核，只读零缺页） | 28,117 ns / 138.93 MB/s | **20,572 ns / 189.88 MB/s** | 延迟 **-26.8%**，吞吐 **+36.7%** |
| 4 核并发匿名 `mmap+fault+munmap`（`mt_anon_t4`，中位数） | 192.27 MB/s（20,317 ns/页） | **381.47 MB/s（10,240 ns/页）** | **+98.4%（翻倍）** |
| `libc-bench` `b_malloc_sparse` / `b_malloc_bubble`（单核） | 0.505 s / 0.458 s | **0.245 s / 0.231 s** | **-51.5%** / **-49.6%** |
| `libc-bench` `b_malloc_big1` / `b_malloc_big2`（单核） | 0.122 s / 0.111 s | **0.075 s / 0.067 s** | **-38.8%** / **-39.9%** |
| `libc-bench` `b_malloc_thread_stress` / `thread_local`（单核） | 0.089 s / 0.086 s | **0.070 s / 0.061 s** | **-21.4%** / **-29.0%** |

**7. VMA 区间查询 `O(log V + K)` 优化对照（双架构，QEMU 10.0.2，PR-50）**

使用统一新版 `mem_bench --only advise`（64 / 512 / 4096 个带间隙离散 VMA，对末页循环执行 `MADV_DONTNEED`，`mincore` 校验未合并），在相同宿主机与 QEMU 10.0.2 下基线与候选内核交替冷启动（单核各 5 轮、四核各 3 轮，RV64 1 GiB / LA64 256 MiB，中位数，单位 `ns/call`）：

| 架构与核数 | `advise_64`（基线 → 候选） | `advise_512`（基线 → 候选） | `advise_4096`（基线 → 候选） | 4096 段降幅 |
|---|---:|---:|---:|---:|
| RV64 1 核（5 轮） | 7,093.87 → **5,101.60** | 20,988.44 → **5,255.16** | 150,456.72 → **5,418.79** | **-96.4%** |
| LA64 1 核（5 轮） | 11,815.26 → **11,740.17** | 16,445.26 → **11,985.55** | 52,497.70 → **11,996.07** | **-77.2%** |
| RV64 4 核（3 轮） | 8,833.20 → **6,081.72** | 23,016.33 → **5,933.01** | 155,456.88 → **5,900.16** | **-96.2%** |
| LA64 4 核（3 轮） | 11,257.30 → **10,569.88** | 15,670.46 → **11,127.05** | 51,967.80 → **11,204.53** | **-78.4%** |

优化后三档 VMA 规模下的单次调用延迟收敛为平坦的对数曲线，单核其余基准项（`anon`/`vma`/`mprotect`/`brk`/`cow`/`mt`）波动均在 ±4.3% 以内，全部回归与性能冷启动 0 panic。

**8. `fork` 驻留页遍历 VMA 复用对照（双架构，QEMU 10.0.2，PR-51）**

在 `VmaSpace::fork_child()` 与 `write_protect_private()` 中复用当前覆盖 VMA（双架构单核/四核交替冷启动各 5 次，共 40 次，中位数 `fork_return_us` 降幅）：

| 架构与核数 | 16 MiB 连续驻留 | 多 VMA 分散驻留 | 稀疏映射 |
|---|---:|---:|---:|
| RV64 1 核 | **-26.09%** | **-23.11%** | -4.31% |
| RV64 4 核 | **-14.35%** | **-21.66%** | -2.92% |
| LA64 1 核 | -2.61% | **-15.02%** | -3.20% |
| LA64 4 核 | **-14.39%** | **-22.41%** | -5.15% |

双架构混合 VMA（私有/共享/`MADV_WIPEONFORK`）、OOM 回滚以及 `LOCKDEP=1` 2/4/8 核并发压测 **18/18** 全通过，0 panic、0 锁序违规。PR-52 进一步以 60 次 AB/BA 配对冷启动复测确认分散 `fork` 三组 **10/10** 提速 14.53%～23.16%，四核连续 `fork` 提速 13.71%～16.71%。

**9. 按叶页表分组回收对照（双架构，QEMU 10.0.2，PR-54）**

`PageTable::unmap_leaf` 与 `VmaSpace::unmap` 分组回收在 40 对（80 次）AC/CA 交替冷启动下整体释放 **40/40 对全更快**（16 MiB 整体释放 `anon_fault_unmap.unmap_latency`，中位数，单位 `ns/page`）：

| 架构与核数 | 基线 A | 候选 C | 降幅 | C 较慢对数 |
|---|---:|---:|---:|---:|
| RV64 1 核 | 1,595.19 | **1,103.88** | **-30.80%** | 0/10 |
| RV64 4 核 | 1,685.05 | **1,156.24** | **-31.38%** | 0/10 |
| LA64 1 核 | 4,266.06 | **710.65** | **-83.34%** | 0/10 |
| LA64 4 核 | 4,244.92 | **644.84** | **-84.81%** | 0/10 |

**10. 私有匿名首读共享零页对照（双架构，QEMU 10.0.2，PR-55，`SHARED_ZERO_PAGE=1`）**

16 MiB（4,096 页）私有匿名区 40 对（80 次）AB/BA 交替冷启动，首读净耗帧均降低 **97.5%+**，读后稀疏写（每 64 页写 1 页）**40/40 对更快**，直接首写无稳定回退：

| 配置（10 对） | 首读净耗帧（A → B） | 读后稀疏写合计（µs/页） | 直接首写（µs/页） |
|---|---:|---:|---:|
| RV64 1 核 | 4,229 → **103（-97.56%）** | 20.89 → **17.68（-15.35%）** | 21.64 → 21.68（+0.21%） |
| RV64 4 核 | 4,225 → **103（-97.56%）** | 22.51 → **17.73（-21.27%）** | 22.57 → 21.64（-4.13%） |
| LA64 1 核 | 4,230 → **105（-97.52%）** | 17.14 → **13.96（-18.56%）** | 20.75 → 19.63（-5.40%） |
| LA64 4 核 | 4,226 → **103（-97.56%）** | 17.03 → **14.69（-13.74%）** | 20.57 → 20.77（+0.96%） |

---

## 十一、参考文献

- **rCore-Tutorial-v3** — 上游教学内核与基础框架：[https://github.com/rcore-os/rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)
- **RISC-V 特权架构与 SBI 规范** — Sv39 页表、OpenSBI HSM/RFENCE：[https://github.com/riscv/riscv-isa-manual](https://github.com/riscv/riscv-isa-manual) / [https://github.com/riscv-non-isa/riscv-sbi-doc](https://github.com/riscv-non-isa/riscv-sbi-doc)
- **LoongArch64 架构规范** — DMW 映射、TLB 重填、IOCSR Mailbox 与 EIOINTC：[https://loongson.github.io/LoongArch-Documentation/](https://loongson.github.io/LoongArch-Documentation/)
- **Linux 系统调用手册** — POSIX / Linux ABI 语义参考：[https://man7.org/linux/man-pages/man2/syscalls.2.html](https://man7.org/linux/man-pages/man2/syscalls.2.html)
- **开源 OS 架构思想参考** — ArceOS（多 Crate DAG 与依赖倒置）、Asterinas OSTD（`unsafe` 最小化收拢）、NoAxiom（双架构 HAL 与五层 VFS）、DragonOS / Linux（宏内核全局锁序）
- **OSComp 官方测试套件与评测规范** — [https://github.com/oscomp/testsuits-for-oskernel](https://github.com/oscomp/testsuits-for-oskernel)
- **仓库配套文档** — [构建与运行](BUILD.md)、[开发与测试指南](DEVELOPMENT.md)、[对接官方评测](oscomp-evaluation.md)、[测试状态](TEST_STATUS.md)、[参考链接](REFERENCES.md)
