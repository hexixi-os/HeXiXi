# 进程子系统改造阶段 11：统一 clone 创建参数和退出信号

基线 [`2d12e633`](PROCESS_REAP_STAGE10.md)，分支 `feat/process-lifecycle`。接续设计 §4，移除旧 CoW `clone` 入口强制把退出信号改成 `SIGCHLD` 的兼容分支。

- `clone(220)` 解码 flags 低字节的退出信号和直接提供的栈指针；`clone3(435)` 解码独立的 `exit_signal` 和栈基址/长度。两者经过同一套信号范围、`CLONE_THREAD` 和 `CLONE_SIGHAND` 组合检查，再把 `SpawnSpec` 交给同一个创建引擎。不改变原有资源共享、TID 写回和入队顺序，也不扩张支持的 flags 集合。
- 教学用户库的 `fork()` 现在显式传入 `SIGCHLD`，不指定共享标志，继续走普通 CoW 创建及标准等待。**升级内核时需重编译旧教学二进制**：若旧程序直接发 `clone(0)` 并依赖它等价于 `fork()`，新内核不会发送 `SIGCHLD`，默认 `wait4` 也不会选中这个子进程。
- 对独立线程组，零信号不投递通知；非零信号按参数投递。仅 `SIGCHLD` 子进程默认可等待，非 `SIGCHLD`（含零）走 `__WCLONE` 或 `__WALL`，也不会被父组的 `SIGCHLD` 自动回收策略误摘除。本阶段只统一创建时的设置；不改后续 exec 或过继的逻辑。

## 验证

WSL Ubuntu；双架构内核以 `SMP=1 LOCKDEP=1` 构建，日志位于 `~/oscomp-work/process-stage11/`。

| 检查 | 结果 |
|---|---|
| `test_process_fork.sh` | RV64 / LA64 各 1、2、4、8 核，且各在 2、8 核复跑三次，20/20。专项核对 `fork()`、原始 `clone`、`clone3` 在私有及共享文件表下的信号（0、SIGUSR1、SIGCHLD、64）、一次性投递和 siginfo、两套 wait ABI 对应的子选择、超范围信号和带退出信号的 `CLONE_THREAD` 被拒绝、`SIG_IGN` 不误回收非 SIGCHLD 子。 |
| 负对照 | 阶段 10 内核跑同一新版专项，双架构八核均将原始 `clone(0)` 误分为普通子进程，`wait4(WNOHANG)` 返回 0 而不是 `ECHILD`；脚本判失败。 |
| 其他 QEMU 回归 | init 过继双架构各 1/2/4/8 核 8/8、VFS 双架构各 1/2/4/8 核 8/8、ELF 入口双架构各 1/2 核 4/4、pipe wait 双架构双核 2/2、RV64 单核 basic ABI 和 CoW 各 1/1。 |
| RV64 官方原盘 basic | 单核与双核，musl/glibc 各 102/102，使用 `--legacy-image --strict`。未运行 LA64 原盘。 |
| 宿主测试 | wait events 5/5、exec files 4/4。 |

共通过 46/46 个 QEMU／官方用例组和 9/9 个宿主用例；不包含两个预期失败的负对照。
