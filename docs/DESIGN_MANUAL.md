# 核夕夕（HeXiXi OS）系统设计手册

> **Operating System Design Manual**  
> 基于 Rust 的双架构模块化宏内核操作系统（RISC-V64 / LoongArch64，支持 SMP 多核）  
> 仓库地址：[https://github.com/hexixi-os/HeXiXi](https://github.com/hexixi-os/HeXiXi)

---

## 目录

- [一、概述](#一概述)
  - [1.1 系统简介与设计路线](#11-系统简介与设计路线)
  - [1.2 系统整体架构](#12-系统整体架构)
  - [1.3 系统完成情况](#13-系统完成情况)
- [二、指令集架构抽象层与多核启动](#二指令集架构抽象层与多核启动)
  - [2.1 双架构解耦设计（`hx-arch`）](#21-双架构解耦设计hx-arch)
  - [2.2 启动流程与 SMP 多核引导](#22-启动流程与-smp-多核引导)
  - [2.3 异常与外部中断处理](#23-异常与外部中断处理)
- [三、并发基座与事件驱动模型](#三并发基座与事件驱动模型)
  - [3.1 同步原语与 Per-CPU 状态（`hx-sync`）](#31-同步原语与-per-cpu-状态hx-sync)
  - [3.2 回调式等待队列与统一事件模型](#32-回调式等待队列与统一事件模型)
  - [3.3 无大内核锁（BKL-Free）与全局锁序](#33-无大内核锁bkl-free与全局锁序)
  - [3.4 双核控制台双层串行化](#34-双核控制台双层串行化)
- [四、进程管理与任务调度](#四进程管理与任务调度)
  - [4.1 进程与线程控制块](#41-进程与线程控制块)
  - [4.2 任务状态与生命周期](#42-任务状态与生命周期)
  - [4.3 可扩展 SMP 调度器、切栈交接与低功耗等待](#43-可扩展-smp-调度器切栈交接与低功耗等待)
- [五、内存管理](#五内存管理)
  - [5.1 地址空间结构](#51-地址空间结构)
  - [5.2 堆分配器与物理页帧管理](#52-堆分配器与物理页帧管理)
  - [5.3 三层通用页表与 VMA 维护](#53-三层通用页表与-vma-维护)
  - [5.4 按需加载、写时复制与安全用户访存](#54-按需加载写时复制与安全用户访存)
- [六、设备抽象层与驱动](#六设备抽象层与驱动)
  - [6.1 设备契约抽象（`hx-driver-core`）](#61-设备契约抽象hx-driver-core)
  - [6.2 统一 VirtIO 驱动栈与总线探测](#62-统一-virtio-驱动栈与总线探测)
- [七、文件系统与页缓存](#七文件系统与页缓存)
  - [7.1 五层 VFS 架构（`hx-vfs-core`）](#71-五层-vfs-架构hx-vfs-core)
  - [7.2 统一分片动态页缓存与内存压力回收](#72-统一分片动态页缓存与内存压力回收)
  - [7.3 文件系统实例与虚拟文件](#73-文件系统实例与虚拟文件)
  - [7.4 管道、I/O 多路复用与权限管理](#74-管道io-多路复用与权限管理)
- [八、信号与进程间通信（IPC）](#八信号与进程间通信ipc)
  - [8.1 信号管理与跨架构信号帧](#81-信号管理与跨架构信号帧)
  - [8.2 同步与 IPC 机制](#82-同步与-ipc-机制)
- [九、网络模块](#九网络模块)
  - [9.1 网络协议栈结构](#91-网络协议栈结构)
  - [9.2 套接字抽象与中断驱动轮询](#92-套接字抽象与中断驱动轮询)
- [十、系统验证与性能评估](#十系统验证与性能评估)
  - [10.1 双架构与多核评测结果](#101-双架构与多核评测结果)
  - [10.2 关键性能基准](#102-关键性能基准)
- [十一、参考文献](#十一参考文献)

---

## 一、概述

### 1.1 系统简介与设计路线

**核夕夕（HeXiXi OS）** 是一款基于 Rust 语言开发的模块化宏内核操作系统，起源于教学内核 [rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)，面向全国大学生操作系统比赛（OSComp）双架构多核评测环境持续演进，现已支持在 QEMU 的 **RISC-V64（单核 / 2・4・8 核 SMP）** 与 **LoongArch64（单核 / 2・4・8 核 SMP）** 平台上稳定运行 Linux musl / glibc 用户态生态。

在架构选型上，HeXiXi 确立了四条核心工程路线：

1. **有栈内核线程 + 回调式事件驱动**：保留每任务独立内核栈与寄存器上下文切换模型，避免无栈协程跨 `.await` 持锁风险；在同步有栈模型上构建统一的 `Pollable` + 回调式 `WaitQueue` 事件底座，使管道、Socket、`epoll`/`ppoll`、`eventfd`/`timerfd`/`signalfd` 与外部中断全部事件驱动，消除忙等。
2. **核心基座独立 Crate + 清晰 DAG 分层**：将底层契约、调度算法、硬件抽象与并发基座拆分为 7 个独立 Workspace Crate（`hx-abi`、`hx-mm-types`、`hx-driver-core`、`hx-vfs-core`、`hx-sched`、`hx-arch`、`hx-sync`），Layer 0 契约与算法层开启 `#![forbid(unsafe_code)]` 且支持宿主机秒级 `cargo test`。
3. **集中收拢 `unsafe` 与架构差异**：全部硬件寄存器、汇编、页表编码、TLB 同步、信号栈帧与安全用户态访存收拢至 `hx-arch`；并发锁与 Per-CPU 状态收拢至 `hx-sync`。
4. **真多核可扩展并发（BKL-Free + Per-CPU 调度 + 分片动态页缓存）**：全仓移除大内核锁（BKL），通过显式 8 级全局锁序、Per-CPU RunQueue + Work Stealing、切栈后 `PostSwitch` 交接、远程 TLB Shootdown 与 16 分片内存压力感知页缓存，保障双架构 2/4/8 核并发的正确性与可扩展性。

### 1.2 系统整体架构

HeXiXi 自底向上划分为 **机器层、Layer 0 契约层、Layer 1 硬件与并发基座、Layer 2~4 内核子系统与装配层、用户应用层**。

```mermaid
flowchart TB
    USER["用户应用层 (User Apps / musl & glibc / oscomp_runner)"]

    subgraph KERNEL["HeXiXi 内核 (os + crates/)"]
        SYS["系统调用层 (os/src/syscall: 200+ Linux Syscalls)"]

        subgraph SUBSYS["内核子系统层 (os/src/)"]
            direction LR
            TASK["进程与调度<br/>task / trap / timer"]
            MM["内存管理<br/>mm (VMA/CoW/ELF)"]
            FS["文件系统与缓存<br/>fs (EXT4/Overlay/tmpfs/EasyFS)"]
            DRV["设备驱动<br/>drivers (VirtIO 0.7.0)"]
            NET["网络协议栈<br/>net (smoltcp/AF_UNIX)"]
            IPC["信号与 IPC<br/>signal / futex / SysV / epoll"]
        end

        subgraph L1["Layer 1: 硬件与并发基座 (crates/)"]
            ARCH["hx-arch<br/>RV64 / LA64 HAL & SMP & IRQ"]
            SYNC["hx-sync<br/>IrqSpinLock / RwSpinLock / SleepMutex / PerCpu / WaitQueue"]
        end

        subgraph L0["Layer 0: 纯契约与算法层 (#![forbid(unsafe_code)])"]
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

Workspace 目录组织如下：

| 目录 | 定位与职责 |
|---|---|
| `crates/hx-abi` | Layer 0：POSIX `Errno`、`SysResult<T>` 与 LP64 `#[repr(C)]` ABI 结构 |
| `crates/hx-mm-types` | Layer 0：`PhysAddr`/`VirtAddr`/`PPN`/`VPN`、`PteFlags` 与三层通用页表算法 |
| `crates/hx-driver-core` | Layer 0：4 KiB 多扇区 `BlockDevice`、`NetDevice`、`CharDevice`、`IrqHandler` |
| `crates/hx-vfs-core` | Layer 0：五层 VFS Trait、`FileSystemRegistry`、路径解析与 `PageCacheView` |
| `crates/hx-sched` | Layer 0：零堆分配侵入式 `FifoRunQueue`、`RoundRobin` 时间片与局部性选核算法 |
| `crates/hx-arch` | Layer 1：RV64/LA64 双架构 HAL、汇编入口、MMU/TLB、PLIC/EIOINTC、SMP 与信号帧 |
| `crates/hx-sync` | Layer 1：嵌套关中断锁、读写锁、可睡眠锁、`PerCpu` 与回调式 `WaitQueue`/`Pollable` |
| `os/src/` | Layer 2~4：内核启动装配、`mm`/`task`/`trap`/`fs`/`drivers`/`net`/`syscall` 子系统 |
| `easy-fs/` | 轻量持久化文件系统库（用于教学盘与 `/persist` 持久化数据盘） |
| `user/` & `tools/oscomp/` | 内嵌评测启动器 `oscomp_runner`、专项回归程序与 24 项官方矩阵脚本 |

### 1.3 系统完成情况

截至当前版本，HeXiXi 共实现 **200+ 条 Linux 系统调用**（212 个系统调用号定义、204 条分发入口），完整覆盖进程线程、内存映射、文件系统、网络套接字、信号处理、I/O 多路复用与 SysV IPC，在 RISC-V64 与 LoongArch64 双架构单核、2/4/8 核多核压测中均实现 **0 次内核 panic**，双架构单核/2 核/4 核均通过官方 2025 初赛 `basic` 满分（102/102）及全量 24 项评测矩阵验证。

| 子模块 | 核心实现情况 |
|---|---|
| **架构抽象层 (`hx-arch`)** | 统一 RV64 / LA64 六大 HAL Trait；支持双架构 2/4/8 核 SMP 启动与远程 TLB Shootdown（含 OpenSBI RFENCE 串行化与 LA64 安全同步）；支持 PLIC 与 EIOINTC+PCH-PIC 外部中断 |
| **并发与事件基座 (`hx-sync`)** | 无 BKL 并发架构；8 级全局锁序与零分配运行时 Debug Lockdep（`LOCKDEP=1`）；`IrqSpinLock` / `RwSpinLock` / `SleepMutex` / `PerCpu`；回调式 `WaitQueue` 与 `Pollable`；多核控制台双层串行化 |
| **进程管理与 SMP 调度 (`hx-sched`)** | `ProcessControlBlock` + `TaskControlBlock`；完整 `fork` / `clone` / `clone3` / `execve` / `wait4` / `waitid` / `pthread` 线程组与 `sched_setattr/getattr`；64B 对齐 Per-CPU RunQueue + 非阻塞 `try_lock` Work Stealing + 真实 `sched_setaffinity` 迁移 + 空闲核唤醒 IPI + `/proc/schedstat`；`PostSwitch` 无竞态切栈交接与 `wfi`/`idle 0` 低功耗等待 |
| **内存管理与压力感知** | 动态内核堆 + 位图物理页帧分配器（Per-CPU 64 帧 Frame Magazine、原子空闲统计、三级水位线 `WMARK_MIN/LOW/HIGH` 与防递归直接回收）；三层通用页表；基于活跃 CPU 位图的定向/批量 TLB Shootdown；两阶段无持锁阻塞缺页（`prepare_fault`/`finish_fault`）；按需 ELF 加载、CoW、VMA 拆分与 `mremap` |
| **设备驱动** | 统一 `virtio-drivers 0.7.0`（RV64 MMIO + LA64 PCI）；`VirtioHal` 线性直映射零拷贝 DMA；4 KiB 多扇区块设备非阻塞提交与异步完成（RV64 PLIC IRQ + `WaitQueue` / LA64 释锁让权）及 `FLUSH` 刷盘；VirtIO 网卡外部中断接入 |
| **文件系统与动态分片页缓存** | 五层 VFS + 动态 `FileSystemRegistry` + 文件系统级 `namespace_write` 锁（支持 `renameat2(RENAME_EXCHANGE/NOREPLACE)`）；可写 EXT4、只读 EXT4 + 内存 Overlay、`tmpfs`、EasyFS `/persist`、`/proc`、`/dev`；16 分片条带化动态容量 `PageCache`（Active/Inactive + `Adaptive` 抗扫描 + 并发缺页 Single-flight + 脏页版本校验回写 + 非阻塞 `reclaim_batch` 直接回收） |
| **信号与 IPC** | 完整 `rt_sigaction` / `rt_sigreturn` / `rt_sigsuspend` 与可中断系统调用重启；进程内/跨进程 `futex` + `robust_list`；管道与命名 FIFO；SysV SHM/SEM/MSG；`eventfd`/`timerfd`/`signalfd` |
| **网络模块** | `smoltcp` IPv4 TCP/UDP（回环 + VirtIO 网卡）；`AF_UNIX`（流式/数据报/顺序包、抽象命名空间）；中断驱动 `poll_from_irq()`；`ppoll` 与水平/边沿触发 `epoll` |

---

## 二、指令集架构抽象层与多核启动

### 2.1 双架构解耦设计（`hx-arch`）

为避免架构相关代码污染内核主逻辑，HeXiXi 将双架构差异收口至 Layer 1 的 `crates/hx-arch`，通过编译期目标架构选择暴露统一的 `CurrentArch` 类型与六大核心 Trait：

| Trait | 职责 | RISC-V64 实现要点 | LoongArch64 实现要点 |
|---|---|---|---|
| `ArchCpu` | 核号、本地关开中断、低功耗等待、IPI、SMP 启动与关机 | `tp` 核号、`sstatus.SIE`、`wfi`、OpenSBI HSM/sPI、`VIRT_TEST` | `CSR_CPUID`、`CRMD.IE`、`idle 0`、IOCSR Mailbox、ACPI GED S5 |
| `TrapFrameOps` | 统一访问 `pc`/`sp`/`ra`/`tls`/系统调用号与参数/返回值 | 映射 `x[1/2/4/8/10..15/17]` + `kernel_hart` | 映射 `x[1/3/2/22/4..9/11]` + `f[32]/fcsr/fcc` |
| `ArchMmu` | 虚实直映转换、PTE 编解码、页表切换、本地与全局 TLB 刷新 | 恒等直映、Sv39 PTE、`sfence.vma` + SBI RFENCE | DMW `0x9000_...` / `0x8000_...`、配对页 PTE、`invtlb` + IPI |
| `ArchUserAccess` | 安全的用户态内存拷贝与 8/16/32/64 位标量原子读写 | SMP 下使用单条 `lbu/sb/.../ld/sd` 内联汇编避免 UB | 通过 DMW 物理直映与受控访存接口访问 |
| `ArchSignalFrame` | Linux LP64 `rt_sigframe` 布局、`mcontext` 编解码与跳板指令 | 2048 B 最小栈 / 1088 B 帧，含 `sepc + x[1..32]` | 4096 B 最小栈 / 880 B 帧，含浮点上下文与魔数校验 |
| `ArchIrqController` | 外部中断控制器初始化、使能、认领（claim）与完成（complete） | PLIC（`0x0c00_0000`）每核 S-mode 上下文 | EIOINTC + PCH-PIC 级联中断路由 |

同时，`hx-arch` 遵循严格的无反向依赖原则：内核通过函数指针参数向 `hx-arch` 注入 `trap_from_kernel` 与从核入口 `secondary_cpu_main`，确保 `hx-arch` 仅依赖 Layer 0 的 `hx-abi` 与 `hx-mm-types`。

### 2.2 启动流程与 SMP 多核引导

系统上电后，主核（Boot Hart）从汇编入口进入 `os/src/main.rs::rust_main()`，按顺序完成底层初始化并拉起从核（Secondary Harts）：

```mermaid
flowchart LR
    BOOT["汇编入口 (_start)<br/>设置引导栈 / 启动映射"] --> BSS["clear_bss() &<br/>sync::init_hooks()"]
    BSS --> DTB["解析启动信息<br/>(RV64 FDT / LA64 fw_cfg)"]
    DTB --> MM["mm::init()<br/>动态堆 / 帧分配器 / 内核页表"]
    MM --> TRAP["trap::init() &<br/>PLIC / EIOINTC / 时钟"]
    TRAP --> SMP{"启用 SMP?"}
    SMP -->|是| WAKE["arch::boot_smp()<br/>RV64 SBI HSM / LA64 IOCSR Mailbox"]
    WAKE -.-> SEC["从核 secondary_cpu_main()<br/>切内核页表 -> IRQ/时钟 -> run_tasks()"]
    SMP -->|否| FS["探测 EXT4/EasyFS &<br/>init_runtime_dirs() & net::init()"]
    WAKE --> FS
    FS --> INIT["add_initproc() -> run_tasks()"]
```

- **RISC-V64 SMP**：解析 FDT 获取 `hart_mask` 与 `timebase-frequency`，通过 OpenSBI HSM `hart_start` 将从核引导至 `_start_secondary`，跨核 TLB 失效通过 OpenSBI RFENCE（`remote_sfence_vma`）同步。
- **LoongArch64 SMP**：通过 QEMU `fw_cfg` 探测核数，主核借助 **IOCSR Mailbox** 与 **IPI** 唤醒从核进入 `_start_secondary`，并支持基于 IPI 的跨核远程 TLB 失效广播。

### 2.3 异常与外部中断处理

所有陷入（Trap）经 `hx-arch` 统一转化为架构无关的 `TrapCause` 枚举（`Syscall`、`LoadPageFault`、`StorePageFault`、`InstructionPageFault`、`TimerInterrupt`、`ExternalInterrupt(u32)`、`SoftwareInterrupt` 等），再由 `os/src/trap/mod.rs::trap_handler()` 分发处理。

外部中断方面，内核在 `os/src/trap/irq.rs` 中维护平台无关的 `IRQ_TABLE: IrqSpinLock<BTreeMap<u32, Arc<dyn IrqHandler>>>`。收到外部中断时，执行有界排空循环（单次最多 32 次 `claim_irq -> handle_irq -> complete_irq`），防止中断风暴引发活锁：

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

---

## 三、并发基座与事件驱动模型

### 3.1 同步原语与 Per-CPU 状态（`hx-sync`）

`crates/hx-sync` 为多核内核提供完整的同步原语，并在启动早期通过静态函数指针表（`ArchHooks` / `TaskHooks`）注入架构中断控制与任务挂起/唤醒能力，支持在宿主机上使用 Mock 钩子直接运行并发单元测试：

| 原语 | 核心特性与适用场景 |
|---|---|
| `IrqGuard` | 每核维护 `(depth, saved_irq)`，支持嵌套与非 LIFO 乱序释放，仅在 `depth` 归零时恢复最外层中断状态 |
| `IrqSpinLock<T>` | 结合 `IrqGuard` 的自旋锁，持有期间屏蔽本核中断，防止进程上下文与中断上下文重入死锁 |
| `RwSpinLock<T>` | 写者优先读写自旋锁（`WRITER_WAITING` 标记阻止新读者插队），适用于 `PID2PCB`、`Dentry`、挂载表等读多写少路径 |
| `SleepMutex<T>` | 不屏蔽中断的可睡眠互斥锁，慢路径挂入内部 `WaitQueue`，适用于可能触发缺页或磁盘 I/O 的路径 |
| `PerCpu<T>` | 按 64 字节缓存行（`#[repr(align(64))]`）隔离每核槽位，消除多核伪共享，用于每核 `Processor` 与中断计数 |

### 3.2 回调式等待队列与统一事件模型

为避免传统忙等轮询（`yield` 空转）在多核下的调度爆炸，HeXiXi 在 `hx-sync` 中实现了回调式 `WaitQueue` 与统一的 `Pollable` Trait：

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
    fn poll_generations(&self) -> (u64, u64) { (0, 0) }
}
```

- `WaitQueue::register_callback` 注册持久回调并返回 `WaitToken`（析构时自动注销），支撑 `epoll` / `ppoll` 对管道、Socket、`eventfd`/`timerfd`/`signalfd` 的统一监听。
- `WaitQueue::wait_until(timeout_ns, cond)` 配合任务控制块中的原子 `wake_permit` 实现**零丢唤醒（Zero Lost-Wakeup）**阻塞等待：

```mermaid
sequenceDiagram
    participant W as 等待线程 (wait_until)
    participant WQ as WaitQueue (Level 6)
    participant TCB as TaskControlBlock (wake_permit)
    participant S as 唤醒方 (对端线程 / IRQ)

    W->>TCB: 清除 wake_permit = false
    W->>WQ: 登记一次性 WaitEntry
    W->>W: 复检条件 cond() == false
    par 竞态窗口：唤醒早于入睡
        S->>WQ: 取出 WaitEntry 并释放队列锁
        S->>TCB: 置 wake_permit = true 并尝试唤醒
    and 准备切出
        W->>TCB: 检查 wake_permit
        Note over W,TCB: 若已置位则直接消费并返回；否则置 Blocking 并切换
    end
```

### 3.3 无大内核锁（BKL-Free）与全局锁序

HeXiXi 已彻底移除早期教学内核遗留的大内核锁，所有多核并行路径严格遵守从高到低（**Level 0 → Level 7**）的偏序加锁规则，严禁逆序加锁：

| 锁级别 | 典型锁类型 | 覆盖对象 |
|---|---|---|
| **Level 0** | `RwSpinLock` / `SleepMutex` | 全局 `PID2PCB`、`FS_REGISTRY`、`MOUNTS` 挂载表 |
| **Level 1** | `RwSpinLock` / `IrqSpinLock` | VFS `Dentry` 子节点与挂载栈、`Inode` 写操作 |
| **Level 2** | `IrqSpinLock` / `RwSpinLock` | 进程地址空间 `MemorySet`（VMA 与用户页表） |
| **Level 3** | `IrqSpinLock` | `PageCache` 全局索引与脏页集合 |
| **Level 4** | `IrqSpinLock` | 进程控制块 `ProcessControlBlockInner`（`fd_table`、凭证、信号处理器等） |
| **Level 5** | `IrqSpinLock` | I/O 对象内部状态（`Pipe`、`NETWORK`、`VirtIOBlock`、`VirtioNetDevice`、`Epoll`） |
| **Level 6** | `IrqSpinLock` | `WaitQueue`、`TaskControlBlockInner`、定时器队列 |
| **Level 7** | `IrqSpinLock`（叶子锁） | `TASK_MANAGER` 就绪队列、`FRAME_ALLOCATOR`、`HEAP_ALLOCATOR`、`CONSOLE_LOCK` |

同时在代码审查与运行时双重强制四条并发红线：**禁止持自旋锁睡眠**、**禁止持锁访问用户态地址**、**同级双锁按 `Arc::as_ptr` 地址升序加锁**、**中断上下文仅允许获取 Level 5~7 关中断自旋锁**。

- **零分配运行时 Debug Lockdep（`crates/hx-sync/src/lockdep.rs`，`LOCKDEP=1`）**：默认构建下完全零开销；启用 `LOCKDEP=1` 后，为每核维护 16 层固定深度持锁栈，自动检测并拦截已标级锁的逆序加锁、同锁递归获取、持自旋锁进入阻塞/调度点，以及硬中断上下文获取不允许的锁；线程切出时自动将仍持有的睡眠锁记录暂存至内核栈（`SavedLocks`），切回（即使跨核迁移）时完整恢复，在宿主机单测（22/22）与双架构多核回归中实现零锁序违规。

### 3.4 双核控制台双层串行化

在多核并发输出场景下，同一进程的分段 `write(1, ...)` 容易与其他核输出交错。HeXiXi 采用**进程级 TTY 行缓冲（`tty_line_buf`，上限 1024 B，遇 `\n` 或 `fork`/`exec`/退出/阻塞前显式刷新）+ Level 7 `CONSOLE_LOCK` 串口叶子锁**的双层串行化方案，彻底消除多核控制台字符交错；而内核 `panic` 路径使用独立无锁 `RawConsole`，避免持锁崩溃导致自死锁。

---

## 四、进程管理与任务调度

### 4.1 进程与线程控制块

HeXiXi 区分**进程资源容器（`ProcessControlBlock`）**与**线程执行流（`TaskControlBlock`）**，通过 `Arc<PidHandle>` 基于 RAII 自动管理 PID/TID 生命周期：

- **`ProcessControlBlock`（`os/src/task/process.rs`）**：承载进程级共享资源，包括地址空间 `memory_set`、父子进程树（`parent: Option<Weak<PCB>>`、`children: Vec<Arc<PCB>>`、`child_waiters: HxWaitQueue`）、进程组与会话（`pgid`/`sid`）、完整 POSIX 凭证与能力集（`uid`/`euid`/`suid`/`fsuid`、`gid`/`egid`/`sgid`/`fsgid`、`groups`、`caps`）、文件描述符表 `fd_table` 与 `close_on_exec`、工作目录 `cwd` / `root`、`brk`/`mmap_top`、`resource_limits`、间隔定时器 `itimers`、信号处理器表 `signal_actions` 以及线程组列表 `tasks`。
- **`TaskControlBlock`（`os/src/task/task.rs`）**：承载线程私有执行状态，包括所属进程弱引用 `process`、独立内核栈 `kstack`（16 KiB）、Linux `linux_tid`、原子 `wake_permit`、陷入上下文页帧 `trap_cx_ppn`、内核上下文 `task_cx`、调度状态 `task_status`、多核切栈标志（`on_cpu` / `pending_wakeup`）、线程级信号掩码与待决位图、TLS/`clear_child_tid`/`robust_list` 以及 `wait_tokens`。

### 4.2 任务状态与生命周期

任务状态在 `Ready`、`Running`、`Blocking`（可中断等待或作业控制暂停）与退出态（`exit_code: Some(_)` / 进程 `is_zombie`）之间流转：

```mermaid
stateDiagram-v2
    [*] --> Ready: fork / clone / initproc
    Ready --> Running: fetch_task() 派发到 Hart
    Running --> Ready: 时间片耗尽 / sched_yield (PostSwitch::Requeue)
    Running --> Blocking: WaitQueue / futex / sleep (PostSwitch::Parked)
    Blocking --> Ready: wake_blocked_task() / 信号打断
    Running --> Exited: exit / exit_group (PostSwitch::Recycle)
    Exited --> [*]: 线程自回收 / 父进程 wait4 回收僵尸进程
```

- **初始进程加载**：内核内嵌 `oscomp_runner` ELF，启动后经 `task::add_initproc` 创建初始进程，按启动参数自动拉起对应评测组脚本或交互 Shell。
- **`fork` / `clone` / `execve`**：`fork` 复制页表并启用 CoW；`clone` 按标志位支持 `CLONE_VM` / `CLONE_THREAD` / `CLONE_SETTLS` / `CLONE_CHILD_CLEARTID` 以完整兼容 musl/glibc `pthread`；`execve` 替换地址空间、执行 `close_on_exec`、重置用户信号处理器并按 ELF 规范构造 `argc`/`argv`/`envp`/`auxv` 初始栈。
- **防死锁退出与回收**：针对无 BKL 环境下 `waitpid` 与子进程 `exit` 并发可能导致的 `parent↔child` AB-BA 死锁，统一约定锁序并借助 `child_waiters` 等待队列消除丢唤醒。

### 4.3 可扩展 SMP 调度器、切栈交接与低功耗等待

调度器由 Layer 0 纯算法 crate `crates/hx-sched`（`#![forbid(unsafe_code)]`）、每核 64 字节对齐的 **`RUN_QUEUES: PerCpu<IrqSpinLock<LocalRunQueue>>`**（Level 7 叶子锁）与 `PROCESSORS: PerCpu<IrqSpinLock<Processor>>` 协作驱动，取代了早期全局单一 FIFO 队列：

- **零分配就绪队列与局部性选核**：每个 TCB 预分配侵入式 `ReadyNode`，入队与出队期间零堆分配、零 `Arc` 析构；入队通过 `hx_sched::select_cpu` 在 `cpu_affinity & online_hart_mask()` 内结合 `last_cpu` 局部性与无锁负载计数选核，同时打通 `sched_setaffinity` / `sched_getaffinity` 真实核亲和性与跨核迁移。
- **无死锁 Work Stealing 与精准 IPI 唤醒**：当本地队列为空时，轮询其他在线核并通过**非阻塞 `try_lock()`** 仅窃取队尾满足 `ready_affinity` 的任务，严禁同时持有两把 RunQueue 锁；跨核入队命中远端空闲核（`is_idle == true`）时立即通过 `arch::send_ipi` 唤醒，消除等待定时中断的延迟，并经 `/proc/schedstat` 暴露每核 `dispatches`/`steals`/`ipi_wakes`/`migrations`/`idle_entries` 统计。
- **`PostSwitch` 安全切栈交接**：在真多核环境下，如果任务在**离开自身内核栈之前**就被放回就绪队列，另一核可能立刻将其取走并在同一内核栈上并发运行导致栈破坏。HeXiXi 保留并强化 **`PostSwitch` 延迟交接机制**（`os/src/task/processor.rs`）彻底根治该竞态：

```rust
// os/src/task/processor.rs
pub(super) enum PostSwitch {
    Requeue(Arc<TaskControlBlock>), // 时间片让出：切回 idle 栈后再入队
    Parked(Arc<TaskControlBlock>),  // 阻塞挂起：切回 idle 栈后检查 pending_wakeup
    Recycle(Arc<TaskControlBlock>), // 线程退出：切回 idle 栈后再 drop 释放内核栈
}
```

- 任务切出时先在 `Processor::post_switch` 登记动作，随后调用 `__switch` 切回本核 `idle_task_cx`。
- 切回 `run_tasks()` 循环后，由 `finish_post_switch()` 清除 `on_cpu = false` 并安全执行入队、补唤醒（若阻塞窗口内收到 `pending_wakeup`）或析构释放。
- 当就绪队列为空时，空闲核先排空外部中断、检查到期定时器与活跃网络事件；若仍无可运行任务，则装填下一次定时中断并执行 `arch::wait_for_interrupt()`（RV64 `wfi` / LA64 `idle 0`）进入低功耗等待。

---

## 五、内存管理

### 5.1 地址空间结构

HeXiXi 采用内核与用户独立的页表根（由 `MemorySet` 维护），在用户陷入时通过 `TRAMPOLINE` 跳板页完成上下文保存与内核页表切换：

- **内核地址空间**：
  - **RISC-V64**：采用恒等直映，依次映射内核 `.text`（R/X）、`.rodata`（R）、`.data`/`.bss`（R/W）、物理 RAM 区域、MMIO 外设区域（UART/VirtIO/PLIC/`VIRT_TEST`）以及高位 `TRAMPOLINE` 页。
  - **LoongArch64**：利用硬件直接映射窗口（DMW0 `0x8000_...` 非缓存 MMIO、DMW1 `0x9000_...` 可缓存内存）直接访问物理内存，无需为内核建立大规模直映页表。
- **用户地址空间**（`USER_END = 1 << 38`）：

| 区域 | 布局与管理方式 | 权限 |
|---|---|---|
| 用户程序 ELF 段（及动态链接器） | 按 ELF `PT_LOAD` 虚拟地址布局，支持 PIE 与高地址非 PIE，按需缺页加载 | R / R+X / R+W |
| 用户堆（`brk`） | 位于 ELF 镜像之上，按页向上扩展 | R, W |
| 内存映射区（`mmap` / 共享内存） | 由 `VmaSpace` 管理，支持 `MAP_FIXED`、VMA 拆分与 `mremap` | 按 `prot` 指定 |
| 用户栈（`stack`） | 线程主栈默认 `USER_STACK_SIZE = 1 MiB` | R, W |
| 线程 `TrapContext` 与 `TRAMPOLINE` | 位于地址空间顶端（`TRAMPOLINE - PAGE_SIZE` 及 `TRAMPOLINE`） | 内核访问 / R+X |

### 5.2 堆分配器与物理页帧管理

- **动态内核堆（`os/src/mm/heap_allocator.rs`）**：基于 `buddy_system_allocator::LockedHeap`。启动时依据 DTB / `fw_cfg` 探测到的实际物理内存大小，从 `ekernel` 之后动态划出**可用 RAM 的一半（夹在 `64 MiB ~ 512 MiB` 区间）**作为内核堆，避免大文件或多进程场景下的堆溢出。
- **物理页帧分配器、Per-CPU 帧缓存与内存压力水位线（`os/src/mm/frame_allocator.rs`）**：将内核堆末尾至 `ram_end` 的全部物理内存以 4 KiB 粒度交由 `BitmapFrameAllocator` 管理。分配器在全局空闲栈与原子位图（实时拦截重复释放与非法页号）之上，为每个 CPU 配置 **64 帧本地 Frame Magazine**（快路径本地关中断无锁分配/释放，常规以 16 帧批量补充/归还；全局空闲表为空时立即释放 Level 7 锁并跨核无锁 `steal()` 窃取其他 CPU 缓存帧），同时维护全局无锁原子统计（`TOTAL_FRAMES`/`FREE_FRAMES`）与三级水位线（`WMARK_MIN` 2% / `WMARK_LOW` 6% / `WMARK_HIGH` 12%），并借助 RAII 句柄 `FrameTracker` 杜绝内存泄漏。当 `FREE_FRAMES < WMARK_LOW` 或分配失败时，`frame_alloc()` 在锁外经由每核防递归守卫（`PerCpu<AtomicBool>`）触发 `page_cache::reclaim_batch()` 批量直接回收干净页。

### 5.3 三层通用页表与 VMA 维护

Layer 0 的 `crates/hx-mm-types` 实现了完全安全（`#![forbid(unsafe_code)]`）的三层（9+9+9）通用页表 `GenericPageTable<C, M>`，通过可插拔的 `PteCodec` 适配 RV64 Sv39 与 LA64 页表项格式，并在页表分配 OOM 时自动回滚未发布的中间目录页。

用户地址空间 `MemorySet` 内部将固定映射区（`areas: Vec<MapArea>`）与灵活虚拟内存区（`vmas: VmaSpace`）统一管理，其中 `VmaBacking` 抽象了四类后备存储：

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
    },
    Executable {
        image: Arc<ElfImage>,
        address: usize,
    },
}
```

该设计天然支持 `munmap`/`mprotect` 对任意区间执行 **VMA 拆分与权限修改**、`mremap` 原地扩缩或搬迁（含 `MREMAP_FIXED` 预分配与回滚），以及共享文件截断后的跨 EOF `SIGBUS` 语义。

### 5.4 按需加载、写时复制与安全用户访存

1. **两阶段无持锁阻塞缺页与按需 ELF 加载**：`execve` 仅解析 ELF 头、程序头及 `PT_INTERP` 解释器，将代码/数据段登记为 `VmaBacking::Executable` 而不立即读盘拷贝；缺页处理（含 `handle_user_page_fault`、`resolve_user_page`、`futex` 固定页与 `mlock`）统一采用 `prepare_fault` → **释放进程 `IrqSpinLock` 后加载文件/Overlay/ELF 后备页** → `finish_fault` 复核安装的二阶段路径，既使冷启动延迟降低两个数量级，又杜绝了持自旋锁进入 `OverlayFS::SleepMutex` 的锁序风险。
2. **写时复制（Copy-on-Write）与定向/批量 TLB Shootdown**：`fork` 复制可写页面时，不复制物理帧内容，而是共享 `Arc<FrameTracker>` 并将父子双方的页表项降权为只读；发生写缺页时，若引用计数为 1 则直接恢复写权限，否则分配新帧拷贝并重映射。同时，每个用户地址空间维护 `AddressSpaceTlb`（`active_cpus: Arc<AtomicUsize>`，调度切入/切出无锁登记）与 `TlbBatch`：单核活跃进程免发跨核 IPI，跨核活跃时 ≤16 页按页定向失效、>16 页或拆除中间页表页时仅向活跃 CPU 集合执行全刷。
3. **安全用户态访存**：内核通过 `hx-arch::ArchUserAccess` 统一封装用户态读写与清零操作；系统调用进入时先校验指针合法性并将数据拷入内核缓冲，遵循“禁止持锁访问用户态地址”并发红线，避免持锁缺页引发死锁。

---

## 六、设备抽象层与驱动

### 6.1 设备契约抽象（`hx-driver-core`）

`crates/hx-driver-core`（Layer 0，零 `unsafe`）将主内核与具体硬件及 `easy-fs` 彻底解耦，定义了四类核心设备 Trait：

| Trait | 核心方法 | 说明 |
|---|---|---|
| `BlockDevice` | `block_size`、`num_blocks`、`read_blocks`、`write_blocks`、`flush`、`read_page`、`write_page` | 原生支持 4 KiB（8 扇区）多扇区批量 DMA 与显式刷盘；只读盘拒绝写入返回 `EROFS` |
| `NetDevice` | `mac_address`、`can_receive`、`receive`、`transmit`、`irq_number` | 解耦 `smoltcp` 网卡适配层与底层 VirtIO 驱动 |
| `CharDevice` | `read_char`、`write_char`、`ioctl`、`irq_number` | 面向 UART / RTC 等字符设备的统一接口 |
| `IrqHandler` | `handle_irq(irq: u32)` | 供 `trap/irq.rs` 外部中断路由表调用的设备回调 |

### 6.2 统一 VirtIO 驱动栈与总线探测

HeXiXi 在双架构上统一采用 **`virtio-drivers 0.7.0`**（`os/src/drivers/`）：

- **传输层自动适配**：RISC-V64 探测 QEMU VirtIO MMIO 总线槽位（支持主块盘、第二块持久化数据盘与 VirtIO 网卡）；LoongArch64 通过 `os/src/drivers/pci.rs` 枚举 PCIe ECAM 配置空间，配置 BAR 地址与总线主控权限并初始化 `PciTransport`。
- **零拷贝线性直映 DMA HAL（`VirtioHal`）**：通过 `direct_dma_address` 校验缓冲区是否完整落于内核线性直映射物理连续 RAM 区域（如页缓存 4 KiB 帧），满足时直接提交物理地址实现零堆分配、零拷贝 DMA；仅对内核栈等非直映射或跨页别名缓冲区回退到 bounce buffer。
- **异步块设备与中断驱动网卡**：`VirtIOBlock` 改用非阻塞提交接口（`read_blocks_nb`/`write_blocks_nb`），短持 Level 5 `IrqSpinLock` 提交请求并登记在途槽位后立即释放锁——RV64 屏蔽 `virtio-drivers 0.7.0` 未更新 `used_event` 的 `EVENT_IDX` 特性并接入 PLIC 外部中断 + `WaitQueue` 唤醒，LA64 在轮询完成间让出 CPU，启动挂载早期自动使用短锁轮询；同时支持 `VIRTIO_BLK_F_FLUSH` 刷盘屏障。`VirtioNetDevice` 在网卡初始化时自动注册 `NetIrqHandler` 至外部中断控制器，实现中断驱动收包。

---

## 七、文件系统与页缓存

### 7.1 五层 VFS 架构（`hx-vfs-core`）

HeXiXi 在 `crates/hx-vfs-core` 中构建了类 Linux 的五层 VFS 抽象，以动态注册表取代了硬编码文件系统枚举，并消除了 `OpenFile` 对网络/管道等具体子系统的反向依赖：

```mermaid
flowchart LR
    REG["FileSystemRegistry<br/>(动态注册表 + 挂载表)"] -->|mount| FS["FileSystem<br/>(SuperBlock)"]
    FS -->|root_dentry| D["Dentry (dcache)<br/>children / mounted_fs / mount_parent"]
    D -->|inode| I["Inode<br/>lookup / create / rename / read_at"]
    I -->|page_cache| PC["PageCacheView<br/>(4 KiB CachedPage)"]
    I -->|open| OF["OpenFile<br/>as_any() + pollable()"]
    OF -->|pollable| P["hx_sync::Pollable"]
```

- **路径解析、挂载穿越与原子命名空间锁**：`Dentry` 维护正/负目录项缓存、挂载栈（`mounted_fs`）、父挂载指针（`mount_parent`）以及文件系统级 `namespace_write: Arc<SleepMutex<()>>`（串行化目录创建/删除/跨目录 `renameat2(RENAME_EXCHANGE/NOREPLACE)`，消除跨目录 AB-BA 死锁）；`resolve_path` 完整支持 `.`、`..` 跨出挂载点、末尾 `/` 目录检查、最多 40 层符号链接展开（超限返回 `ELOOP`）以及 `NAME_MAX` / `PATH_MAX` 校验。
- **零反向耦合**：`OpenFile` 仅提供通用 I/O、`as_any()` 向下转型与 `pollable()` 钩子，使 `os/src/fs/` 不再反向依赖 `net` 或 `epoll`。

### 7.2 统一分片动态页缓存与内存压力回收

`os/src/fs/page_cache.rs` 实现了挂接在 `Inode` 侧的 **16 分片条带化动态页缓存**（按 `(fs, inode)` 哈希偏移 + `page_index` 条带化映射至 16 个独立 Level 3 `IrqSpinLock<Option<CacheShard>>`，支持 `lru` / `adaptive` / `none` 策略及 `PAGE_CACHE_FIXED_256=1` 固定容量基线，并经 `/proc/page_cache` 与 `/proc/meminfo` 暴露实时命中/分片/Active・Inactive/直接回收/水位线统计）：

- **水位驱动动态容量**：`dynamic_capacity()` 实时读取物理页帧 `FREE_FRAMES` 与 `WMARK_MIN/LOW/HIGH`，内存充裕时最高可扩展至可用物理页的一半（上限 16,384 页 / 64 MiB），内存紧张时自动收缩并在 `admit()` 与 `reclaim_batch()` 中归还物理帧。
- **Active / Inactive 与 `adaptive` 抗扫描污染**：新页默认入 Inactive，二次命中或幽灵历史重入（refault）晋升 Active，淘汰与回收优先驱逐 Inactive 尾部未固定干净页；`adaptive` 模式结合 `ReadStream` 顺序流检测器（`SCAN_PAGES = 8`）在分片满载时旁路冷扫描流，防止大文件顺序读冲刷热工作集。
- **并发 Single-flight 与无丢脏回写**：`get_or_load` 为正在加载中的 `FilePageKey` 登记 `LoadingPage`（内置 `WaitQueue`），同一文件页并发 miss 仅触发一次磁盘读取，加载完成后共享同一 `Arc<FrameTracker>`（失败时清理并唤醒重试）；`reclaim_batch(target)` 全程仅对 16 个分片执行非阻塞 `try_lock()` 轮询驱逐干净页，零磁盘 I/O、零阻塞等锁；脏页回写（`writeback_some` / `flush_dirty_batch` / `flush_range`）在释放分片锁后执行 Level 5 块设备写盘，并引入脏页版本号校验，确保回写窗口内并发新写入的脏页不会被错误标记为干净。

### 7.3 文件系统实例与虚拟文件

| 文件系统 / 挂载点 | 实现说明 |
|---|---|
| **EXT4（可写 / 只读）** | 自主实现 EXT4 解析与写入（extent 树、目录项、多扇区 4 KiB 读、脏页刷盘）；写入关机后通过宿主机 `e2fsck -fn` 5 Pass 零错误校验 |
| **OverlayFS（`/` 评测兼容）** | 在只读 EXT4 评测原盘上叠加可写内存层，支持大文件稀疏写、白名单删除与内存预算回收，同时保持下层原盘只读不变 |
| **`tmpfs`** | 挂载于 `/tmp`、`/var/tmp`、`/dev/shm`，支持跨进程共享内存文件与 `O_TMPFILE` |
| **EasyFS（`/persist`）** | 挂载第二块 VirtIO 数据盘，提供跨重启持久化文件、目录、重命名与 `fsync`/`msync` |
| **`procfs`（`/proc`）** | 提供 `/proc/meminfo`（含 `Cached` 与可回收 `MemAvailable`）、`/proc/schedstat`、`/proc/page_cache`、`/proc/mounts`、`/proc/cmdline`、`/proc/sys/{kernel,fs,vm}` 及 `/proc/<pid>/{exe,maps,mounts,fd,task,status}` |
| **`devfs`（`/dev`）** | 提供 `/dev/null`、`/dev/zero`、`/dev/random`、`/dev/urandom`、`/dev/tty`、`/dev/rtc` 等设备节点 |

### 7.4 管道、I/O 多路复用与权限管理

- **管道与命名 FIFO（`os/src/fs/pipe.rs`）**：环形缓冲（默认 16 KiB，支持 `F_SETPIPE_SZ` 调整至最高 1 MiB）内置读写双 `HxWaitQueue` 与单调就绪代际号（`read_gen`/`write_gen`），完整支持 `O_NONBLOCK`、EOF、`SIGPIPE`/`EPIPE` 以及 `splice`/`tee`/`vmsplice` 零拷贝传输。
- **I/O 多路复用（`os/src/syscall/epoll.rs`）**：`ppoll`/`pselect` 与 `epoll`（支持水平触发与 `EPOLLET` 边沿触发、`epoll_pwait` 临时信号掩码）全部通过 `OpenFile::pollable()` 统一接入，避免重复实现监听逻辑。
- **权限管理**：实现 POSIX 自主访问控制（DAC，含 `uid`/`gid`/`fsuid`/`fsgid`、附属组与 sticky bit 目录校验）、`chmod`/`chown`/`faccessat` 以及 Linux Capability（放弃 root UID 时按 `keepcaps` 规则清除权限位）。

---

## 八、信号与进程间通信（IPC）

### 8.1 信号管理与跨架构信号帧

- **双层信号投递**：进程级 `signal_pending` 处理发往线程组的信号，线程级 `pending_signals` 与 `signal_mask` 处理定向线程信号（`tgkill`）与同步故障信号（`SIGSEGV`、`SIGBUS`、`SIGILL`、`SIGFPE`、`SIGTRAP`）。
- **用户态信号执行与返回**：在返回用户态前检测到未屏蔽的待决信号时，内核通过 `hx-arch::ArchSignalFrame` 在用户栈（或 `sigaltstack` 备用栈）构造 Linux 兼容的 `rt_sigframe`，将返回地址指向架构相关的 `rt_sigreturn` 跳板指令；用户 handler 返回后触发 `sys_rt_sigreturn` 完整恢复上下文。
- **可中断系统调用重启**：对于因信号返回 `EINTR`（`-4`）且配置了 `SA_RESTART` 的可重启系统调用，`trap_handler` 记录 `Restart` 信息并在信号处理完成后自动回退 `pc` 与参数寄存器重新执行。

### 8.2 同步与 IPC 机制

| 机制 | 实现要点 |
|---|---|
| **Futex（`os/src/syscall/futex.rs`）** | 支持进程内私有与跨进程共享（基于物理地址键）`FUTEX_WAIT`/`WAKE`/`REQUEUE`/`CMP_REQUEUE`/`WAIT_BITSET`；支持 `set_robust_list` 与线程异常退出时的 `FUTEX_OWNER_DIED` 唤醒 |
| **SysV IPC（`os/src/syscall/sysvipc.rs`）** | 完整实现共享内存（`shmget`/`shmat`/`shmdt`/`shmctl`）、信号量集（`semget`/`semop`/`semtimedop`/`semctl`）与消息队列（`msgget`/`msgsnd`/`msgrcv`/`msgctl`） |
| **事件文件描述符（`os/src/syscall/eventfd.rs`）** | 实现 `eventfd2`、`timerfd_create`/`settime`/`gettime`、`signalfd4` 与 `memfd_create`，均实现 `Pollable` 以无缝融入 `epoll` |
| **文件锁（`os/src/syscall/lock.rs`）** | 实现 `flock` 与 `fcntl` POSIX 记录锁（`F_GETLK`/`F_SETLK`/`F_SETLKW`），进程关闭 fd 或退出时自动释放 |

---

## 九、网络模块

### 9.1 网络协议栈结构

网络子系统（`os/src/net/`）基于 `smoltcp` 构建 IPv4 协议栈，同时独立实现了完整的 `AF_UNIX` 本地域套接字：

- **传输与链路层（`os/src/net/device.rs`）**：`EthernetDevice` 统一封装内部软件回环（`127.0.0.1/8`）与 VirtIO 物理网卡（默认 guest `10.0.2.15/24`、gateway `10.0.2.2`）；即使 QEMU 未挂载网卡，回环 TCP/UDP 仍可正常工作。
- **全局网络状态（`NETWORK`）**：受 Level 5 `IrqSpinLock` 保护，统一管理 `smoltcp::Interface`、临时端口分配（49152+）、端口复用与延迟关闭队列（`closing`，处理 `FIN` 挥手超时回收）。
- **`AF_UNIX` 域套接字（`os/src/net/unix.rs`）**：支持 `SOCK_STREAM`、`SOCK_DGRAM`、`SOCK_SEQPACKET`，兼容文件系统路径绑定与抽象命名空间、`socketpair` 以及 `SO_PEERCRED` 对端凭证查询。

### 9.2 套接字抽象与中断驱动轮询

`SocketFile` 与 `UnixSocket` 均实现 `OpenFile` 与 `Pollable` Trait，遵循“万物皆文件”原则接入常规 `read`/`write`/`close` 与 `ppoll`/`epoll`：

- 支持阻塞与 `O_NONBLOCK` 非阻塞收发、`shutdown` 半关闭、`MSG_PEEK`/`MSG_DONTWAIT`/`MSG_TRUNC` 以及 `iperf3` 依赖的 `TCP_INFO` 选项。
- **中断驱动与非阻塞轮询**：VirtIO 网卡注册外部中断后，中断处理函数 `NetIrqHandler::handle_irq` 调用非阻塞的 `poll_from_irq()`（内部使用 `NETWORK.try_lock()`，若锁正被进程上下文持有则置位 `IRQ_POLL_PENDING` 交由释放锁前补刷），在满足中断红线的同时显著降低网络收发延迟。

---

## 十、系统验证与性能评估

### 10.1 双架构与多核评测结果

所有回归均在零编译器告警（`make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1` 及 `LOCKDEP=1`）前提下执行，全部 7 个核心基座 Crate（`hx-abi`、`hx-sync`、`hx-mm-types`、`hx-arch`、`hx-driver-core`、`hx-vfs-core`、`hx-sched`）、`easy-fs` 宿主机单元测试（**55/55**）、`hx-sync --features lockdep` 单测（**22/22**）以及评测脚本单测（9/9）均全绿通过（详细复测记录见 [TEST_STATUS.md](TEST_STATUS.md)）。

**1. 官方 2025 初赛原盘 `basic` 组双架构单核/2 核/4 核验收（`--legacy-image --strict`，0 次 panic）**

| 平台与模式 | `basic-musl` | `basic-glibc` | 备注 |
|---|---:|---:|---|
| RISC-V64 单核 | **102/102** | **102/102** | 正常退出，约 1.5 s |
| RISC-V64 2 核 / 4 核（`SMP=1`，无 BKL） | **102/102** | **102/102** | 2 核、4 核及 `LOCKDEP=1` 均全满分 |
| LoongArch64 单核 | **102/102** | **102/102** | 正常退出，约 1.3 s |
| LoongArch64 2 核 / 4 核（`SMP=1`，无 BKL） | **102/102** | **102/102** | 2 核、4 核及 `LOCKDEP=1` 均全满分 |

**2. 官方 2025 初赛全量矩阵核心成果（QEMU 11.1.3，1 GiB，0 次内核 panic）**

| 测试组 | RISC-V64 (musl / glibc) | LoongArch64 (musl / glibc) | 说明 |
|---|---|---|---|
| `basic` | **102/102** / **102/102** | **102/102** / **102/102** | UP / 2 核 / 4 核均满分 |
| `busybox` | **54/55** / **54/55** | **54/55** / **54/55** | UP / 2 核 / 4 核一致 |
| `lua` | **9/9** / **9/9** | **9/9** / **9/9** | UP / 2 核 / 4 核一致 |
| `libctest` | **217/220** / **179/220** | **217/220** / **179/220** | 双核全通过 |
| `libcbench` | **27/27 项** / **27/27 项** | **27/27 项** / **27/27 项** | 双核 5.95 s / 4.44 s（RV64）、3.11 s / 1.89 s（LA64） |
| `lmbench` | 完成（53.96 s / 51.21 s） | 完成（51.20 s / 53.69 s） | 双核 `ENOUGH=5,000 µs` 完整通过 |
| `iozone`（20 项总分） | **28.97** / **29.00**（四核 **32.33 / 32.91**） | **32.99** / **33.26**（四核 **35.09 / 35.54**） | 双核与四核均持续提升 |
| `iperf` / `netperf` | **6/6** / **5/5** | **6/6** / **5/5** | UP 与双核 32/32 组全绿 |
| `ltp`（1,394 项全跑完） | **732** (`3,744` pass) / **742** (`3,751` pass) | **737** (`3,751` pass) / **745** (`3,712` pass) | PR-38 定向补齐后四组净增 +9~+12 项 |

此外，可写 EXT4 根盘在 QEMU 用户态写入并关机刷盘后，经宿主机 `e2fsck -fn` 校验 **5 Pass 零错误**；开启 `LOCKDEP=1` 的双架构回归（双核 `basic`、2/4/8 核 `smp_scale` 18/18、`ext4`、页缓存回收）全程 **0 锁序违规、0 panic**。

### 10.2 关键性能基准

**1. 按需 ELF 加载与写时复制优化（RISC-V64 单核，256 MiB RAM，5 次中位数）**

| 基准场景 | 优化前基线 | 当前实现 | 提升效果 |
|---|---|---|---|
| ELF 按需冷启动（8 MiB 文件 / 32 MiB 内存） | 8,475 帧 / 16,412 扇区 / 2,124.1 ms | **268 帧 / 28 扇区 / 3.3 ms** | 延迟降低 **643×** |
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

在 4 核 128 MiB 低内存直接回收压测（`test_page_cache_reclaim.sh`）中，16 分片动态容量自动扩展至 `7,513` 页（驻留 `2,072` 页，Active `2,052` 页），匿名页分配压入低水位后自动收缩至 `259` 页并触发 `direct_reclaims=280`，全程 **0 OOM panic**。

**5. 定向 TLB Shootdown 与 Per-CPU 帧缓存对照（双核 1 GiB，PR-39 → PR-40）**

| 平台与 libc | `lmbench` `fork+exit`（µs） | `lmbench` `fork+execve`（µs） | UnixBench `SPAWN`（lps） |
|---|---:|---:|---:|
| RV64 glibc | 942.00 → **783.29**（-16.8%） | 3,440.00 → **3,436.50** | 7,908 → **10,564**（+33.6%） |
| LA64 glibc | 959.00 → **921.17**（-3.9%） | 2,906.50 → **2,686.50**（-7.6%） | 19,197 → **19,482**（+1.5%） |
| LA64 musl | 397.50 → **385.00**（-3.1%） | 994.75 → 1,031.83 | 20,043 → **25,528**（+27.4%） |

---

## 十一、参考文献

- **rCore-Tutorial-v3** — 上游教学内核与基础框架：[https://github.com/rcore-os/rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)
- **RISC-V 特权架构与 SBI 规范** — Sv39 页表、OpenSBI HSM/RFENCE：[https://github.com/riscv/riscv-isa-manual](https://github.com/riscv/riscv-isa-manual) / [https://github.com/riscv-non-isa/riscv-sbi-doc](https://github.com/riscv-non-isa/riscv-sbi-doc)
- **Linux 系统调用手册** — POSIX / Linux ABI 语义参考：[https://man7.org/linux/man-pages/man2/syscalls.2.html](https://man7.org/linux/man-pages/man2/syscalls.2.html)
- **开源 OS 架构思想参考** — ArceOS（多 Crate DAG 与依赖倒置）、Asterinas OSTD（`unsafe` 最小化收拢）、NoAxiom（双架构 HAL 与五层 VFS）、DragonOS / Linux（宏内核全局锁序）
- **OSComp 官方测试套件与评测规范** — [https://github.com/oscomp/testsuits-for-oskernel](https://github.com/oscomp/testsuits-for-oskernel)
- **HeXiXi 项目内专项设计文档** — [架构与基座规范](ARCHITECTURE.md)、[并发与事件基座设计](design/sync.md)、[双架构 HAL 设计](design/arch.md)、[五层 VFS 与多扇区设备设计](design/vfs.md)、[SMP 调度器设计](design/sched.md)、[统一内存压力感知与动态分片页缓存设计](design/page_cache_reclaim.md)、[测试状态](TEST_STATUS.md)
