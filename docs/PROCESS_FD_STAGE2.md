# 进程子系统改造阶段 2：按任务绑定文件表

基线 [`d3c5e180`](PROCESS_FD_STAGE1.md)，分支 `feat/process-lifecycle`。本阶段验收 `Files` 的归属、共享、解绑和 POSIX 记录锁，不改变地址空间的共享模型。

## 实现和边界

- 每个任务持有可替换的文件表绑定。普通 fork 复制已安装的槽；受支持的 Linux `clone` / `clone3` 路径按 `CLONE_FILES` 选择共享或复制；教学线程继续共享。复制槽位不复制 `OpenFile`，保留文件偏移及状态标志的共享；`RLIMIT_NOFILE` 仍由调用方线程组提供。
- `close_range(UNSHARE)` 在私有快照上的区间操作成功后才换绑；共享表上的 exec 只摘除新表的 CLOEXEC 项。只退出一个共享者不会清空旧表；最后一个绑定退役时清理槽和记录锁。临时查表引用、fd 预留、未提交的私有快照不算作任务绑定。
- POSIX 记录锁按 `FilesId` 判定所有者，`F_GETLK` 仍返回持锁时记录的 ABI PID。阻塞路径在冲突谓词锁内登记等待者，在锁外挂起；各等待任务独立记录，死锁图按文件表连接。关闭或替换 fd 先摘槽，再在表锁外回调。
- `/proc/self/fd` 取组长的表，`/proc/thread-self/fd` 取当前任务的表。组长退出后不会把 `/proc/self/fd/<n>` 偷换成存活线程的视图，后者仍可通过自己的线程入口访问。组内信号和挂载检查遍历各个不同的绑定表。
- RV64 双核复测定位到 `clear_child_tid` 的缺页/COW 路径：通用用户写回使用尝试获取 PCB 锁的策略，会把临时竞争当成写回失败。退出专用路径在不持 PCB 锁的调用环境中允许正常等待锁和解析缺页，随后持锁验证并写回，再沿用既有 futex 唤醒；不改变其他 syscall 的写回策略。

独立线程组的 `CLONE_VM`、真 vfork、非组长/多线程 fork 和 exec、身份及 wait 事件的重构不在本阶段；`CLONE_VFORK | CLONE_FILES` 不走旧替代路径，返回 `EOPNOTSUPP`。OFD、flock 和与打开描述关联的数据仍沿用原有的引用计数式最终关闭判断。没有做分配故障注入、泄漏量化或性能对照。

## 验证记录

WSL Ubuntu，QEMU 10.2.1；RV64 为仓库固定 nightly，LA64 为 Rust 1.98.1。改动版两架构均用 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 观察结果 |
|---|---|
| 同一份新增 `UNSHARE` 用例，阶段 1 内核 RV64 4 核 | 按预期失败：多线程 `UNSHARE \| CLOEXEC` 返回 `-95`。|
| RV64 双核、缺页写回修复前 | 同一诊断 ELF 在未预触页组 28 次中重现 4 次：子线程已完成 fd 操作，`tgkill(0)` 确认已退出，TID 字仍非零；预触页对照 28 次均通过。|
| 最终 VFS ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 配置通过；覆盖同组和跨组共享/解绑、共享表 exec、记录锁交接、组长先退出，以及共享/私有 Linux 线程。|
| 最终 RV64 双核连续重跑 | 32/32 通过；私有线程用例未预先触碰 clear-child-tid 字。|
| Pipe wait、网络 ABI、fork COW | Pipe wait：双架构双核；网络 ABI：RV64 双核、LA64 单核；fork COW：RV64 单核。均通过。未运行官方 iperf。|
| 2025 原盘 `basic`，`--legacy-image --strict` | RV64 单核和双核，musl / glibc 各 102/102；本阶段没有复跑 LA64 官方原盘。|

原始构建、串口、诊断和判分日志位于本机 WSL 的 `~/oscomp-work/fd-stage2/`。按[阶段 1 的 VFS 复跑命令](PROCESS_FD_STAGE1.md#验证记录)构建当前分支、将日志目录替换为 `fd-stage2` 即可复测。运行器要求各 ABI 子项都输出成功标记，正常关机本身不计通过。
