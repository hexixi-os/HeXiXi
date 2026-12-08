# HeXiXi 内核架构与基座设计规范

本文档定义 HeXiXi 从单 crate 教学内核演进为**模块化宏内核**的基座规范，采用“**核心基座独立 Crate 先行 + 上层子系统按需剥离**”的务实策略，涵盖 Workspace 分层、跨层依赖倒置、核心 Trait 契约、全局锁序约束与模块设计文档模板。所有后续 PR（见 [kernel_roadmap.md](../kernel_roadmap.md)）均以本文档为架构准绳。

---

## 1. 架构定调与设计原则

### 1.1 核心路线决策

1. **执行与 I/O 模型：有栈内核线程 + 统一回调式事件基座**
   - 保留每任务独立内核栈与上下文切换模型（与 ArceOS、Asterinas、DragonOS、Linux 同构），避免无栈 `async/await` 带来的全链路重写、栈帧膨胀与跨 `.await` 持锁风险。
   - 在同步有栈模型上建立统一的 **`Pollable` + 回调式 `WaitQueue`** 事件底座，使管道、Socket、`eventfd`/`timerfd`/`signalfd`、TTY、VirtIO 外部中断与 `epoll`/`ppoll` 全部事件驱动，彻底消除忙等轮询。
2. **模块化形态：核心基座物理拆 Crate + 上层子系统按需剥离**
   - **Phase A 立即落地 6 个核心基座 Crate**（Layer 0 契约层：`hx-abi`、`hx-mm-types`、`hx-driver-core`、`hx-vfs-core`；Layer 1 硬件与并发基座：`hx-arch`、`hx-sync`），用 Rust 编译器强制守护底层 DAG 边界并支持 Layer 0 在宿主机秒级 `cargo test`。
   - **上层业务子系统（`mm`、`drivers`、`fs`、`net`、`ipc`、`task`、`syscall`）先留在 `os/src/` 内按逻辑边界治理**，避免在 BKL 未拆、可写 EXT4 未接入前强拆 15 个 Crate 产生大量临时胶水代码；待某个子系统需要独立大改、复测或并行开发时，再按本文档 DAG 平滑剥离为 `crates/hx-*`。
3. **安全边界：Asterinas OSTD 风格的 `unsafe` 收拢**
   - 将全部硬件访问、汇编、页表操作、DMA、Per-CPU 与用户态内存拷贝封装进 Layer 1（`hx-arch`、`hx-sync`）。
   - Layer 0 与 `fs` / `net` / `syscall` 逐步消除 `unsafe`（Layer 0 直接开启 `#![forbid(unsafe_code)]`）；`#[cfg(target_arch = "...")]` **原则上只允许出现在 `hx-arch` 与 `os/` 链接脚本装配处**。
4. **VFS 架构：经典五层 + 统一 `PageCache`**
   - 拆解 `FileSystem / Dentry(dcache) / Inode / OpenFile / Pollable`，并以动态注册表取代封闭文件系统枚举。
   - 统一 `PageCache` 挂接在 `Inode` 侧，完整保留 HeXiXi 现有的 `lru` / `adaptive` / `none` 策略与 `/proc/page_cache` 观测，同时支撑可写 EXT4 脏页回写与 `mmap` 共享页。
5. **渐进交付与原创合规**
   - 按 `S1 → S2 → S3` 三个精悍基座 PR 先行，每步保持 `make all`、`make all SMP=1`、`make kernel-la` 零告警与双架构 `basic` `102/102` 零回退。
   - 仅借鉴公开 OS 架构思想（ArceOS、NoAxiom、Phoenix、Asterinas、DragonOS、Linux），禁止复制其他参赛内核源码；引入外部开源 `no_std` crate 必须在 `Cargo.toml` 与 [REFERENCES.md](REFERENCES.md) 登记。

### 1.2 参考内核思想映射

| 借鉴维度 | 参考来源 | 在 HeXiXi 中的落地形态 |
|---|---|---|
| 多 Crate DAG 与宿主机可测 | **ArceOS / Starry** | `crates/hx-*` 五层 Workspace + 轻量静态依赖倒置接口（`hx-hooks` / `crate_interface`） |
| 双架构 HAL Trait 与五层 VFS | **NoAxiom** | `hx-arch` 统一 RV64/LA64 Trait 集合；`FileSystem / Dentry / Inode / OpenFile` + `PageCache` |
| 进程与资源对象解耦 | **Phoenix / Linux** | `Task` 仅承载执行流；`AddressSpace`、`FdTable`、`SignalHandlers`、`FsContext`、`Cred` 独立 `Arc<Lock<_>>` |
| `unsafe` 边界与最小 TCB | **Asterinas (OSTD)** | `hx-arch` + `hx-sync` 承接底层 `unsafe`，向上暴露安全原语 |
| 宏内核锁序与工程文档规范 | **DragonOS / Linux** | 显式 8 级全局锁序 + 统一 `docs/design/<module>.md` 模块规范 |

