# 进程子系统阶段 18：创建前校验

- 两个入口先拒绝各自 ABI 的未知位和非法参数。共同校验拒绝 FS 与 NEWNS/NEWUSER、THREAD 与 NEWUSER/NEWPID、NEWIPC 与 SYSVSEM、NEWPID 与 PARENT 等冲突。旧 clone 复用 parent_tid 参数，PIDFD 不能再同时指定 PARENT_SETTID。clone3 仍检查 pidfd 输出地址、大小及尾部字段。
- 通过组合检查但超出当前创建模式支持范围的标志返回 EOPNOTSUPP，不再混入 EINVAL。未新增 namespace、pidfd 等能力。线程模式保留 pthread 使用的 SYSVSEM 兼容标志，独立组不支持共享 SysV undo。
- 统一检查显式栈指针的用户地址上限。CHILD_SETTID 在分配身份前检查写权限和对齐，仍由子任务在首次返回用户态前复核并在自己的地址空间写入。预检不固定页面，不保证抵抗另一线程之后的 unmap；未改变仅 CHILD_CLEARTID 的行为。

## 验证

阶段 17 的 RV64 和 LA64 双核内核对新版 process_fork_abi 首项 NEWNS 均返回 -22 而非 -95。即使 init 正常关机，运行器也正确报错。修复后同时检查错误码、越界栈、坏 TID 地址和 wait4(-1, __WALL | WNOHANG) 返回 ECHILD，状态字不变。

WSL 的 ~/oscomp-work/process-stage18/ 留存两份 control 日志和修复后结果。双架构 SMP=1 LOCKDEP=1：[阶段 15](PROCESS_CREDENTIALS_STAGE15.md) 的 50 组 QEMU 与 9 个宿主用例全部通过。另过双架构 affinity、smp_scale 各 2/4/8 核，以及 RV64 musl 和 glibc 动态 pthread 测试。
