# `hx-abi` 与 `hx-sync`（含控制台串行化）设计文档

## 1. 模块定位与边界

- **所属架构层级**：
  - `crates/hx-abi`：**Layer 0（纯契约与算法层）**，承载 Linux 系统调用错误码、通用标志位与 `#[repr(C)]` ABI 数据结构契约，开启 `#![forbid(unsafe_code)]`。
  - `crates/hx-sync`：**Layer 1（硬件与并发基座层）**，承载关中断自旋锁、读写自旋锁、可睡眠互斥锁、Cacheline 对齐的 `PerCpu<T>` 以及回调式 `WaitQueue` / `Pollable` 事件底座。
  - `os/src/sync/mod.rs`、`os/src/console.rs`、`os/src/fs/stdio.rs`：**Layer 4（内核装配与控制台接入层）**，负责在启动早期注入双架构中断与任务阻塞/唤醒钩子，并通过“进程级 TTY 行缓冲 + Level 7 串口叶子锁”双层机制串行化多核控制台输出。
- **负责范围（In Scope）**：
  - 统一 POSIX `Errno`、`SysResult<T>` 及文件/时间类基础 ABI 结构与布局校验。
  - 基于每核嵌套计数的本地中断屏蔽守卫 `IrqGuard`、`IrqSpinLock<T>` 与写者优先 `RwSpinLock<T>`。
  - 不屏蔽中断的可睡眠互斥锁 `SleepMutex<T>`。
  - 64 字节缓存行对齐的 `CachePadded<T>` 与 `PerCpu<T>`（`MAX_CPUS = 8`）。
  - 支持任意 `WakeCallback`（直接任务唤醒或 `epoll`/`ppoll` 就绪通知）的回调式 `WaitQueue`、`WaitToken`、`PollEvents` 与 `Pollable` Trait。
  - 多核安全的内核日志与用户态标准输出串行化。
- **明确不负责范围（Out of Scope）**：
  - 具体架构的 CSR 寄存器指令编码（RISC-V `sstatus.SIE` / LoongArch64 `CRMD.IE` 由架构层实现并通过 `ArchHooks` 注入，后续在 PR-28 收口至 `hx-arch`）。
  - 任务控制块（TCB）内部状态机与调度就绪队列实现（由 `os::task` 实现并通过 `TaskHooks` 注入）。
  - 上层各子系统对残留 `UPSafeCell` 和大内核锁（BKL）的全面替换（按路线图在 PR-31 分层推进）。
- **允许依赖的 crate 白名单（对照 [ARCHITECTURE.md](../ARCHITECTURE.md) §2.2 DAG）**：
  - `hx-abi`：仅依赖 `bitflags`（零内部 crate 依赖，零 `#[cfg(target_arch)]`）。
  - `hx-sync`：仅依赖 `hx-abi` 与 `bitflags`（严禁反向依赖 `os`，零 `#[cfg(target_arch)]`）。

---

## 2. 核心数据结构与公开 Trait 契约

### 2.1 `hx-abi` 契约

- **`Errno` 与 `SysResult<T = usize>`**：完整对齐 Linux `asm-generic/errno.h`（`EPERM = 1` 至 `ETIMEDOUT = 110` 等），提供 `Errno::as_neg_isize()`、`Errno::from_ret(isize)` 双向无损转换。
- **文件系统与时间 ABI 结构**：`OpenFlags`、`AtFlags`、`SeekFrom`、`StatFs`、`IoVec`、`Timespec`、`Timeval` 全部采用显式宽度与 `#[repr(C)]` 布局，附带 64 位 Linux ABI 尺寸与字段偏移单元测试。

### 2.2 `hx-sync` 静态依赖倒置与原语契约

为严格保持 `hx-sync` 不反向依赖上层 `task` 或具体架构模块，`hx-sync::hooks` 定义两组极简函数指针表，在 `rust_main` 启动早期通过 `sync::init_hooks()` 一次性注入（宿主机 `cargo test` 下自动切换至线程局部 Mock 机器）：