---

## 2. Cargo Workspace 结构与分层 DAG

### 2.1 Workspace 目录布局（核心基座先行 + 上层按需剥离）

根目录新增 `Cargo.toml` 作为内核 Workspace，显式排除使用独立工具链或宿主目标的 `user` 与 `easy-fs-fuse`：

```toml
# 根目录 Cargo.toml
[workspace]
resolver = "2"
members = [
    "os",
    "easy-fs",
    # === Phase A 立即落地的 6 个核心基座 Crate（PR-27 ~ PR-29） ===
    "crates/hx-abi",          # L0: Errno / SysResult / Linux ABI
    "crates/hx-sync",         # L1: IrqSpinLock / RwSpinLock / SleepMutex / PerCpu / WaitQueue / Pollable
    "crates/hx-mm-types",     # L0: PhysAddr / VirtAddr / PPN / VPN / 通用页表类型
    "crates/hx-arch",         # L1: RV64 / LA64 双架构 HAL（唯一允许 target_arch 的基座）
    "crates/hx-driver-core",  # L0: BlockDevice(4KiB多扇区) / NetDevice / CharDevice / IrqHandler
    "crates/hx-sched",        # L0: FIFO run queues / round-robin scheduler
    "crates/hx-vfs-core",     # L0: FileSystem / Dentry / Inode / OpenFile / PageCacheView

    # === 后续按需剥离（当前先在 os/src/ 内按同套逻辑分层治理，随功能演进逐个外提） ===
    # "crates/hx-mm",
    # "crates/hx-drivers",
    # "crates/hx-fs",
    # "crates/hx-net",
    # "crates/hx-ipc",
    # "crates/hx-task",
    # "crates/hx-syscall",
]
exclude = ["user", "easy-fs-fuse"]
```

> **构建与评测契约兼容说明**：
> 启用根目录 Workspace 后，Cargo 默认将构建产物输出至根目录 `target/`。同步调整根 [Makefile](../Makefile) 与 [os/Makefile](../os/Makefile) 中的 `KERNEL_ELF` 路径（保留 `make all` 产出 `./kernel-rv`、`make kernel-la` 产出 `./kernel-la` 的评测机契约不变），并将 LA64 构建命令更新为 `RUSTC_BOOTSTRAP=1` 或针对 workspace crate 的精确配置。

### 2.2 五层依赖有向无环图（DAG）

```mermaid
flowchart TB
    subgraph L4["Layer 4: 内核装配与启动层 (bin)"]
        OS["os (rust_main / 装配 / oscomp_runner)"]
    end

    subgraph L3["Layer 3: Linux 兼容薄接口层"]
        SYS["hx-syscall (参数校验 / 用户拷贝 / 编排)"]
    end

    subgraph L2["Layer 2: 独立可演进子系统层 (横向解耦)"]
        MM["hx-mm (帧/堆/VMA/CoW/ELF/PageCache)"]
        TASK["hx-task (Task/Process资源解耦/信号/定时器)"]
        FS["hx-fs (VFS挂载树 + ext4/tmpfs/overlay/procfs/devfs/easyfs)"]
        DRV["hx-drivers (统一VirtIO/PCI/MMIO/UART/RTC)"]
        NET["hx-net (smoltcp IPv4/TCP/UDP + UnixSocket)"]
        IPC["hx-ipc (Pipe/Futex/SysV IPC/eventfd/timerfd/signalfd)"]
    end

    subgraph L1["Layer 1: 硬件与并发基座 (收拢 unsafe 与 target_arch)"]
        ARCH["hx-arch (RV64/LA64 HAL: Boot/Trap/PTE/TLB/UserAccess/IRQ/SMP)"]
        SYNC["hx-sync (IrqSpinLock/RwSpinLock/SleepMutex/PerCpu/WaitQueue/Poll)"]
    end

    subgraph L0["Layer 0: 纯契约与算法层 (零硬件依赖 / 宿主机可 cargo test)"]
        ABI["hx-abi (Errno / SysResult / Linux ABI)"]
        MMT["hx-mm-types (PhysAddr/VirtAddr/PPN/VPN/PageTableTrait)"]
        DRVC["hx-driver-core (BlockDevice/NetDevice/CharDevice/IrqDevice)"]
        VFSC["hx-vfs-core (FS/Dentry/Inode/OpenFile/Pollable/PageCacheHook)"]
        SCHED["hx-sched (RunQueue / Scheduler + FIFO/RR)"]
    end

    OS --> SYS & MM & TASK & FS & DRV & NET & IPC & ARCH & SYNC
    SYS --> MM & TASK & FS & NET & IPC & ABI & SYNC & ARCH
    MM --> ARCH & SYNC & MMT & ABI & VFSC
    TASK --> ARCH & SYNC & MM & VFSC & SCHED & ABI
    FS --> SYNC & MMT & VFSC & DRVC & ABI
    DRV --> ARCH & SYNC & MMT & DRVC & ABI
    NET --> SYNC & VFSC & DRVC & ABI
    IPC --> SYNC & MM & VFSC & ABI
    ARCH --> MMT & ABI
    SYNC --> ARCH & ABI
    VFSC --> ABI & MMT
    DRVC --> ABI
```

