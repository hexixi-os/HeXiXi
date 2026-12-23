# 进程子系统改造阶段 7A：每任务的 FsContext

基线 [`c3fa8431`](PROCESS_EXEC_STAGE6C.md)，分支 `feat/process-lifecycle`。

## 实现与边界

- `cwd`、`root`、`umask` 不再属于 PCB。每个任务持一份 `Arc<FsContext>` 绑定，创建时从**调用任务**继承：`CLONE_FS` 共享对象，否则一次加锁复制三个字段。同组 Linux 线程可以不传 `CLONE_FS`；不同线程组可以只共享 FS，不共享 Mm 或 Files。教学 `thread_create` 仍沿用共享目录和 umask 的行为。
- `clone` / `clone3` 共用继承路径。新支持的 legacy `CLONE_FS` 按调用方指定的退出信号分类，零信号不会被改成 SIGCHLD；旧的 CoW 兼容分支不改。`chdir` / `fchdir` / `chroot`、`getcwd`、相对路径、创建权限及启动目录均从相应任务取绑定。
- `exec` 不解绑 FS，也不重置其中的目录或 umask；成功换镜像后仍可由原共享方观察到修改。这里没有新增 `unshare(CLONE_FS)`、挂载命名空间或 Linux `exec` 的共享 FS 特权限制。线程退出摘除自己的引用，不改变其他持有者的状态。
- `/proc/<pid>/cwd` 以组长为视图；`/proc/<pid>/task/<tid>/cwd` 和 `/proc/thread-self/cwd` 按实际线程查询。卸载对所有存活任务的 cwd/root 做忙检查，而不是每组只查一份。检查先从组和任务锁取引用，释放绑定锁后才进 `FsContext`（lockdep L4）读快照；VFS 遍历及替换下来的 dentry 析构不持 `FsContext` 锁。该检查不是新的挂载并发事务，不改变查询后发生的 VFS 竞态保证。

## 验证

WSL Ubuntu / QEMU 10.2.1；RV64 仓库固定 nightly，LA64 Rust 1.98.1；内核均用 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| 进程 ABI，RV64 和 LA64 各 1/2/4/8 核 | 8/8。新增六个必需标记：普通 fork 隔离；legacy clone 跨组共享（含零退出信号）；clone3 跨组共享；不共享 FS 的线程及其 fork、/proc 与挂载引用回收；教学线程共享；跨组共享保持到 exec 之后。覆盖 `getcwd`、`chdir`、`chroot`、`fchdir`、创建文件 mode。 |
| 负对照 | RV64 单核用 6C 内核运行新版进程 ABI：普通 fork 隔离通过，跨组 `CLONE_FS` 失败。脚本判失败，即使 QEMU 正常关机。 |
| 复跑及 VFS | 进程专项 RV64 双核 8/8、LA64 八核 8/8；VFS ABI 双架构各 1/2/4/8 核共 8/8。 |
| 其他回归 | ELF 入口双架构各 1/2 核，Pipe wait 双架构双核，网络 ABI（RV64 双核、LA64 单核），RV64 单核 CoW、mmap/VMA、ELF demand 均通过；`test_exec_files_host.sh` 4/4。 |
| 官方原盘 `basic` | RV64 1/2 核下 musl 和 glibc 各 102/102（`--legacy-image --strict`）；未运行 LA64 原盘。 |

QEMU / 官方矩阵共 45/45（不含负对照和宿主测试）。日志见 WSL `~/oscomp-work/process-stage7a/`。

下一批拆 `Sighand`：先把处置表与线程组、线程的待决状态分离；跨组共享处置后，exec 只从调用者的处置表取快照并私有重置。`Family`、统一 wait 事件与 rusage 仍未实现。