| 钩子表 | 字段签名 | 语义契约 |
|---|---|---|
| `ArchHooks` | `cpu_id: fn() -> usize` | 返回当前核逻辑编号（`< MAX_CPUS`） |
| `ArchHooks` | `irq_enabled: fn() -> bool` | 查询当前核本地中断是否处于开启态 |
| `ArchHooks` | `irq_disable: fn() -> bool` | 屏蔽当前核本地中断并返回修改前使能态 |
| `ArchHooks` | `irq_restore: fn(bool)` | 若入参为 `true`，重新开启当前核本地中断 |
| `TaskHooks` | `current_waker: fn() -> Option<Arc<dyn WakeCallback>>` | 构造当前任务的唤醒句柄并清除残留唤醒许可 |
| `TaskHooks` | `park_current: fn(Option<u64>) -> SysResult<()>` | 阻塞当前任务，支持纳秒超时（`ETIMEDOUT`）与信号打断（`EINTR`） |
| `TaskHooks` | `check_interrupted: fn() -> bool` | 检测当前任务是否存在可中断阻塞的待决信号 |
| `TaskHooks` | `monotonic_time_ns: fn() -> u64` | 读取单调时钟纳秒值，用于重算剩余超时预算 |

对外暴露的核心同步与事件类型：

- `IrqGuard` / `IrqSpinLock<T>` / `RwSpinLock<T>`：关中断保护原语；`RwSpinLock` 通过 `WRITER_WAITING` 位阻止新读者插队，避免写者饥饿。
- `SleepMutex<T>`：由原子锁状态位与内部 `WaitQueue` 组成，持锁期间允许响应中断与触发缺页/磁盘 I/O。
- `CachePadded<T>` / `PerCpu<T>`：`#[repr(align(64))]` 隔离每核槽位，消除多核伪共享（False Sharing）。
- `PollEvents` / `WakeCallback` / `WaitQueue` / `WaitToken` / `Pollable`：
  - `WaitQueue::register_callback(events, cb) -> WaitToken`：登记持久回调（供 `epoll`/`ppoll` 复用），`WaitToken` 析构时自动摘除。
  - `WaitQueue::wait_until(timeout_ns, cond) -> SysResult<()>`：先登记一次性唤醒回调再复检条件 `cond()`，杜绝“条件检查与入睡之间”的丢唤醒竞态。

### 2.3 等待与唤醒交互时序（零丢唤醒契约）

```mermaid
sequenceDiagram
    participant Waiter as 等待线程 (WaitQueue::wait_until)
    participant WQ as WaitQueue (Level 6 IrqSpinLock)
    participant TCB as TaskControlBlock (wake_permit + Status)
    participant Waker as 唤醒方 (对端线程 / IRQ)

    Waiter->>TCB: current_waker() 置 wake_permit = false
    Waiter->>WQ: 插入一次性 WaitEntry(waker)
    Waiter->>Waiter: 复检 cond() == false
    par 唤醒早于入睡 (竞态窗口)
        Waker->>WQ: wake_one / wake_all 取出 WaitEntry 并释放队列锁
        Waker->>TCB: wake() 置 wake_permit = true 并尝试 wake_blocked_task
    and 准备阻塞切换
        Waiter->>TCB: park_current_unless_permitted() 持任务锁检查 wake_permit
        Note over Waiter,TCB: 若 wake_permit == true 则消费许可直接返回，不进入 Blocking；否则置 Blocking 并切出
    end
```

---

## 3. 并发模型与锁序

对照 [ARCHITECTURE.md](../ARCHITECTURE.md) §4 的全局 8 级锁序：