### 2.3 各 Crate 职责、安全边界与测试属性

| 层级 | Crate | 核心职责 | `unsafe` 策略 | 宿主机 `cargo test` |
|---|---|---|---|---|
| **L0** | `hx-abi` | `Errno`、`SysResult<T>`、Linux 常量与 `#[repr(C)]` ABI 结构 | `#![forbid(unsafe_code)]` | 支持 |
| **L0** | `hx-mm-types` | `PhysAddr`、`VirtAddr`、`PPN`、`VPN`、`MapPerm`、通用页表算法 | 仅受控位操作，尽量无 `unsafe` | 支持 |
| **L0** | `hx-driver-core` | `BlockDevice`（4 KiB 多扇区）、`NetDevice`、`CharDevice`、`IrqDevice` | `#![forbid(unsafe_code)]` | 支持 |
| **L0** | `hx-vfs-core` | `FileSystemType`、`FileSystem`、`Dentry`、`Inode`、`OpenFile`、`Pollable`、`PageCache` trait | `#![forbid(unsafe_code)]` | 支持 |
| **L0** | `hx-sched` | `RunQueue<T>` / `Scheduler` trait 与 FIFO / RR 实现 | `#![forbid(unsafe_code)]` | 支持 |
| **L1** | `hx-arch` | 双架构（RV64/LA64）HAL、汇编入口/上下文切换、CSR/PLIC/SMP/UserAccess/SignalFrame | **集中封装 `unsafe`** | 仅编译检查 + QEMU |
| **L1** | `hx-sync` | `IrqSpinLock`、`RwSpinLock`、`SleepMutex`、`PerCpu<T>`、回调式 `WaitQueue`/`PollTable` | 仅锁原语与 PerCpu 内部 | 支持（mock `ArchIrq`） |
| **L2** | `hx-mm` | 位图帧分配器、内核堆、`AddressSpace`/VMA/CoW、按需 ELF、统一 `PageCache` 实现 | 仅堆/帧映射边界 | 算法部分支持 |
| **L2** | `hx-drivers` | 统一新版 `virtio-drivers`、MMIO/PCI 枚举、UART、RTC、IRQ 绑定 | 仅 DMA/MMIO HAL | Mock 测试 |
| **L2** | `hx-fs` | VFS 挂载树与路径解析 + `ext4`、`tmpfs`、`overlay`、`procfs`、`devfs`、`easyfs` 后端 | `#![forbid(unsafe_code)]` | 支持（基于内存块设备） |
| **L2** | `hx-net` | `smoltcp` 协议栈封装、IPv4/IPv6 TCP/UDP、回环、`AF_UNIX` | `#![forbid(unsafe_code)]` | 支持（回环/Mock 网卡） |
| **L2** | `hx-ipc` | `Pipe`、`Futex`、SysV SHM/SEM/MSG、`eventfd`、`timerfd`、`signalfd` | `#![forbid(unsafe_code)]` | 部分支持 |
| **L2** | `hx-task` | `Task`、`Process` 资源容器、`FdTable`、`SignalState`、`Cred`、调度器驱动与定时唤醒 | 仅 `__switch` 入口桥接 | 逻辑部分支持 |
| **L3** | `hx-syscall` | Linux 系统调用分发、参数边界校验、错误码转换与子系统编排 | `#![forbid(unsafe_code)]` | 规则校验测试 |
| **L4** | `os` | `rust_main`、DTB/启动信息装配、文件系统与驱动注册、`oscomp_runner` | 仅 `clear_bss` / 启动钩子 | QEMU 回归 |

### 2.4 跨层依赖倒置规范（解决“下层回调上层”）

当底层 crate 需要调用上层能力（严禁添加反向 Cargo 依赖）时，统一采用 **ArceOS 风格的静态接口倒置**（可直接引入成熟 `no_std` crate `crate_interface`，或在 `hx-arch`/`hx-sync` 中定义极简 `extern "Rust"` 符号桥接宏）：

