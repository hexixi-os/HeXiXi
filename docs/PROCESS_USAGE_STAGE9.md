# 进程子系统改造阶段 9：CPU 用量、退出快照与子统计

基线 [`48868e5d`](PROCESS_WAIT_STAGE8.md)，分支 `feat/process-lifecycle`。接续进程模块设计 §6 的统计部分。

## 记账与消费边界

- 调度切入时从内核态记账，用户陷入时从用户态切回内核态，最终返回用户前再切回用户态。让出 CPU、实际 park 或退出时结算当前段；就绪、阻塞和 idle 间隔不计入任务。任务迁移后从新 hart 的切入点另起一区间。以架构计数器的 tick 累计，输出时才换算，避免每次陷入时舍入丢失。边界在 Rust 陷入/返回附近，少量架构跳板开销归入相邻区间；这不是主机的 vCPU steal-time 统计。
- 计数由 TCB 锁保护，组快照按 PCB → TCB 顺序读取存活成员，并加上已退出线程的汇总。标记线程退出与合入汇总在同一临界区完成，避免线程槽位移除、教学 join 或多线程 exec 时漏算或双算。exec 保留已有组/线程用量，fork 新组从零开始；跨 CPU 的活动线程读数是逐线程采样，不是冻结所有核后取得的同一时刻快照。
- 子组退出时冻结本组 CPU 时间与它已成功回收的子用量。停/续也带发布时的用量快照，但不进入父组已回收统计。`wait4` 第四参数和原始 `waitid` 第五参数都读取同一个事件快照；只有成功消费退出时才把它并入父组。`WNOWAIT`、`WNOHANG` 无事件、写回失败和停/续消费都不增加该总量。`wait4` 的 status 与 rusage 一起验证，避免第二个地址失效时只写第一个。`wait4(WNOHANG)` 无事件不触碰两个输出；`waitid(WNOHANG)` 写空记录。
- `getrusage` 提供当前线程、当前线程组或已回收子进程的用户态／内核态时间，`times` 从同一计数输出 100 Hz 的进程和子统计。`ru_maxrss`、其余 RSS 字段、缺页与交换、块 I/O、IPC、信号、主动/被动切换计数仍未采集，ABI 字段保留零占位，不代表完整的资源用量支持。本阶段不改 `clock_gettime` 的 CPU 时钟、CPU 限额和 interval timer 的计时策略，也不实现 `SA_NOCLDWAIT` 或显式忽略 `SIGCHLD` 的自动回收。

## 验证

WSL Ubuntu，RV64 / LA64 均以 `SMP=1 LOCKDEP=1` 构建，构建及串口证据在 `~/oscomp-work/process-stage9/`。

| 检查 | 结果 |
|---|---|
| `test_process_fork.sh` | RV64/LA64 各 1/2/4/8 核，另各 2/8 核复跑三次，20/20。覆盖忙任务有用户/内核时间、休眠不计 CPU、活跃与已退出线程均被计入、exec 保留统计、向父代传递已回收后代用量、双 ABI 快照一致、失败/重复观察不收费、停/续不计入已回收总量，以及 `times` 交叉核对。 |
| 负对照 | 用阶段 8 内核在双架构八核跑新版专项，均在忙循环后仍读到 `user=0/system=0`，脚本判失败。 |
| VFS、pipe wait、ELF 入口和 CoW | VFS 双架构各 1/2/4/8 核，8/8；pipe wait 双架构双核，2/2；ELF 入口双架构各 1/2 核，4/4；RV64 单核 CoW，1/1。 |
| 调度验证 | RV64 `test_sched_affinity.sh` 和 `test_smp_scale.sh` 各 2/4/8 核，6/6；使用本地 musl 交叉编译器，SMP scale 另加 `-fno-pie -no-pie` 解决测试程序的链接限制。仅作功能回归，不据此下性能结论。 |
| 官方原盘 `basic` | RV64 单核和双核，musl/glibc 各 102/102（`--legacy-image --strict`）；未跑 LA64 原盘。 |
| 宿主测试 | `test_wait_events_host.sh` 5/5：用确定 tick 验证各阶段、跨切换排除 off-CPU 时间、转换精度和退出快照；`test_exec_files_host.sh` 4/4。 |

最终 QEMU／官方矩阵 43/43，宿主 9/9，均不含负对照。LA64 初轮有旧 exec 测试在共享 Mm 期间从冷页写一字节管道报告返回 `EFAULT`，另有一次回滚成功标记缺失。测试改为启动共享者前访问该报告字节，且由确认两条 exec 路径成功的父方输出回滚标记；不放宽 exec 或退出断言，也不宣称修好了通用的按需用户复制路径。
