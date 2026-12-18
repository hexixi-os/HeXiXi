# 进程子系统改造阶段 4：独立的 `Mm` 与跨线程组 `CLONE_VM`

基线 [`33afaaf5`](PROCESS_FORK_STAGE3.md)，分支 `feat/process-lifecycle`。

## 实现与边界

- `Mm` 持有页表、VMA、TLB 活跃核集合、堆与 mmap 游标、SysV SHM 附件。运行任务通过自己的 trap lease 持有实际 `Mm`；PCB 的引用只用于组视图，退出时不会主动拆掉另一个线程组仍在使用的地址空间。
- 独立线程组可通过 `clone` / `clone3` + `CLONE_VM` 共享地址空间，必须提供用户栈。子任务有独立的 TID/TGID、内核栈与 trap 槽；用户提供的栈不随 trap 槽释放。旧 `clone` 的新共享路径使用调用者指定的退出信号；旧 CoW 路径的兼容约定不变。普通 fork 仍走 CoW。
- 退出先离开当前 CPU 的地址空间使用集合，再在原 `Mm` 上退还 trap lease。exec 切换运行任务和组视图的绑定，原 `Mm` 在最后一个引用释放后才退役；内核栈仍由 `PostSwitch` 确认离核后回收。私有 futex 仍按页表根与虚拟地址匹配，而不是 TGID。
- 缺页、用户态 TID 写回、VMA 与 SHM 操作改用任务的 `Mm`。CoW fork 临时增加的 SHM 附件计数随发布确认或失败回滚；共享 `Mm` 不重复计数。文件页失效和可写 VMA 检查按 `Mm` 去重。
- 本阶段不引入真正的 vfork 等待，不扩大 `CLONE_FS` / `CLONE_SIGHAND` 支持；exec 仍局限于单线程组长。也未完成统一 wait 事件、系统性故障注入或性能对照。

## 验证

WSL Ubuntu / QEMU 10.2.1；RV64 采用仓库固定 nightly，LA64 采用 Rust 1.98.1。双架构均以 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| 阶段 3 内核 + 新版 fork ABI，RV64 四核 | 旧 fork 用例通过，新增共享 clone3 请求返回 `EINVAL` 而不是预期的 `EFAULT`，运行器按预期判失败；正常关机未被当成通过。 |
| fork ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过。覆盖独立 TGID/用户栈、共享匿名内存与 `brk`、跨组私有 futex、SysV SHM 附件不重复计数、普通退出和成功 exec 后旧 `Mm` 仍可用；64 次无效 `PARENT_SETTID` 回滚后指定 PID 可重用，失败子进程不可等待。 |
| RV64 双核 fork ABI 复跑 | 24/24 通过。 |
| VFS ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过。 |
| Pipe wait、网络 ABI、fork COW、mmap/VMA | 双架构双核 Pipe wait，RV64 双核与 LA64 单核网络 ABI，RV64 单核 fork COW 和 mmap/VMA 均通过。 |
| 2025 官方原盘 `basic` | RV64 单核、双核，`--legacy-image --strict` 下 musl/glibc 均 102/102；未运行 LA64 原盘。 |

原始日志在 WSL `~/oscomp-work/process-stage4/`。运行专项示例：

```bash
log="$HOME/oscomp-work/process-stage4"
mkdir -p "$log"
make all SMP=1 LOCKDEP=1 KERNEL_OUT="$log/kernel-rv"
make kernel-la SMP=1 LOCKDEP=1 LA_KERNEL_OUT="$log/kernel-la"
for cores in 1 2 4 8; do
    KERNEL="$log/kernel-rv" QEMU_SMP="$cores" \
        bash tools/oscomp/test_process_fork.sh riscv64 "$log/process_fork-rv-$cores.log"
    KERNEL="$log/kernel-la" QEMU_SMP="$cores" \
        bash tools/oscomp/test_process_fork.sh loongarch64 "$log/process_fork-la-$cores.log"
done
```