| 触发方（下层） | 需要回调的能力（上层提供） | 注入点 |
|---|---|---|
| `hx-arch` | 用户态/内核态 Trap 分发入口 | `os` 实现 `TrapHandlerIf` |
| `hx-arch` | 内核控制台日志 / panic 诊断（如打印最后 8 条 syscall） | `os` 实现 `ConsoleIf` / `DiagIf` |
| `hx-sync` | `SleepMutex` / `WaitQueue` 阻塞当前任务与唤醒任务 | `hx-task` 实现 `TaskOpsIf` |
| `hx-drivers` | DMA 连续物理页分配与释放、IRQ 处理注册 | `hx-mm` / `os` 实现 `DmaAllocIf` |
| `hx-fs` | `PageCache` 申请物理帧与内存压力回收 | `hx-mm` 实现 `FrameAllocIf` |

**原则**：凡是可以作为函数参数或构造器 `Arc<dyn Trait>` 显式传入的（如把 `Arc<dyn BlockDevice>` 传给 `Ext4Fs::mount`），优先显式传参；只有全局唯一且在热路径/中断路径被调用的钩子才使用静态接口倒置。

---

## 3. 核心基座 Trait 契约设计

以下给出各基座 crate 的核心 Trait 签名约定，作为 S1~S3 基座落地与后续子系统演进的接口蓝本。

### 3.1 `hx-abi`：统一错误码与 ABI 契约

消除散落各处的 `-22`、`-30`、`-95` 裸数字：

```rust
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Errno {
    EPERM = 1,
    ENOENT = 2,
    ESRCH = 3,
    EINTR = 4,
    EIO = 5,
    EBADF = 9,
    EAGAIN = 11,
    ENOMEM = 12,
    EACCES = 13,
    EFAULT = 14,
    EBUSY = 16,
    EEXIST = 17,
    EXDEV = 18,
    ENODEV = 19,
    ENOTDIR = 20,
    EISDIR = 21,
    EINVAL = 22,
    ENFILE = 23,
    EMFILE = 24,
    ENOSPC = 28,
    ESPIPE = 29,
    EROFS = 30,
    EPIPE = 32,
    ERANGE = 34,
    ENOSYS = 38,
    ENOTEMPTY = 39,
    ELOOP = 40,
    EOPNOTSUPP = 95,
    ETIMEDOUT = 110,
    // 按 Linux asm-generic/errno.h 补全
}

pub type SysResult<T = usize> = Result<T, Errno>;

impl Errno {
    #[inline]
    pub const fn as_neg_isize(self) -> isize {
        -(self as isize)
    }
}
```

### 3.2 `hx-sync`：并发原语、Per-CPU 与回调式事件模型

彻底替代 `UPSafeCell` 与全局 `kernel_lock`：

```rust
/// 关中断自旋锁：持有期间屏蔽本核中断并维护嵌套深度，释放最外层时恢复原中断状态
pub struct IrqSpinLock<T: ?Sized> { /* AtomicBool/Ticket + UnsafeCell<T> */ }
pub struct IrqSpinGuard<'a, T: ?Sized> { /* saved_irq: bool */ }

/// 读写自旋锁（适用于 AddressSpace 查询、挂载表、Cred 等读多写少场景）
pub struct RwSpinLock<T: ?Sized> { /* ... */ }

/// 可睡眠互斥锁（适用于可能触发磁盘 I/O 或长时间持有的 VFS / PageCache 操作）
pub struct SleepMutex<T: ?Sized> { /* ... */ }

/// 每核局部数据：按 hart_id 索引并按 cacheline (64B) 对齐避免伪共享
#[repr(align(64))]
pub struct PerCpu<T> { /* ... */ }

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct PollEvents: u32 {
        const IN     = 0x0001;
        const PRI    = 0x0002;
        const OUT    = 0x0004;
        const ERR    = 0x0008;
        const HUP    = 0x0010;
        const NVAL   = 0x0020;
        const RDHUP  = 0x2000;
    }
}

/// 唤醒句柄：既可唤醒直接阻塞的任务，也可回调 epoll 就绪队列
pub trait WakeCallback: Send + Sync {
    fn wake(&self, events: PollEvents);
}

/// 回调式等待队列（内部由 IrqSpinLock 保护，可在中断上下文安全 wake）
pub struct WaitQueue { /* IrqSpinLock<VecDeque<WaitEntry>> */ }

impl WaitQueue {
    pub fn new() -> Self;
    /// 注册自定义回调（epoll / ppoll 使用），返回注销句柄
    pub fn register_callback(&self, events: PollEvents, cb: Arc<dyn WakeCallback>) -> WaitToken;
    /// 阻塞当前任务直到条件成立或被信号打断（可带超时）
    pub fn wait_until<F>(&self, timeout_ns: Option<u64>, cond: F) -> SysResult<()>
    where
        F: FnMut() -> bool;
    pub fn wake_one(&self, events: PollEvents) -> bool;
    pub fn wake_all(&self, events: PollEvents);
}

/// 统一事件就绪接口：Pipe / Socket / UnixSocket / Eventfd / Timerfd / Signalfd / TTY 均实现此 Trait
pub trait Pollable: Send + Sync {
    /// 查询当前就绪事件掩码，并在提供 waiter 时把调用方登记到对象的等待队列
    fn poll(&self, events: PollEvents, waiter: Option<(&Arc<dyn WakeCallback>, &mut Vec<WaitToken>)>) -> PollEvents;
    /// 单调递增就绪代际号 (in_gen, out_gen)，供 EPOLLET 边沿触发精确判定
    fn poll_generations(&self) -> (u64, u64) { (0, 0) }
}
```