| 组件 / 原语 | 锁类型 | 所属锁级别 | 允许嵌套的下层锁 | 说明 |
|---|---|---|---|---|
| `SleepMutex<T>` | 可睡眠互斥锁 | **Level 0 ~ 3** | Level 1 ~ 7（含内部 Level 6 `WaitQueue`） | 慢路径入队等待时仅短持内部 `WaitQueue` 锁，睡眠前释放所有自旋锁 |
| `RwSpinLock<T>` / `IrqSpinLock<T>` | 关中断自旋锁 | **Level 2 ~ 7** | 仅允许严格更大 Level 号的锁 | 每核维护 `irq_depth` 与 `saved_irq` |
| `WaitQueue` 内部状态 | `IrqSpinLock<WaitQueueState>` | **Level 6** | **Level 7**（调度器就绪队列锁） | `wake_one` / `wake_all` 先将回调拷入栈数组并释放 Level 6 锁，再回调唤醒 |
| `CONSOLE_LOCK` | `IrqSpinLock<()>` | **Level 7（叶子锁）** | **无（严禁再拿任何锁）** | 仅包裹 `arch::console_putchar` 字节循环 |

### 中断上下文与四条红线保障

1. **禁止持自旋锁睡眠**：`WaitQueue::wait_until` 与 `SleepMutex::lock` 在进入 `park_current` 前均通过 `debug_assert_eq!(current_irq_depth(), 0)` 断言当前核未持有任何关中断自旋锁（注：PR-31 移除 BKL 前，BKL 在任务切换保存完上下文后由 `leave_kernel` 释放）。
2. **禁止持锁访问用户态地址**：`Stdout::write` 先在锁外遍历 `UserBuffer` 将数据拷入内核 `Vec<u8>`，随后才更新进程 `tty_line_buf` 或获取 `CONSOLE_LOCK`。
3. **严格锁序（Level 4 → Level 7）**：`ProcessControlBlock::flush_tty()` 先在进程内部借用（Level 4 语义）下用 `core::mem::take` 取出待刷行缓冲并立即释放借用，随后再调用 `console::write_bytes` 获取 Level 7 `CONSOLE_LOCK`。
4. **中断与 Panic 安全性**：
   - `WaitQueue::wake_one` / `wake_all` 使用栈上定长批次（`BATCH = 8`）摘取回调，不在中断路径触发堆分配。
   - `os/src/lang_items.rs` 的 `panic` 处理器使用独立无锁 `RawConsole` 直接写串口，即使持 `CONSOLE_LOCK` 期间发生异常也不会自死锁。

---

## 4. 关键机制与边界条件

### 4.1 双层控制台串行化（根治 SMP `test_pipe` 串口交错）

在 RISC-V64 双核（`SMP=1`）下，官方 `basic` 组的 `test_pipe` 父子进程分别在不同 Hart 上并发调用 `printf("cpid: %d\n", cpid)`。C 库或多次 `write(1, ...)` 系统调用可能将同一行拆成多段，或在大内核锁释放窗口发生跨核穿插，导致评测机正则匹配失败（基线 `98/102`）。

本模块采用**双层串行化**彻底消除字节级与行级交错：

1. **进程级 TTY 行缓冲（`ProcessControlBlockInner::tty_line_buf`）**：
   - `Stdout::write` 将未遇到 `\n` 的片段暂存至当前进程的 `tty_line_buf`（上限 `TTY_LINE_BUF_LIMIT = 1024` 字节，超限立即整块刷出以限制内存占用）。
   - 一旦出现 `\n`，将前缀积压内容与当前完整行合并，单次调用 `console::write_bytes` 原子写出。
2. **全生命周期显式刷新边界**：
   - 为确保无换行提示符（shell prompt）及父子进程输出时序符合 POSIX 直觉，在以下边界均主动调用 `flush_tty`：`fork`（复制前先刷父进程缓冲，子进程以空缓冲起步）、`exec`、进程组/末线程退出（早于置 `is_zombie = true` 与唤醒父进程 `waitpid`）、`Stdin::read`、`waitpid`/`waitid`、`poll_wait`、`sleep`/`nanosleep` 以及关闭 TTY 描述符（`close`/`close_range`）。
