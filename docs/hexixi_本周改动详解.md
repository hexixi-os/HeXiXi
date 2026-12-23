# HeXiXi OS 内核框架与本周改动详解

> **基准**：[`605f4969^`](https://github.com/hexixi-os/HeXiXi)（11-25 之前） → [`9500b65b`](https://github.com/hexixi-os/HeXiXi)（12-02）
> **范围**：`oscomp-adaptation` 分支，本周 30 个提交，**+57,414 / −26,109 行**
> **数据来源**：`git diff --numstat 605f4969^ 9500b65b`、`docs/ARCHITECTURE.md`、各 `crates/*/src/lib.rs` 的 crate 级文档注释

---

## 零、一分钟看懂改了什么

这一周做了三件结构性的事，其余都是围绕这三件事的展开：

| # | 变化 | 一句话说明 |
|---|---|---|
| **1** | **单 crate → 五层 Cargo Workspace** | 原来所有内核代码都堆在 `os/src/` 里，现在拆出 6 个独立 Crate，依赖严格单向向下，L0 层能在宿主机上 `cargo test` |
| **2** | **`os/src/arch/` 目录整体消失** | 12 个文件迁到 `crates/hx-arch/` 并扩写成 23 个文件；内核里只剩一行 `pub(crate) use hx_arch as arch;` |
| **3** | **同步原语换代** | `UPSafeCell`（RefCell 包装）全仓移除，换成 `hx-sync` 的 `IrqSpinLock / SleepMutex / RwSpinLock`，配套 8 级全局锁序 + PostSwitch 切栈交接 |

围绕这三件事，功能面上补齐了：**IPv4 网络栈、AF_UNIX、SysV IPC、epoll/eventfd/timerfd、可写 EXT4、procfs、tmpfs、VirtIO 0.7.0、双架构外部中断、LoongArch64 SMP**。

---

## 一、框架图（标注改动）

### 1.1 图例

```
🟢 新增   本周新建的文件或目录（原仓库不存在）
🟠 大改   本周重构或重写（文件原本存在，内容大范围改动）
🔵 迁移   位置变了，内容同时重写
⚫ 未改   本周没有实质改动
```

### 1.2 五层架构总图

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ L3–L4  应用与接口层                                                          │
│                                                                             │
│  ┌──────────────────────┐  ┌──────────────────────┐  ┌──────────────────┐  │
│  │ 🟠 oscomp_runner      │  │ 🟠 Syscall 分发       │  │ 🟢 user_abi      │  │
│  │ user/src/bin/         │  │ os/src/syscall/mod.rs│  │ syscall/user_abi │  │
│  │ oscomp_runner.rs      │  │ 10,866 行             │  │ .rs              │  │
│  │ +610 / −67            │  │ SysResult + Errno    │  │ 指针边界校验      │  │
│  │ libc 感知、专项驱动器  │  │ 统一返回值           │  │                  │  │
│  └──────────────────────┘  └──────────────────────┘  └──────────────────┘  │
└─────────────────────────────────────────────────────────────────────────────┘
                                    ▼ ▼ ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ L2  核心子系统层（8 级全局锁序 · 无 BKL）                                     │
│                                                                             │
│  ┌────────────┐ ┌────────────┐ ┌────────────┐ ┌────────────┐              │
│  │ 🟠 内存 mm  │ │ 🟠 任务     │ │ 🟠 文件系统 │ │ 🟢 网络 net │              │
│  │ 2,585 行    │ │ task        │ │ fs          │ │ 3,140 行    │              │
│  │ +982/−795   │ │ 2,047 行    │ │ 9,567 行    │ │ 整目录新增   │              │
│  │             │ │ +830/−272   │ │ +8,525/−1,590│ │             │              │
│  │ 通用页表     │ │ 去 BKL      │ │ 五层 VFS    │ │ smoltcp     │              │
│  │ 按需 ELF     │ │ PostSwitch  │ │ 可写 EXT4   │ │ IPv4 TCP/UDP│              │
│  │ fork CoW    │ │ 跨核调度     │ │ procfs      │ │ AF_UNIX     │              │
│  │ VMA/mremap  │ │ 无死锁回收   │ │ PageCache   │ │ 回环        │              │
│  └────────────┘ └────────────┘ └────────────┘ └────────────┘              │
│                                                                             │
│  ┌────────────┐ ┌────────────┐ ┌────────────┐ ┌────────────┐              │
│  │ 🟢 IPC/SysV │ │ 🟢 事件与锁 │ │ 🟠 驱动     │ │ 🟠 陷阱     │              │
│  │ sysvipc.rs  │ │ epoll       │ │ drivers     │ │ trap        │              │
│  │ 1,481 行    │ │ eventfd     │ │ 890 行      │ │ 243 行      │              │
│  │             │ │ lock.rs     │ │ +851/−981   │ │ +134/−127   │              │
│  │ SHM/SEM/MSG │ │ EPOLLET     │ │ VirtIO 0.7  │ │ 新增 irq.rs │              │
│  │             │ │ timerfd     │ │ 双盘/网卡 IRQ│ │ 外部分发     │              │
│  │             │ │ signalfd    │ │             │ │             │              │
│  └────────────┘ └────────────┘ └────────────┘ └────────────┘              │
└─────────────────────────────────────────────────────────────────────────────┘
                                    ▼ ▼ ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ L1  硬件与并发基座（收拢全部 unsafe 与 target_arch）                          │
│                                                                             │
│  ┌────────────────────────────────┐  ┌────────────────────────────────┐    │
│  │ 🔵 hx-arch                      │  │ 🟢 hx-sync                      │    │
│  │ crates/hx-arch/  2,818 行/16 文件│  │ crates/hx-sync/ 1,963 行/8 文件 │    │
│  │                                 │  │                                 │    │
│  │ ← 原 os/src/arch/ 12 个文件迁入 │  │ IrqSpinLock / RwSpinLock        │    │
│  │   并扩写为 23 个文件            │  │ SleepMutex                      │    │
│  │                                 │  │ 64B CachePadded PerCpu          │    │
│  │ 新增：PLIC、SMP 启动、IPI TLB、 │  │ 回调式 WaitQueue + Pollable     │    │
│  │      user_access、codec、traits │  │                                 │    │
│  │                                 │  │ 依赖：hx-abi                    │    │
│  │ 依赖：hx-abi, hx-mm-types       │  │                                 │    │
│  └────────────────────────────────┘  └────────────────────────────────┘    │
│                                                                             │
│  ┌────────────────────────────────┐                                        │
│  │ 🟢 os/src/sync（瘦身）          │                                        │
│  │ 135 行，只剩钩子注入层          │                                        │
│  │ +135 / −214                     │                                        │
│  └────────────────────────────────┘                                        │
└─────────────────────────────────────────────────────────────────────────────┘
                                    ▼ ▼ ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ L0  纯契约与算法层（#![forbid(unsafe_code)] · 零硬件依赖）                    │
│                                                                             │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────┐ ┌──────────────┐      │
│  │ 🟢 hx-abi     │ │ 🟢 hx-mm-types│ │🟢 hx-driver-  │ │ 🟢 hx-vfs-core│      │
│  │ 1,036 行      │ │ 968 行        │ │   core       │ │ 2,567 行      │      │
│  │              │ │              │ │ 374 行        │ │              │      │
│  │ Errno        │ │ PhysAddr     │ │ BlockDevice  │ │ FileSystemType│      │
│  │ SysResult    │ │ VirtAddr     │ │ NetDevice    │ │ FileSystem    │      │
│  │ Linux ABI    │ │ PPN / VPN    │ │ CharDevice   │ │ Dentry        │      │
│  │ 类型          │ │ 三层 9+9+9   │ │ IrqHandler   │ │ Inode         │      │
│  │              │ │ 通用页表      │ │ 4KiB 多扇区  │ │ OpenFile      │      │
│  │ 无依赖        │ │              │ │              │ │ PageCacheView │      │
│  │              │ │ 无依赖        │ │ 依赖 hx-abi  │ │ 依赖 4 个     │      │
│  └──────────────┘ └──────────────┘ └──────────────┘ └──────────────┘      │
└─────────────────────────────────────────────────────────────────────────────┘
                                    ▼ ▼ ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ 机器层                                                                       │
│  RISC-V64 QEMU virt（单核/双核 PLIC + MMIO）                                 │
│  LoongArch64 QEMU virt（单核/双核 EIOINTC + PCI）                            │
└─────────────────────────────────────────────────────────────────────────────┘
```

### 1.3 实际 Crate 依赖图（从 Cargo.toml 读出）

```
            ┌─────────┐
            │  hx-abi │  ← 零依赖，纯契约
            └────┬────┘
      ┌──────────┼──────────┬─────────────┐
      ▼          ▼          ▼             ▼
┌──────────┐ ┌────────┐ ┌──────────┐ ┌─────────────┐
│ hx-sync  │ │ hx-arch│ │hx-driver-│ │ hx-vfs-core │
│          │ │        │ │  core    │ │             │
└────┬─────┘ └───┬────┘ └────┬─────┘ └──────┬──────┘
     │           │           │              │
     │      ┌────▼─────┐     │              │
     │      │hx-mm-types│    │              │
     │      └──────────┘     │              │
     │                       │              │
     └───────────────────────┴──────────────┘
                    （hx-vfs-core 依赖前四个）
```

依赖方向**严格单向**，没有任何反向上层 → 下层的引用。

---

## 二、逐层详解

### 2.1 L0 纯契约层（4 个全新 Crate，4,945 行）

这一层的设计约束写在每个 crate 的 `lib.rs` 文档注释里，非常严格：

| Crate | 行数 | 硬约束（来自 lib.rs） | 职责 |
|---|---|---|---|
| `hx-abi` | 1,036 | `#![forbid(unsafe_code)]`，零硬件依赖，`cargo test -p hx-abi` 可跑 | `Errno`、`SysResult`、Linux ABI `#[repr(C)]` 类型 |
| `hx-mm-types` | 968 | `#![forbid(unsafe_code)]`，零 `#[cfg(target_arch)]`，纯 `core` + `bitflags` | `PhysAddr`/`VirtAddr`/`PPN`/`VPN`、三层 9+9+9 通用页表算法 |
| `hx-driver-core` | 374 | `#![forbid(unsafe_code)]`，**解绑 `easy-fs`** | `BlockDevice`（4KiB 多扇区 + `flush()`）、`NetDevice`、`CharDevice`、`IrqHandler` |
| `hx-vfs-core` | 2,567 | `#![forbid(unsafe_code)]` | 五层 VFS：`FileSystemType` → `FileSystem` → `Dentry` → `Inode` → `OpenFile`，加统一 `PageCacheView` |

**为什么这层重要**：因为不依赖硬件、不用 unsafe，所以这些代码可以在**宿主机上直接跑单元测试**，秒级反馈，不用起 QEMU。文档记录 46/46 全绿。

`hx-driver-core` 还顺带解掉了一个历史包袱：原来内核直接依赖 `easy_fs::BlockDevice`，现在抽象成独立契约，EasyFS 只是众多实现之一。

### 2.2 L1 硬件与并发基座

#### `hx-arch`（🔵 迁移 + 重写，2,818 行 / 16 文件）

**变化方式**：不是新建，而是把原来 `os/src/arch/`（12 个文件）整体搬过来，同时在搬迁过程中大幅扩写。

对比搬迁前后的文件构成：

| 原 `os/src/arch/`（12 个） | 现 `crates/hx-arch/`（23 个） |
|---|---|
| `mod.rs` | `lib.rs` + `traits.rs`（六大 HAL Trait） |
| `riscv64/{mod,sbi,trap.S,switch.S,entry.S}` | `riscv64/{mod,sbi,trap,switch,entry}` |
| | 🟢 `riscv64/plic.rs`（外部中断控制器） |
| | 🟢 `riscv64/smp.rs` + `smp_entry.S`（从核启动） |
| | 🟢 `riscv64/trap_cx.rs`（trap frame 布局） |
| | 🟢 `riscv64/user_access.rs`（SMP 下原子访问用户内存） |
| | 🟢 `riscv64/fdt.rs`（设备树解析） |
| `loongarch64/{boot,mod,trap.S,switch.S,entry.S,linker.ld}` | `loongarch64/{boot,mod,trap,switch,entry}` |
| | 🟢 `loongarch64/irq.rs`（EIOINTC） |
| | 🟢 `loongarch64/smp.rs`（LA64 多核启动） |
| | 🟢 `loongarch64/trap_cx.rs` |
| | 🟢 `boot.rs`（顶层，双架构分派） |
| | 🟢 `codec.rs`（PTE 与信号 mcontext 编解码，纯 Rust） |

**收口效果**：原来说的「`target_arch` 条件编译散落 17 个文件 77 处」，现在全部集中到这一个 crate 里。

值得一提的是 `codec.rs`——它把 PTE 位布局和信号栈帧编解码抽成**纯 Rust 函数**，所以这两块逻辑也能在宿主机上测试，不必上板子。

#### `hx-sync`（🟢 全新，1,963 行 / 8 文件）

这是本周新增的第二个基座。核心是把并发原语从「RefCell 包装」升级成「真多核可用」：

| 原语 | 用途 |
|---|---|
| `IrqSpinLock` | 关中断自旋锁，中断上下文中唯一可用 |
| `RwSpinLock` | 读写自旋锁 |
| `SleepMutex` | 可睡眠互斥锁，用于可能阻塞的长路径 |
| `PerCpu<T>` | 64 字节 `CachePadded` 对齐，每核独立数据，避免伪共享 |
| `WaitQueue` + `Pollable` | 回调式事件等待，替代忙等轮询 |

设计上的一个关键点：`hx-sync` **不能反向依赖上层内核**。但等待队列需要唤醒任务、需要开关中断——这些能力在上层。解法是**静态细指针 vtable 注入**（`hooks`）：底层只定义 trait，上层在启动时把自己的函数指针塞进去。

#### `os/src/sync`（🟢 瘦身，135 行）

从 214 行删到 135 行，只剩钩子注入层。原来的 `UPSafeCell`（`RefCell` 包装，单核时代产物）全仓移除。

### 2.3 L2 核心子系统层

#### 内存 `mm`（🟠 大改，2,585 行，+982 / −795）

| 变化 | 说明 |
|---|---|
| 页表算法外移 | 三层 9+9+9 的映射/改权/重映射/空目录回收/OOM 回滚，全部下沉到 `hx-mm-types` |
| **ELF 按需装载** | 支持 musl/glibc PIE、高地址 `PT_INTERP` 动态解释器；冷启动 2,124ms → **3.3ms** |
| **fork CoW** | 写时复制替代深拷贝；153.0ms → **12.2ms**，复制页 10,504 → **1** |
| VMA / mremap | 六参数 mmap、区间拆分、`MAP_FIXED`、`MREMAP_MAYMOVE` 预分配与回滚 |
| `ArchUserAccess` | SMP 下用单条汇编标量读写用户物理页，避免持锁触发缺页 |

#### 任务 `task`（🟠 大改，2,047 行，+830 / −272）

**这是本周最难的改动**。移除全局 BKL 之后出现一个隐患：

> 线程 A 在核 1 上跑，正准备睡眠。它把「入队/唤醒/析构」这些动作做完之前，核 2 可能已经把它调度走或者回收了——而它还在**旧的内核栈**上。

解法是 `PostSwitch`：

```rust
// os/src/task/processor.rs
pub(super) enum PostSwitch {
    Requeue(TaskControlBlock),   // 重新入队
    Parked(TaskControlBlock),    // 挂起
    Recycle(TaskControlBlock),   // 回收
}
```

这些动作**不立即执行**，而是登记为 `post_switch`，等 `__switch` 真正切离旧栈之后，在 idle 栈上才执行。

配套的还有 `wake_permit: AtomicBool`，解决「条件检查与入睡之间，唤醒先到了」的 Lost-Wakeup 竞态。

其他补全：`clone`/TLS/`futex`/`robust_list`、`waitpid` 无死锁回收、`RLIMIT_CPU` 与间隔定时器。

#### 文件系统 `fs`（🟠 大改，9,567 行，+8,525 / −1,590）

改动量最大的子系统。核心是五层 VFS 落地：

```
FileSystemType（注册表，动态挂载）
    ↓
FileSystem（已挂载实例 / SuperBlock）
    ↓
Dentry（目录项缓存 dcache，支持挂载点穿越 ..）
    ↓
Inode（元数据 + Inode 侧统一 PageCacheView）
    ↓
OpenFile（移除了 6 个反向方法，统一 as_any() / pollable()）
```

新增的具体文件：

| 文件 | 行数 | 作用 |
|---|---|---|
| 🟢 `ext4/write.rs` | 1,445 | **原生可写 EXT4**：创建/写入/截断/脏页回写，关机刷盘后宿主机 `e2fsck -fn` **零错误** |
| 🟢 `ext4/native.rs` | 566 | EXT4 原生元数据操作 |
| 🟢 `overlay/native.rs` | 1,194 | 原生 overlay 实现 |
| 🟢 `procfs.rs` | 740 | `/proc` 文件系统（进程信息、`/proc/page_cache` 统计） |
| 🟢 `persistent/mod.rs` | 658 | 持久化数据盘（EasyFS 挂载到 `/persist`） |
| 🟢 `devfs.rs` / `symlink.rs` / `random.rs` / `mount.rs` / `opened.rs` | — | 设备文件、符号链接、`/dev/random`、挂载表、OpenFile 抽象 |
| 🟠 `mod.rs` | −570 | 从 2,270 行瘦身到约 500 行，逻辑分散到上面各文件 |

#### 网络 `net`（🟢 全新，3,140 行）

整个目录都是本周新建的：

| 文件 | 行数 | 内容 |
|---|---|---|
| 🟢 `socket.rs` | 999 | Socket 抽象层 |
| 🟢 `unix.rs` | 1,287 | **AF_UNIX**：STREAM/DGRAM/SEQPACKET、socketpair、`SO_PEERCRED`、非阻塞半关闭 |
| 🟢 `udp.rs` | — | UDP 分组与端口分配 |
| 🟢 `device.rs` | — | 网卡设备抽象 |
| 🟢 `mod.rs` | — | smoltcp 集成，IPv4 TCP/UDP + 回环，65s 优雅关闭回收 |

实测效果：iperf **6/6 全通过**、netperf **5/5 全通过**（上一版是 5 成 1 败 / 5 成 0 败）。

#### IPC / 事件（🟢 新增）

| 文件 | 行数 | 内容 |
|---|---|---|
| 🟢 `sysvipc.rs` | 1,481 | SysV **SHM / SEM / MSG** 全套 |
| 🟢 `eventfd.rs` | 672 | `eventfd` / `timerfd` / `signalfd` |
| 🟢 `epoll.rs` | — | epoll，含 **EPOLLET 边沿触发**（用代际号判定） |
| 🟢 `lock.rs` | 597 | `flock` / 文件锁 |

所有 I/O 对象统一实现 `Pollable`，接入 epoll/ppoll，共享同一套 `WakeCallback` 唤醒机制。

#### 驱动 `drivers`（🟠 大改，890 行，+851 / −981）

虽然净减少 130 行，但是**完全重写**：

| 变化 | 说明 |
|---|---|
| VirtIO 统一到 **0.7.0** | RV64 走 MMIO，LA64 走 PCI，一套代码两个平台 |
| 双盘支持 | 主盘挂载可写 EXT4 / Overlay，副盘 EasyFS 挂载 `/persist` |
| 网卡 IRQ 路由 | `VirtioNetDevice` 实现 `IrqHandler`，中断直连非阻塞 `poll_from_irq()` |
| 中断风暴防护 | 每次外部中断最多排空 32 次 `claim → handle → complete` |
| 删除 sdcard 驱动 | `drivers/block/sdcard.rs` −764 行（K210 平台已废弃） |

#### 陷阱 `trap`（🟠 大改，243 行，+134 / −127）

文件数只有 2 个，但改动关键：

| 变化 | 说明 |
|---|---|
| 🟢 新增 `irq.rs`（44 行） | 平台无关的外部中断分发：`init/enable/claim/complete`，屏蔽 RV64 PLIC 与 LA64 EIOINTC 的差异 |
| `trap_handler` 改造 | 入口接入 `enter_kernel()`（非 SMP 构建时是空函数）；`sret` 前接入 `leave_kernel` |

### 2.4 L3–L4 应用与接口层

| 模块 | 变化 | 说明 |
|---|---|---|
| `oscomp_runner` | 🟠 +610 / −67 | 新增 libc 感知（`musl`/`glibc` 分别准备用户态环境）、辅助目录与符号链接准备、`ltp`/`lmbench`/`libctest` 三个专项驱动器 |
| `syscall/mod.rs` | 🟠 10,866 行 | 返回值从 `isize` 统一为 `SysResult`，错误码改用强类型 `Errno` |
| `syscall/fs.rs` | 🟠 +2,196 / −492 | 本周单文件改动最大。VFS 路径解析、符号链接、元数据 |
| `syscall/process.rs` | 🟠 +1,850 / −347 | clone/futex/execve/信号重写 |
| `syscall/signal.rs` | 🟠 +706 / −177 | 双架构信号栈帧、跳板页 sigreturn |
| `user_abi.rs` | 🟢 新增 | 用户态指针与结构体边界校验 |

---

## 三、改动量明细表

### 3.1 按目录

| 目录 / 模块 | 性质 | 新增 | 删除 | 净变化 |
|---|---|---:|---:|---:|
| `crates/`（6 个新 Crate） | 🟢 全新 | +10,136 | 0 | **+10,136** |
| `os/src/syscall` | 🟠 大改 | +9,431 | −1,243 | **+8,188** |
| `os/src/fs` | 🟠 大改 | +8,525 | −1,590 | **+6,935** |
| `user/src` | 🟠 大改 | +3,692 | −649 | +3,043 |
| `os/src/net` | 🟢 全新 | +3,140 | 0 | **+3,140** |
| `os/src/mm` | 🟠 大改 | +982 | −795 | +187 |
| `os/src/task` | 🟠 大改 | +830 | −272 | +558 |
| `os/src/drivers` | 🟠 大改 | +851 | −981 | −130 |
| `os/src/trap` | 🟠 大改 | +134 | −127 | +7 |
| `os/src/sync` | 🟢 瘦身 | +135 | −214 | −79 |
| `os/src/arch` | 🔵 **整目录删除** | 0 | 迁出 | — |

### 3.2 单文件 Top 12

| 文件 | 性质 | 新增 | 删除 |
|---|---|---:|---:|
| `os/src/syscall/fs.rs` | 🟠 重写 | +2,196 | −492 |
| `os/src/syscall/process.rs` | 🟠 重写 | +1,850 | −347 |
| `os/src/syscall/sysvipc.rs` | 🟢 新增 | +1,481 | 0 |
| `os/src/fs/ext4/write.rs` | 🟢 新增 | +1,445 | 0 |
| `user/src/bin/net_abi_test.rs` | 🟢 新增 | +1,351 | 0 |
| `os/src/net/unix.rs` | 🟢 新增 | +1,287 | 0 |
| `os/src/fs/overlay/native.rs` | 🟢 新增 | +1,194 | 0 |
| `os/src/fs/overlay.rs` | 🟠 重写 | +737 | −348 |
| `crates/hx-vfs-core/src/tests_memfs.rs` | 🟢 新增 | +1,007 | 0 |
| `os/src/net/socket.rs` | 🟢 新增 | +999 | 0 |
| `os/src/fs/procfs.rs` | 🟢 新增 | +740 | 0 |
| `os/src/syscall/eventfd.rs` | 🟢 新增 | +672 | 0 |

### 3.3 删除的文件（部分）

| 文件 | 原因 |
|---|---|
| `os/src/arch/**`（12 个） | 🔵 迁至 `crates/hx-arch/` |
| `os/src/drivers/block/sdcard.rs`（−764） | K210 平台废弃 |
| `bootloader/rustsbi-*.bin` | 改用 OpenSBI `-bios default` |
| `Dockerfile` / `.dockerignore` | 评测机不需要 |
| `docs/ADAPTATION_NOTES.md`（−1,022） | 被 `docs/ARCHITECTURE.md` 取代 |
| `kernel-rv` | 改为构建产物，不入库 |

---

## 四、三个关键机制

### 4.1 PostSwitch：无 BKL 下安全切栈

**问题**：拆掉 BKL 后，线程可能在旧内核栈上被另一核调度或回收，导致 UAF。

**解法**：把危险动作延迟到切栈之后。

```
1. 运行态线程（on_cpu = true）
        ↓
2. 登记 PostSwitch（Requeue / Parked / Recycle）
        ↓
3. __switch 切到本核 idle 栈
        ↓
4. finish_post_switch：此时已在新栈，
   才置 on_cpu = false 并真正入队/释放
```

源码位置：`os/src/task/processor.rs` 的 `PostSwitch` 枚举 + `finish_post_switch()`

### 4.2 八级全局锁序

移出 BKL 的代价是**必须人工保证加锁顺序**，否则 AB-BA 死锁。规范写在 `docs/ARCHITECTURE.md §4`：

| Level | 类型 | 保护对象 | 可获取下级 |
|---|---|---|---|
| **0** | `SleepMutex` | 进程树 / `PID2PROCESS` / 挂载表变更 | Level 1~7 |
| **1** | `SleepMutex` | VFS 目录与 Inode 元数据 | Level 2~7 |
| **2** | `RwSpin` / `Sleep` | 进程地址空间（VMA / 页表） | Level 3~7 |
| **3** | `Irq` / `Sleep` | PageCache 索引与脏页表 | Level 4~7 |
| **4** | `IrqSpinLock` | FdTable / FsContext / SignalHandlers / Cred | Level 5~7 |
| **5** | `IrqSpinLock` | Pipe / Socket / Epoll / 设备 I/O 队列 | Level 6~7 |
| **6** | `IrqSpinLock` | WaitQueue / TimerWheel / TaskSchedState | Level 7 |
| **7** | 叶子锁 | Scheduler / FrameAllocator / Heap / Console / IrqController | **无（叶子）** |

**四条并发红线**（Code Review 必检）：

1. **禁止持自旋锁睡眠** —— 持有 `IrqSpinLock`/`RwSpinLock` 期间不得调 `schedule()`、`WaitQueue::wait_until()`
2. **禁止持锁访问用户态地址** —— `copy_from_user` 可能触发缺页重入
3. **同级双锁按内存地址升序获取** —— 如 `rename(dir_a, dir_b)`，强制 `Arc::as_ptr(&a) < Arc::as_ptr(&b)`
4. **中断路径只碰 Level 5~7 关中断锁** —— 不得分配大块内存或拿 `SleepMutex`

### 4.3 跨层依赖倒置

下层（如 `hx-arch`）需要回调上层（如 Trap 分发，`hx-sync` 需要唤醒任务），但又不能反向依赖。解法是**函数指针注入**：

```rust
// 启动时由 L4 注入
arch::install_kernel_trap(trap_from_kernel as usize);
arch::boot_secondary_cpus(...);
sync::init_hooks(...);
```

这样 Workspace 能严格保持 DAG。

---

## 五、性能实绩

| 场景 | 基线 | 现在 | 提升 |
|---|---|---|---|
| **ELF 按需冷启动**（8 MiB） | 2,124.1 ms | **3.3 ms** | **643×** |
| 物理帧 / 读盘扇区 | 8,475 / 16,412 | **268 / 28** | −97% / −99.8% |
| **fork → exec CoW**（40 MiB） | 153.0 ms | **12.2 ms** | **12.5×** |
| 复制页 / 峰值增量 | 10,504 页 / +41.2 MB | **1 页 / +1.1 MiB** | −99.99% |
| **双核 Pipe 调度派发** | 207,792 次 | **43 次** | **−99.98%** |
| 无效重入队 | 207,790 次 | **29 次** | −99.99% |

---

## 六、⚠️ 本周尚未完成的部分

`docs/ARCHITECTURE.md §2.2` 的 DAG 里规划了 **13 个 Crate**，目前只落地了 6 个：

| 层级 | Crate | 状态 |
|---|---|---|
| L0 | `hx-abi` / `hx-mm-types` / `hx-driver-core` / `hx-vfs-core` | ✅ 已完成 |
| L0 | `hx-sched`（Scheduler Trait + FIFO/RR/CFS） | ⬜ **尚未创建** |
| L1 | `hx-arch` / `hx-sync` | ✅ 已完成 |
| L2 | `hx-mm` / `hx-task` / `hx-fs` / `hx-drivers` / `hx-net` / `hx-ipc` | ⬜ **尚未创建**（代码仍在 `os/src/`） |
| L3 | `hx-syscall` | ⬜ **尚未创建** |

也就是说，**L0/L1 基座已经拆干净了，但 L2 的六个子系统仍然是 `os/src/` 下的内嵌模块**：

| 仍在 `os/src/` | 文件数 | 行数 |
|---|---:|---:|
| `os/src/syscall` | 15 | 10,866 |
| `os/src/fs` | 19 | 9,567 |
| `os/src/net` | 5 | 3,140 |
| `os/src/mm` | 10 | 2,585 |
| `os/src/task` | 9 | 2,047 |
| `os/src/drivers` | 8 | 890 |

这是下一阶段的自然延续——按 `ARCHITECTURE.md` 的说法是「上层子系统按需剥离」。

---

## 七、附：本周提交清单（30 个）

### 11-25（11 个）

| 提交 | 主题 | 改动 |
|---|---|---|
| `605f4969` | 支持 RISC-V QEMU 双核调度与 TLB 同步 | 44 文件 +1,131/−268 |
| `d80a3808` | merge: 整合官方盘适配与双架构更新 | 11 文件 +124/−57 |
| `28ed86c2` | chore: 精简遗留代码、构建配置与项目文档 | 51 文件 +328/−3,608 |
| `f83938f5` | fix: 隔离旧评测盘兼容特判 + Linux ELF 入口 ABI | 25 文件 +528/−152 |
| `a74cbdf4` | feat: VFS 挂载、独立 tmpfs、随机设备、跨进程 futex | 32 文件 +2,783/−388 |
| `31aa0ce7` | feat: IPv4 网络栈与 EasyFS 持久化数据盘 | 79 文件 +6,223/−1,844 |
| `b86a31a9` | test: 可选的调度切换计数 | 5 文件 +33/−1 |
| `5c46b5b0` | feat: 管道 I/O 在事件驱动等待队列上阻塞 | 14 文件 +618/−73 |
| `fdd11308` | perf: 位图跟踪物理帧 + 单页 TLB 刷新 | 4 文件 +64/−46 |
| `1975534f` | feat: 64 位信号、作业控制、faccessat、终端 ioctl | 20 文件 +1,225/−295 |
| `379ec5bf` | feat: Unix 套接字 + 边沿触发 epoll | 34 文件 +3,389/−306 |

### 11-26（2 个）

| 提交 | 主题 | 改动 |
|---|---|---|
| `bca16c8f` | PR-25：LTP 批量修复 + 执行器改造 + 原盘验收 | 35 文件 +3,552/−486 |
| `ac281851` | fix: procfs::entries 持锁重入导致 busybox panic ★ | 1 文件 +10/−1 |

### 11-27 ~ 11-29（10 个）

| 提交 | 主题 | 改动 |
|---|---|---|
| `9aeabdd3` | PR-26：ABI 补齐 + 双架构原盘复测 | 35 文件 **+7,646**/−372 |
| `ff035c8a` | PR-27：根 Workspace + hx-abi/hx-sync 基座 | 44 文件 +4,032/−64 |
| `565a6456` | PR-28：hx-mm-types + hx-arch 双架构 HAL | 66 文件 +3,962/−1,364 |
| `621572ef` | PR-29：hx-driver-core + hx-vfs-core 五层 VFS | 57 文件 **+7,401**/−2,238 |
| `441874d0` | refactor: 通用页表 + 双架构 PTE 编解码 | 24 文件 +561/−1,283 |
| `8e149a20` | refactor: 统一 ABI 类型 + SysResult/Errno | 54 文件 +2,940/−2,803 |
| `435dbef6` | refactor: 等待队列迁移至 hx-sync + 修 SMP 唤醒竞态 | 21 文件 +492/−556 |
| `b47e62cf` | refactor: 移除全仓 UPSafeCell + 修跨锁 I/O | 51 文件 +1,127/−1,187 |
| `296dc82b` | refactor: VFS 双轨收口 + OpenFile/PageCacheView 统一 | 59 文件 +5,818/**−8,017** |

### 12-01 ~ 12-02（7 个）

| 提交 | 主题 | 改动 |
|---|---|---|
| `3357af74` | PR-30：VirtIO 0.7.0 + 原生可写 EXT4 + 脏页回写 | 19 文件 +2,488/−569 |
| `e7ed1a5f` | PR-31：移除全局 BKL + PostSwitch 安全切栈 + 真多核 | 19 文件 +150/−138 |
| `62d9e9b6` | PR-32：双架构外部中断（PLIC/EIOINTC）+ 网卡 IRQ | 13 文件 +497/−21 |
| `88224c48` | PR-33：LoongArch64 SMP + IPI 远程 TLB 失效 | 9 文件 +244/−9 |
| `7b2bc8c6` / `f5bf893e` | docs: 12 组全量回归结果 | 各 1 文件 +50 |
| `5b692579` | fix: 无 BKL 下 waitpid/exit AB-BA 死锁 | 4 文件 +39/−20 |
| `9500b65b` | docs: 12 组回归 + 跨版本性能 A/B 对照 | 1 文件 +33 |

> ★ 标记的是本文档作者（rcore-dev）的提交。

---

## 八、一句话总结

**这一周把项目从「单体 crate 的教学内核」推进到「五层 Cargo Workspace 的双架构真 SMP 宏内核」：6 个全新基座 Crate（9,726 行）+ L2 六大子系统全面重构（+24,000 行）+ 5 个全新功能域（网络、AF_UNIX、SysV IPC、可写 EXT4、procfs）；同步原语从 RefCell 换成真多核可用的 IrqSpinLock 族并配套 8 级锁序与 PostSwitch；性能上 ELF 冷启动 643×、fork CoW 12.5×、双核 Pipe 派发降载 99.98%。L0/L1 基座已拆干净，L2 六个子系统待下一步剥离。**