### 3.3 `hx-arch`：双架构 HAL 契约（RV64 / LA64）

将当前散落在 17 个文件共 77 处的 `#[cfg(target_arch)]` 全部收口到 `hx-arch`：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrapCause {
    Syscall,
    LoadPageFault,
    StorePageFault,
    InstructionPageFault,
    AccessFault,
    IllegalInstruction,
    Breakpoint,
    FloatingPoint,
    TimerInterrupt,
    ExternalInterrupt(u32), // 统一 IRQ 号（PLIC / LA EIOINTC）
    SoftwareInterrupt,      // IPI（远程 TLB 失效 / 调度唤醒）
    Unknown(usize),
}

/// 架构无关的 Trap 帧访问接口（内部布局由 riscv64 / loongarch64 各自 #[repr(C)] 定义）
pub trait TrapFrameOps {
    fn pc(&self) -> usize;
    fn set_pc(&mut self, pc: usize);
    fn sp(&self) -> usize;
    fn set_sp(&mut self, sp: usize);
    fn tls(&self) -> usize;
    fn set_tls(&mut self, tp: usize);
    fn syscall_id(&self) -> usize;
    fn syscall_args(&self) -> [usize; 6];
    fn set_return_value(&mut self, ret: usize);
    fn new_user(entry: usize, sp: usize, kernel_token: usize, kernel_sp: usize, trap_entry: usize) -> Self;
}

/// 信号栈帧编解码（收拢 syscall/signal/frame.rs 中的架构差异）
pub trait ArchSignalFrame {
    const MINSIGSTKSZ: usize;
    const FRAME_SIZE: usize;
    const SIGRETURN_TRAMPOLINE: &'static [u8];
    fn encode_mcontext(tf: &TrapContext, dst: &mut [u8]);
    fn decode_mcontext(src: &[u8], tf: &mut TrapContext) -> SysResult<()>;
}

/// CPU / 中断 / SMP 控制
pub trait ArchCpu {
    const NAME: &'static str;
    const ELF_MACHINE: u16;
    const MAX_CPUS: usize;
    fn cpu_id() -> usize;
    fn irq_enabled() -> bool;
    fn irq_disable() -> bool;      // 返回修改前的使能状态
    fn irq_restore(was_enabled: bool);
    fn wait_for_interrupt();       // RV64: wfi / LA64: idle 0
    fn send_ipi(cpu_mask: usize);
    fn boot_secondary_cpus(hart_mask: usize);
    fn shutdown() -> !;
}

/// 页表编码与 TLB 管理（收拢 mm/memory_set.rs 与 mm/page_table.rs 中的架构差异）
pub trait ArchMmu {
    const PA_BITS: usize;
    const PAGE_LEVELS: usize;
    fn phys_to_virt(pa: PhysAddr) -> VirtAddr;
    fn mmio_phys_to_virt(pa: PhysAddr, size: usize) -> VirtAddr;
    fn encode_pte(ppn: PhysPageNum, flags: PteFlags, is_leaf: bool) -> usize;
    fn decode_pte(raw: usize) -> (PhysPageNum, PteFlags);
    fn activate_table(root_ppn: PhysPageNum);
    fn flush_tlb_local(va: Option<VirtAddr>);
    fn flush_tlb_all(va: Option<VirtAddr>); // 含 SMP 远程 TLB shootdown
    fn fence_icache();
}

