# 进程子系统改造阶段 5：`vfork` 的借用与完成协议

基线 [`dcfb2e09`](PROCESS_MM_STAGE4.md)，分支 `feat/process-lifecycle`。

## 实现

- raw `clone` 与 `clone3` 共用 `CLONE_VFORK` 路径。`CLONE_VM` 决定是否共享 `Mm`，`CLONE_VFORK` 决定是否等待，二者不再由 CoW + `yield` 模拟。有 `CLONE_VM | CLONE_VFORK` 时允许沿用调用者的用户栈，普通跨组 `CLONE_VM` 仍要求独立用户栈。只有发起创建的任务阻塞，不要求它是组长，也不暂停同组其他线程。
- 每次创建使用单独的 `VforkCompletion`。父任务先注册，再允许子任务入队；锁外等待，通过完成谓词和调度器的 wake permit 处理先完成后 park、虚假唤醒等竞态。未发布子任务的错误路径直接撤销注册。
- 子任务结束对旧地址空间的运行使用并退还旧 trap lease 后，退出路径发出完成；exec 路径在提交新镜像及 trap 现场后发出完成。可恢复的 exec 失败不完成；成功 exec 不等同于等待新镜像退出。完成与 PID 或整个 `Mm` 是否已析构无关。
- 普通信号不让父任务提前返回；`SIGKILL` 或已提交的组退出可取消等待，调用任务退出而不会向用户态报告一个丢失子 PID 的 `EINTR`。取消不会拆掉仍由子任务持有的 `Mm`。
- 仍未实现非组长 exec 的身份交接与兄弟收敛、可独立共享的 `FsContext`/`Sighand`、统一 wait 事件/rusage。未做系统性分配故障注入或性能对照。

## 验证

WSL Ubuntu / QEMU 10.2.1；RV64 采用仓库固定 nightly，LA64 采用 Rust 1.98.1。双架构均以 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| 阶段 4 内核 + 新版进程 ABI，RV64 四核 | CoW fork 和共享 VM 用例通过；多线程组内 raw vfork 仍返回 `EAGAIN`，新版运行器按预期判失败。 |
| 进程 ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过。覆盖 raw vfork、非组长 clone3 vfork、旁线程持续运行、失败 exec 不唤醒、普通信号延后交付、成功 exec 即可唤醒（新镜像阻塞读管道，必须由返回后的调用者解除）、退出唤醒、`SIGKILL` 取消后子任务仍可运行、TID 写回失败回滚、快速退出，以及无 `CLONE_VM` 的 CoW 隔离。 |
| RV64 双核进程 ABI 复跑 | 24/24 通过。每轮含 12 次共享 VM 子任务快速退出。 |
| VFS ABI 与其他集成回归 | VFS 双架构 1/2/4/8 核 8/8 通过。Pipe wait 双架构双核，网络 ABI（RV64 双核、LA64 单核），以及 RV64 单核 fork COW、mmap/VMA 均通过。 |
| 官方 RV64 原盘 `basic` | 单核和双核，均为 musl 102/102、glibc 102/102；未运行 LA64 原盘。 |
| RV64 `pthread_abi.c` 专项 | musl 单/双核通过。glibc 单/双核通过创建、join、TLS、互斥量和条件变量压力段，随后仍在用户态 `0x400134e` 触发非法指令，与前阶段对照一致，不计通过。 |

日志在 WSL `~/oscomp-work/process-stage5/`。复现命令与[阶段 4](PROCESS_MM_STAGE4.md#验证)相同，换成本阶段内核；`test_process_fork.sh` 要求所有过程标记，正常关机不足以判定通过。
