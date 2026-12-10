# 进程子系统改造阶段 6A：可逆 exec 准备与存活者身份交接

基线 [`202e63fc`](PROCESS_VFORK_STAGE5.md)，分支 `feat/process-lifecycle`。

## 实现与边界

- `ExecImage` 在未发布的地址空间中准备 ELF、栈、auxv 和 trap 现场。准备失败不改运行任务的地址空间、TID 或文件表。选取调用线程自己的文件表并应用 CLOEXEC 是最后一个可返回错误的提交步骤，不从已退出的组长取文件表。
- `execve` 和 `execveat` 都允许唯一存活的非组长接管原 TGID。前组长必须已退出，所有其他成员必须已经离核。PCB 锁内一起提交组长槽、Linux TID 和新 `Mm`；原调用 TID 不再可查，它的 PID 预留在锁外释放。亲属关系及原线程组 PID 不变。两种 exec 入口均保留已经准备好的用户寄存器现场。
- 普通 Linux 非组长退出后，在 `PostSwitch::Recycle` 确认离核才从组成员表摘除。教学 `waittid` 也不会在目标还在离核过程中时回收资源，并保留组长槽 0。这样 exec 不会把“已写退出码”误判为“已不再使用内核栈”。
- **不是完整的多线程 exec**：其他成员还活着、或已经退出但尚未离核时，仍返回 `EBUSY`，不会主动终止兄弟线程。还没有加入 `Execing` 提交状态、可取消的兄弟收敛协议或统一 wait/rusage。未做系统性故障注入或性能对照。

下一切片需先在组状态中登记唯一 exec 提交者，再阻止此期间的新成员发布；兄弟线程的终止请求必须区别于 `exit_group`，并在安全点处理。等待以 `PostSwitch` 离核为完成条件，不应只看退出码；组级致命信号与阻塞 syscall/vfork 的取消也要有对照测试。

## 验证

WSL Ubuntu / QEMU 10.2.1。RV64 使用仓库固定 nightly，LA64 使用 Rust 1.98.1。两套内核均以 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| 阶段 5 内核 + 新版进程 ABI，RV64 四核 | fork、共享 `Mm` 和 vfork 用例通过；原组长退出后，非组长仍持续收到 `EBUSY`，新版用例按预期失败。 |
| 进程 ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过。验证有存活兄弟时拒绝替换；坏 ELF 后仍保有原 TID 与 CLOEXEC；`execve` / `execveat` 交接后 TGID 不变，旧 TID 不可查且能重新分配，只有一个成员，文件表来自调用线程。 |
| RV64 双核进程 ABI 复跑 | 24/24 通过。 |
| ELF 入口、VFS ABI | ELF 入口双架构各 1/2 核 4/4 通过；VFS ABI 双架构各 1/2/4/8 核 8/8 通过。 |
| 其他集成回归 | 双架构双核 Pipe wait；RV64 双核和 LA64 单核网络 ABI；RV64 单核 fork COW、mmap/VMA 均通过。 |
| 官方 RV64 原盘 `basic` | 单核、双核下 musl/glibc 均 102/102；未运行 LA64 原盘。 |

原始日志在 WSL `~/oscomp-work/process-stage6/`。[阶段 4 的构建和运行命令](PROCESS_MM_STAGE4.md#验证)可复用。新版运行器要求 `execve` 和 `execveat` 各输出一次准备回滚与新组长标记，正常关机不能替代这些判据。