/// 安全用户态内存访问（收拢 mm/user_access.rs 的 SMP 原子访问与 unsafe）
pub trait ArchUserAccess {
    unsafe fn copy_from_user_raw(src_phys: *const u8, dst: *mut u8, len: usize);
    unsafe fn copy_to_user_raw(src: *const u8, dst_phys: *mut u8, len: usize);
    unsafe fn zero_user_raw(dst_phys: *mut u8, len: usize);
    unsafe fn load_user_u32(src_phys: *const u32) -> u32;
    unsafe fn store_user_u32(dst_phys: *mut u32, val: u32);
}

/// 外部中断控制器（PLIC / LoongArch EIOINTC+PCH-PIC）
pub trait ArchIrqController {
    fn init_boot_cpu();
    fn init_secondary_cpu(cpu_id: usize);
    fn enable_irq(irq: u32);
    fn disable_irq(irq: u32);
    fn claim_irq() -> Option<u32>;
    fn complete_irq(irq: u32);
}
```

### 3.4 `hx-driver-core`：统一设备抽象（解绑 `easy_fs`）

```rust
/// 块设备统一接口：原生支持多扇区 4 KiB 连续 I/O 与刷盘
pub trait BlockDevice: Send + Sync {
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64;
    /// 从 start_block 起连续读取 buf.len() / block_size() 个块
    fn read_blocks(&self, start_block: u64, buf: &mut [u8]) -> SysResult<()>;
    /// 从 start_block 起连续写入 buf.len() / block_size() 个块
    fn write_blocks(&self, start_block: u64, buf: &[u8]) -> SysResult<()>;
    /// 刷盘（确保元数据与脏页落盘）
    fn flush(&self) -> SysResult<()> { Ok(()) }
}

/// 网卡设备接口（供 hx-net / smoltcp 消费）
pub trait NetDevice: Send + Sync {
    fn mac_address(&self) -> [u8; 6];
    fn can_receive(&self) -> bool;
    fn receive(&self, buf: &mut [u8]) -> SysResult<usize>;
    fn transmit(&self, packet: &[u8]) -> SysResult<()>;
    fn irq_number(&self) -> Option<u32> { None }
}

/// 外部中断设备回调
pub trait IrqHandler: Send + Sync {
    fn handle_irq(&self, irq: u32);
}
```

### 3.5 `hx-vfs-core`：五层 VFS + 统一 `PageCache`

彻底取代 2,270 行的臃肿 `File` trait 与封闭 `MountBackend` 枚举：

```rust
/// 1. 文件系统类型（启动时向动态注册表登记，取代 enum MountBackend）
pub trait FileSystemType: Send + Sync {
    fn name(&self) -> &'static str; // "ext4" | "tmpfs" | "proc" | "devtmpfs" | "easyfs" | "overlay"
    fn mount(
        &self,
        source: &str,
        dev: Option<Arc<dyn BlockDevice>>,
        flags: MountFlags,
    ) -> SysResult<Arc<dyn FileSystem>>;
}

/// 2. 已挂载的文件系统实例（SuperBlock）
pub trait FileSystem: Send + Sync {
    fn fs_id(&self) -> usize;
    fn fs_type(&self) -> &'static str;
    fn magic(&self) -> u64;
    fn root_dentry(&self) -> Arc<Dentry>;
    fn statfs(&self) -> SysResult<StatFs>;
    fn sync(&self) -> SysResult<()> { Ok(()) }
    fn unmount(&self) -> SysResult<()> { Ok(()) }
}

/// 3. 目录项缓存（Dentry / dcache）：管理路径树、挂载点穿越、父子关系与 rename 原子性
pub struct Dentry {
    pub name: String,
    pub parent: Option<Weak<Dentry>>,
    pub fs: Weak<dyn FileSystem>,
    pub inode: IrqSpinLock<Option<Arc<dyn Inode>>>, // None 表示负缓存
    pub children: RwSpinLock<BTreeMap<String, Arc<Dentry>>>,
    pub mounted_fs: RwSpinLock<Option<Arc<dyn FileSystem>>>,
}

/// 4. 索引节点（Inode）：管理文件元数据、目录操作与数据页
pub trait Inode: Send + Sync + Any {
    fn ino(&self) -> u64;
    fn metadata(&self) -> SysResult<InodeMeta>; // mode, uid, gid, size, nlink, atime/mtime/ctime, dev
    fn set_metadata(&self, patch: MetaPatch) -> SysResult<()> { Err(Errno::EROFS) }

