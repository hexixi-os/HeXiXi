# 进程子系统改造阶段 6B：多线程 exec 收敛

基线 [`d4aac85c`](PROCESS_EXEC_STAGE6A.md)，分支 `feat/process-lifecycle`。

## 实现与边界

- `execve` / `execveat` 先准备未发布的 ELF、用户栈和 trap 现场。坏 ELF 不关闭 CLOEXEC fd、不改 TID，也不停止兄弟。准备成功后，在 PCB 锁内登记唯一 exec 提交者；同一把锁门控教学线程、Linux 组内 clone 和跨组 fork 的发布。已经发布的兄弟纳入收敛；未发布的任务正常回滚。
- exec 请求与组退出分开。兄弟在 syscall / trap 安全点退出，仍执行 robust futex、`clear_child_tid`、fd 绑定和 trap lease 清理；退休组长不触发教学 ABI 的隐式组退出。普通可中断等待、futex、教学同步/定时等待、终端轮询、job stop 和 vfork 等路径可被终止请求解除。真正的内核互斥锁、页缓存或设备 I/O 等待不会被强制拆栈，仍须等其完成。`exit_group` 或 SIGKILL 可以在镜像提交前取得组退出权，首个组终态不会被后续退出覆盖。
- 提交者在 PCB 谓词下注册等待，在锁外 park。只有 `PostSwitch::Recycle` 确认兄弟已经离核，才可以安装新 `Mm`。最后读取组凭据填充 auxv、使用调用线程的最新文件表执行私有化及 CLOEXEC，并在 PCB 锁内提交镜像、TGID 和组长槽。`tgkill`/`tkill` 在实际投递前重新验证 TID，避免把针对调用者旧 TID 的信号投给新组长。
- vfork 完成令牌由子进程持有，而不是绑在旧组长上；换镜像或子组最后一员释放旧地址空间才通知 vfork 调用者。若 exec 取消一个正在等 vfork 的兄弟，该兄弟不返回到旧用户程序，已经发布的独立子组不被误杀。
- **仍有边界**：尚未在可逆区预留 fd 快照容量。最终快照可能因分配失败而失败；若已要求存活兄弟退出，则选择致命组退出，不返回到已拆组的旧镜像。没有进行分配故障注入或性能对照。`FsContext` / `Sighand` 独立共享、统一 wait 事件及 rusage 仍未实现。 fd 容量预留见后续[阶段 6C](PROCESS_EXEC_STAGE6C.md)。

## 验证

WSL Ubuntu / QEMU 10.2.1。RV64 使用仓库固定 nightly，LA64 使用 Rust 1.98.1，均以 `SMP=1 LOCKDEP=1` 构建。脚本核对成功标记及其数量，不用正常关机代替通过。

| 检查 | 结果 |
|---|---|
| 阶段 6A 内核 + 新版进程 ABI，RV64 四核 | 按预期失败：尚有兄弟时，连坏镜像都先返回 `EBUSY`，而不是准备阶段的 `ENOEXEC`。 |
| 进程 ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过。覆盖原组长先退出、非组长 exec 停掉忙跑的旧组长、组长 exec 停掉 futex 和教学信号量等待者、取消兄弟的 vfork 等待但保留子组、`clear_child_tid`、坏 ELF 回滚、CLOEXEC、旧 TID 释放，以及 exec 与 exec/clone/`exit_group`/SIGKILL 的竞争。 |
| 专项复跑 | RV64 双核 24/24，LA64 八核 12/12。 |
| 其他回归 | VFS ABI 双架构各 1、2、4、8 核 8/8；Pipe wait 双架构双核；网络 ABI（RV64 双核、LA64 单核）；RV64 单核 fork COW、mmap/VMA、ELF demand，均通过。 |
| 官方 RV64 原盘 `basic` | 单核、双核下 musl/glibc 均 102/102；未运行 LA64 原盘。 |

日志在 WSL `~/oscomp-work/process-stage6b/`，可用 [阶段 4 的命令](PROCESS_MM_STAGE4.md#验证)复现。先前复跑中，旧 fork 用例在线程并发期间首次读取尚未驻留的日志字符串，遇到 `EFAULT`；该日志现在在断言和 `waittid` 完成后写出并检查写入长度，不改变 fork 期间存在兄弟的测试条件。未在本阶段改动用户内存读写的缺页策略。