3. **字节级串口叶子锁（`CONSOLE_LOCK`）**：
   - 内核 `print!`/`println!` 与用户态 `console::write_bytes` 共享同一把 Level 7 `IrqSpinLock<()>`，且修复了 `RawStdout::write_str` 按 UTF-8 `bytes()` 逐字节输出（避免多字节字符截断）。

### 4.2 异常回滚与边界处理

- **非 LIFO `IrqGuard` 析构**：每核 `CpuIrqState` 记录最外层进入时的 `saved_irq: bool` 与 `depth: usize`。即使两个 `IrqSpinGuard` 按先内后外或先外后内任意顺序释放，硬件中断都只会在 `depth` 从 `1` 归零时按最外层 `saved_irq` 恢复，绝不提前开中断。
- **信号中断与超时清理**：`WaitQueue::wait_until` 通过局部 `CleanupGuard`（Drop trait）管理一次性等待项，无论因条件满足、`EINTR`、`ETIMEDOUT` 还是中途提前返回，队列中都不会遗留陈旧 `WaitEntry`。
- **POSIX 错误事件透传**：`WaitQueue` 事件过滤遵循 POSIX `poll`/`epoll` 规范，`PollEvents::ERR | HUP | NVAL` 无条件匹配并唤醒已注册等待者。

---

## 5. 验证与回归门禁

### 5.1 宿主机单元测试

```bash
cargo test -p hx-abi -p hx-sync -p easy-fs
```

- `hx-abi`（6 项）：Linux 错误码映射与返回值往返、`OpenFlags` 访问模式、`SeekFrom`、`Timespec`/`Timeval` 合法性及 64 位 C 结构体尺寸/对齐断言。
- `hx-sync`（11 项）：嵌套与乱序 `IrqGuard` 计数、`IrqSpinLock` 多线程竞争、`RwSpinLock` 多读单写与并发一致性、`SleepMutex` 阻塞互斥（不关中断）、`PerCpu` 64B 对齐与按核路由、`WaitQueue` 条件唤醒/超时/`EINTR`、`WaitToken` Drop 自动注销及 `Pollable` 自定义 `epoll` 风格回调驱动。

### 5.2 内核零告警构建门禁

```bash
make all
make all SMP=1
make kernel-la
```

三套配置均须保持 **0 条编译器告警**，且根目录产物 `./kernel-rv` 与 `./kernel-la` 契约不变。

### 5.3 QEMU 双架构与双核回归门禁

```bash
# RISC-V64 单核 / LoongArch64 单核官方原盘 basic 门禁（102/102）
python3 tools/oscomp/run_official_matrix.py ~/sdcard-rv.img /tmp/pr27-rv-up basic \
  --suite ~/testsuits-pre-20250615 --kernel kernel-rv --smp 1 --legacy-image --strict
python3 tools/oscomp/run_official_matrix.py --arch loongarch64 ~/sdcard-la.img /tmp/pr27-la-up basic \
  --suite ~/testsuits-pre-20250615 --kernel kernel-la --smp 1 --legacy-image --strict

# RISC-V64 双核（SMP=1）官方原盘 basic 连续 5 次门禁（98/102 -> 102/102）
make all SMP=1 KERNEL_OUT=/tmp/kernel-rv-smp
for i in 1 2 3 4 5; do
  python3 tools/oscomp/run_official_matrix.py ~/sdcard-rv.img "/tmp/pr27-rv-smp-$i" basic \
    --suite ~/testsuits-pre-20250615 --kernel /tmp/kernel-rv-smp --smp 2 --legacy-image --strict
done

# SMP / Pipe 等待 / LoongArch64 启动专项回归
KERNEL=/tmp/kernel-rv-smp bash tools/oscomp/test_smp.sh /tmp/pr27-smp.log
KERNEL=/tmp/kernel-rv-smp QEMU_SMP=2 bash tools/oscomp/test_pipe_wait.sh /tmp/pr27-pipe-smp.log
KERNEL=kernel-la bash tools/oscomp/test_loongarch_boot.sh /tmp/pr27-la.log
```