    // 目录类操作
    fn lookup(&self, name: &str) -> SysResult<Arc<dyn Inode>> { Err(Errno::ENOTDIR) }
    fn create(&self, name: &str, kind: FileType, mode: u16) -> SysResult<Arc<dyn Inode>> { Err(Errno::EROFS) }
    fn link(&self, name: &str, target: &Arc<dyn Inode>) -> SysResult<()> { Err(Errno::EROFS) }
    fn unlink(&self, name: &str, is_dir: bool) -> SysResult<()> { Err(Errno::EROFS) }
    fn rename(&self, old_name: &str, new_dir: &Arc<dyn Inode>, new_name: &str) -> SysResult<()> { Err(Errno::EROFS) }
    fn readdir(&self, offset: usize) -> SysResult<Vec<DirEntry>> { Err(Errno::ENOTDIR) }
    fn readlink(&self) -> SysResult<String> { Err(Errno::EINVAL) }

    // 数据与页缓存挂接（默认走 Inode 的 PageCache）
    fn page_cache(&self) -> Option<Arc<dyn PageCacheView>> { None }
    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> { Err(Errno::EINVAL) }
    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> { Err(Errno::EROFS) }
    fn truncate(&self, new_size: usize) -> SysResult<()> { Err(Errno::EROFS) }
    fn sync_data(&self) -> SysResult<()> { Ok(()) }
    fn open(self: Arc<Self>, dentry: Option<Arc<Dentry>>, flags: OpenFlags) -> SysResult<Arc<dyn OpenFile>>;
    fn as_any(&self) -> &dyn Any;
}

/// 5. 打开文件描述（OpenFile）：对应 fd 表条目，不反向依赖 net / epoll / timerfd
pub trait OpenFile: Send + Sync + Any {
    fn dentry(&self) -> Option<Arc<Dentry>> { None }
    fn inode(&self) -> Option<Arc<dyn Inode>> { None }
    fn flags(&self) -> OpenFlags;
    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> { Ok(()) }
    fn read(&self, buf: &mut [u8]) -> SysResult<usize>;
    fn write(&self, buf: &[u8]) -> SysResult<usize>;
    fn read_at(&self, offset: usize, buf: &mut [u8]) -> SysResult<usize> { Err(Errno::ESPIPE) }
    fn write_at(&self, offset: usize, buf: &[u8]) -> SysResult<usize> { Err(Errno::ESPIPE) }
    fn seek(&self, pos: SeekFrom) -> SysResult<usize> { Err(Errno::ESPIPE) }
    fn ioctl(&self, cmd: usize, arg: usize) -> SysResult<usize> { Err(Errno::ENOTTY) }
    fn pollable(&self) -> Option<&dyn Pollable> { None }
    fn as_any(&self) -> &dyn Any; // 需要特定对象能力时按需向下转型，零反向依赖
}

/// 挂在 Inode 上的统一页缓存契约（保留 lru / adaptive / none 策略 + 脏页回写）
pub trait PageCacheView: Send + Sync {
    fn get_or_load_page(&self, page_idx: u64, access: CacheAccess) -> SysResult<Arc<CachedPage>>;
    fn mark_dirty(&self, page_idx: u64);
    fn flush_range(&self, start_page: u64, end_page: u64) -> SysResult<()>;
    fn truncate_from(&self, first_drop_page: u64);
}
```

### 3.6 `hx-task` 资源解耦与 `hx-sched` 可插拔调度器

将目前 `ProcessControlBlockInner` 的 40+ 个字段拆为独立锁域，天然契合 Linux `clone()` 语义与细粒度并发：

```rust
pub struct Task {
    // 不可变
    pub tid: TidHandle,
    pub kstack: KernelStack,
    pub process: Weak<Process>,
    // 共享资源（按 clone 标志决定共享或深拷贝，各自独立加锁）
    pub vm: Arc<RwSpinLock<AddressSpace>>,
    pub fd_table: Arc<IrqSpinLock<FdTable>>,
    pub fs_ctx: Arc<IrqSpinLock<FsContext>>,      // cwd, root, umask
    pub sig_handlers: Arc<IrqSpinLock<SignalHandlers>>,
    pub cred: Arc<RwSpinLock<Cred>>,              // uid/euid/gid/groups/caps
    // 线程私有状态
    pub sched_state: IrqSpinLock<TaskSchedState>, // status, wait_token, cpu_affinity, nice/policy
    pub sig_pending: IrqSpinLock<TaskSignalState>,// signal_mask, pending, alt_stack
    pub tls_and_tid: IrqSpinLock<ThreadAbiState>, // clear_child_tid, robust_list, comm
}

/// 可插拔调度器契约（hx-sched，宿主机可单测）
pub trait Scheduler<T>: Send {
    fn enqueue(&mut self, task: T);
    fn dequeue(&mut self) -> Option<T>;
    fn remove(&mut self, task: &T) -> bool;
    fn len(&self) -> usize;
    fn on_tick(&mut self, current: &T) -> bool; // 返回是否需要触发抢占
}
```

---

## 4. 全局锁序约束（Lock Ordering）与并发红线

在 PR-31 正式移除全局 BKL 后，所有多核并行路径**必须严格遵守以下从高到低（Level 0 → Level 7）的加锁偏序**，严禁逆序加锁：

| 锁级别 | 锁类型 | 覆盖对象 | 允许嵌套调用的更低层锁 |
|---|---|---|---|
| **Level 0** | `SleepMutex` | 进程树 / 全局 `PID2PROCESS` / 挂载表变更（`mount`/`umount`） | Level 1 ~ 7 |
| **Level 1** | `SleepMutex` | VFS 目录与文件级锁（`Dentry` 写操作 / `Inode` 元数据与顺序写） | Level 2 ~ 7 |
| **Level 2** | `RwSpinLock` / `SleepMutex` | 进程地址空间 `AddressSpace`（VMA 与用户页表） | Level 3 ~ 7 |
| **Level 3** | `IrqSpinLock` / `SleepMutex` | `PageCache` 索引与脏页表 | Level 4 ~ 7 |
| **Level 4** | `IrqSpinLock` | 进程共享资源表：`FdTable`、`FsContext`、`SignalHandlers`、`Cred`、`SysV IPC` | Level 5 ~ 7 |
| **Level 5** | `IrqSpinLock` | 具体 I/O 对象内部状态：`Pipe`、`Socket`、`Epoll`、`Eventfd`、`BlockDevice`/`NetDevice` 队列 | Level 6 ~ 7 |
| **Level 6** | `IrqSpinLock` | `WaitQueue`、`TimerWheel`、`TaskSchedState`、`TaskSignalState` | Level 7 |
| **Level 7** | `IrqSpinLock` | 叶子锁（不可再获取任何其他锁）：**`Scheduler` 就绪队列、`FrameAllocator`、`Heap`、`Console` 串口锁、`IrqController`** | **无（叶子）** |

### 四条并发红线（Code Review 必检）

1. **禁止持自旋锁睡眠**：持有任何 `IrqSpinLock` / `RwSpinLock` 期间，严禁调用 `schedule()`、`WaitQueue::wait_until()` 或可能触发磁盘 I/O 的 `SleepMutex`。
2. **禁止持锁访问用户态地址**：`copy_from_user` / `copy_to_user` 可能触发缺页并重新进入 `AddressSpace` 与 `PageCache`。因此**必须先拷贝到内核临时缓冲区（或先 Pin 物理页），再获取 Level 1~5 的锁**。
3. **同级双锁按地址排序**：如 `rename(dir_a, dir_b)` 或两个 `Inode` / 两个 `Socket` 同时加锁时，强制按 `Arc::as_ptr(&a) < Arc::as_ptr(&b)` 的内存地址升序加锁，消除 AB-BA 死锁。
4. **中断路径只碰 `IrqSpinLock`**：Timer 中断、外部设备 IRQ 与 IPI 处理器中**只能**获取 Level 5~7 的 `IrqSpinLock`，且严禁在中断上下文分配大块内存或持有 `SleepMutex`。

---

## 5. 模块设计文档规范（`docs/design/<module>.md`）

后续针对任意子系统（如 `mm`、`vfs`、`ext4`、`sched`、`net`、`drivers`、`arch`）开展独立开发或重构前，须先在 `docs/design/` 下建立或更新对应设计文档，统一采用以下模板：

```markdown
# <模块名>（如 hx-vfs-core / hx-fs）设计文档

## 1. 模块定位与边界
- 所属架构层级（L0 / L1 / L2 / L3 / L4）
- 负责什么（In Scope）与明确不负责什么（Out of Scope）
- 允许依赖的 crate 白名单（对照 ARCHITECTURE.md DAG）

## 2. 核心数据结构与公开 Trait 契约
- 对外暴露的 Trait / 结构体 / 错误码语义
- 与相邻模块的交互时序（如缺页、读写、挂载、中断唤醒）

## 3. 并发模型与锁序
- 内部使用了哪些锁（IrqSpinLock / RwSpinLock / SleepMutex / PerCpu）
- 各自所属锁级别（Level 0~7）及与外部锁的交互顺序
- 中断上下文安全性说明

## 4. 关键机制与边界条件
- 性能敏感路径（缓存、零拷贝、批量 I/O、TLB 刷新）
- 异常回滚与资源回收（OOM、断链、进程退出、信号打断）

## 5. 验证与回归门禁
- 宿主机单元测试命令（`cargo test -p hx-xxx`）
- QEMU 双架构专项回归脚本与性能/得分指标
```
