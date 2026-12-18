# 进程子系统改造验收

> 本文保留重构完成时的结果。后续改动及与两个基线的复测见[进程性能优化与复测](PROCESS_OPTIMIZATION.md)。

分支 `feat/process-lifecycle`，对照内核 `a0538aad`，最终内核 `3b47ba88`，验收工具 `03901f1b`。对应《HeXiXi 进程模块改进方案》§1–8。下列结论以最终复跑为准，早期阶段文档中的待办描述的是当时的版本。

**结论**：设计范围内的功能矩阵通过，官方双库 basic 8 组满分、iperf 10 组六项齐全。不能据此声称全面提速：单核 RV64 创建和双架构锁交接仍有开销。**旧教学用户程序需要重编**：`fork()` 显式请求 SIGCHLD；直接调用 `clone(0)` 的子进程不再属于普通等待类别。

## 实现与设计取舍

| 方案 | 最终落点与可观察结果 |
|---|---|
| §1–2 组、任务与身份 | PCB 表示线程组，TCB 的对象身份不随外部 TID 交接改变。任务持有实际 Mm 的 lease、可换绑的文件表、FsContext 和[不可变凭据](PROCESS_CREDENTIALS_STAGE15.md)。[信号处置](PROCESS_SIGHAND_STAGE7B.md)同组强制共享，因此由组持有唯一绑定，组间可共享同一表。掩码和线程待决状态留在任务。 |
| §3 fd | [预留代次与成对安装](PROCESS_FD_STAGE1.md)区分预留及已打开，失败回滚；验证并发 open、满表 O_TRUNC、EBUSY、偏移和 CLOEXEC。[绑定](PROCESS_FD_STAGE2.md)区分任务与工作引用，UNSHARE、exec、退出不误伤其他共享者。POSIX 锁按 FilesId 清理，OFD/flock 在[打开描述最终释放](PROCESS_CLOSE_STAGE13.md)时清理；[dup3 负对照](PROCESS_FD_STAGE17.md)覆盖同号、非法标志、无效源。 |
| §4 创建 | [调用者现场](PROCESS_FORK_STAGE3.md)、[独立组共享 Mm](PROCESS_MM_STAGE4.md)、CLONE_FILES、[CLONE_FS](PROCESS_FS_STAGE7A.md)、CLONE_SIGHAND 与线程组选择分离。两个 ABI 共用 SpawnSpec；[退出信号](PROCESS_CLONE_STAGE11.md)与[参数错误](PROCESS_SPAWN_STAGE18.md)均有对照。父 TID 写回先于入队，子 TID 在首次返回用户前写入。vfork 先登记[完成令牌](PROCESS_VFORK_STAGE5.md)，失败 exec 不唤醒父线程。 |
| §5 exec / exit | [镜像准备与 TGID 交接](PROCESS_EXEC_STAGE6A.md)、[兄弟离核确认](PROCESS_EXEC_STAGE6B.md)、[最终文件表提交](PROCESS_EXEC_STAGE6C.md)、[重设退出信号及唤醒](PROCESS_EXEC_STAGE12.md)。Linux 组长 exit 可以先于其他线程；教学兼容由 legacy_thread_exit 隔离。robust futex、clear_child_tid 及任务绑定逐线程清理，最后成员发布组终态。 |
| §6 亲属、等待与统计 | [wait4/waitid](PROCESS_WAIT_STAGE8.md)按子对象、创建者和事件序号选择与认领，写回失败可重试，WNOWAIT 不消费；[自动回收和过继](PROCESS_REAP_STAGE10.md)覆盖活子、僵尸、SIG_IGN 和 SA_NOCLDWAIT。[CPU 时间](PROCESS_USAGE_STAGE9.md)只在成功消费退出时计入父组。 |
| §7–8 并发与观测 | manager 的 PID 表按对象身份退役，TID 查找在组成员中核对；family 模块在 PCB 锁下维护双向关系，非独立的第二套全局索引。退出发布按父→子复核，过继按 init→原父→子，用户写回及唤醒不持亲属锁。/proc/self/fd 取组长视图，组长退出不转向其他线程；thread-self 仍可用。另见[故障注入](PROCESS_PROBE_STAGE14.md)、[标量浮点现场](PROCESS_FP_STAGE16.md)。 |

## 最终回归

WSL Ubuntu，QEMU 10.2.1，RV64 用仓库固定 nightly-2022-08-05，LA64 用 Rust 1.98.1。下表内核均为 `SMP=1 LOCKDEP=1`；仅故障注入另开 `PROCESS_PROBE=1`。各行按用例或启动次数计，不把重复启动当作独立功能。

| 测试 | 架构与核数 | 通过 |
|---|---|---:|
| process_fork | 双架构 1/2/4/8，各在 1/2/8 另跑三次 | 26/26 |
| init 过继、VFS | 双架构 1/2/4/8，各 8 组 | 16/16 |
| pipe wait、ELF 入口、basic ABI、fork CoW | 双架构 2 核 pipe、1/2 核 ELF；后两项仅 RV64 单核 | 8/8 |
| affinity、smp_scale | 双架构 2/4/8，各 6 组 | 12/12 |
| 动态 pthread | RV64 单核，musl 和 glibc 各出成功标记，另核对动态 BusyBox | 1/1 |
| 故障注入 | 双架构 1/2/4/8，每次启动 32 轮，核对 PID、内核栈、trap、fd、注册项与子关系计数回落 | 8/8 |
| 宿主 | wait events 5、exec files 4、hx-arch 5、官方矩阵运行器 10 | 24/24 |

负对照不计入通过数。如阶段 17 双架构对新版 NEWNS 检查都返回 -22 而非 -95，虽正常关机仍判失败。双架构调度测试使用非 PIE 标量 musl 工具链；LA64 避免 libgcc popcount 中的 LSX，RV64 动态 glibc 程序用 rv64gc/lp64d。没有把 LA64 动态 pthread、向量寄存器或全堆泄漏检查列为通过项目。

## 官方原盘

[逐组 CSV](process-results/official.csv) 记录内核与镜像 SHA-256、核数、库、尝试次序、basic 分数和六个 iperf 结果。内核版本指传入的内核，不是启动运行器时的工作树。镜像来自 [pre-20250615](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615)，basic 判分 checkout 为 `9ac474b8`。每组单独启动，1 GiB，120 秒，legacy-image。重新解析了三批串口记录，逐项与矩阵核对；complete 只代表执行完成，不表示得满分。

| 内核 | basic：双架构 1/2 核 × musl/glibc | iperf：同配置另加 LA64 4 核双库 |
|---|---|---|
| 基线 a0538aad | 首轮 7 组 102/102，RV64 双核 musl 101/102（test_exit 输出 exit ERR.）；同镜像双核复跑两库均 102/102 | 60/60 |
| 中间版 3c818aa5 | 8 组均 102/102 | 60/60 |
| 最终 3b47ba88 | 8 组均 102/102 | 60/60 |

严格模式要求 basic 满分；iperf 必须恰有 BASIC、PARALLEL、REVERSE 的 TCP/UDP 六个唯一成功结果，缺失、重复、失败或用其他套件补项均不通过。未将历史 LA64 网络波动或基线单次 test_exit 失分归因于本次改动。

## 性能对照

三批独立对照，每批每架构 7 对，交替先后顺序，串行启动 QEMU 单核，`SMP=1 LOCKDEP=0`，关闭探针。每对使用相同只读 ext4 和同一份测试 init。RV64 256 MiB、LA64 1 GiB，均不跨架构比较绝对值。每项预热 4 次；JSON 的 elapsed_ns 是整批耗时，除以 counts 后统计。表内为**微秒/次，中位数 / MAD**（绝对偏差中位数）；变化为最终与基线的中位数之比减一，正数表示变慢。

| 架构 | 操作（每批次数） | 基线 | 最终 | 变化 |
|---|---|---:|---:|---:|
| RV64 | fork_exit (128) | 627.07 / 10.53 | 679.31 / 24.70 | +8.33% |
| RV64 | fork_exec (64) | 1730.13 / 37.22 | 1863.10 / 110.77 | +7.69% |
| RV64 | open_close (2048) | 85.29 / 5.61 | 90.67 / 3.85 | +6.31% |
| RV64 | dup3_replace (8192) | 23.12 / 0.81 | 21.20 / 0.41 | -8.29% |
| RV64 | flock_handoff (256) | 713.88 / 26.45 | 762.04 / 21.88 | +6.75% |
| LA64 | fork_exit (128) | 582.44 / 10.79 | 482.25 / 13.28 | -17.20% |
| LA64 | fork_exec (64) | 1340.64 / 32.36 | 1286.36 / 29.46 | -4.05% |
| LA64 | open_close (2048) | 47.42 / 1.01 | 47.96 / 0.96 | +1.16% |
| LA64 | dup3_replace (8192) | 12.20 / 0.37 | 10.55 / 0.27 | -13.50% |
| LA64 | flock_handoff (256) | 481.62 / 12.89 | 538.69 / 16.13 | +11.85% |

- [首轮 RV](process-results/stage16-rv.json) / [LA](process-results/stage16-la.json) 比较基线和阶段 16，open/close 分别增加 20.49% 和 10.14%，dup3 增加 16.37% 和 10.95%。阶段 17 合并陷入时的重复访问，普通关闭避开多余进程引用，记录锁表为空时跳过元数据查询。
- [最终 RV](process-results/final-rv.json) / [LA](process-results/final-la.json) 即上表。另在[直接对照 RV](process-results/direct-rv.json) / [LA](process-results/direct-la.json) 中把阶段 16 和最终内核交替运行，dup3 耗时分别减少 23.58% 和 23.99%，open/close 减少 10.83% 和 4.21%。后者在 LA64 的差值小于最终样本 MAD，不据此断言稳定提速。
- RV64 两项创建耗时增加超过基线 MAD。fork 测试包括父方等待和消费，新路径多了对象绑定、退出用量快照和等待认领，RV64 还增加了每次陷入与恢复的完整标量浮点现场。fork+exec 还包含镜像准备和身份提交，最终样本离散度较高。open/close 的新增预留、绑定和打开描述生命周期仍有成本，但最终两架构变化都小于各自基线 MAD。
- flock 交接的回退超过基线 MAD。两个进程分别打开同一 inode，先确认非阻塞请求返回 EAGAIN，再进行阻塞请求、解锁和两条管道同步。新实现记录锁所属 inode，在冲突锁内登记等待者；同时计入管道、调度和陷入记账，不是纯锁延迟，也不保证每次都实际 park。以上是代码路径差异，不是单因素归因或显著性检验。

## 复跑

仓库根目录执行。先在基线源码目录及目标源码目录各构建一次，分别将 `prefix` 设为绝对路径的 base、final 前缀；内核与镜像文件名对应下列命令。正式版不要开启 PROCESS_PROBE。

```bash
make all SMP=1 LOCKDEP=0 KERNEL_OUT="$prefix-rv"
make kernel-la SMP=1 LOCKDEP=0 LA_KERNEL_OUT="$prefix-la"
```

以下从目标源码执行核心复跑（各核一次），`d` 是已放置 base-rv/la、final-rv/la 和 sdcard-rv/la.img 的目录。官方判分默认使用 ~/testsuits。性能输出目录必须不存在。

```bash
set -e
python3 -B tools/oscomp/tests/test_official_matrix.py
bash tools/oscomp/test_wait_events_host.sh
bash tools/oscomp/test_exec_files_host.sh
cargo test --locked -p hx-arch --target x86_64-unknown-linux-gnu
for a in riscv64 loongarch64; do
  k=rv; if [ "$a" = loongarch64 ]; then k=la; fi
  for n in 1 2 4 8; do
    QEMU_SMP=$n bash tools/oscomp/test_process_fork.sh "$a" "$d/fork-$k-$n.log"
    QEMU_SMP=$n REAP_INIT_ONLY=1 bash tools/oscomp/test_process_fork.sh "$a" "$d/reap-$k-$n.log"
    SMP=1 LOCKDEP=1 QEMU_SMP=$n bash tools/oscomp/test_vfs_abi.sh "$a" "$d/vfs-$k-$n.log"
    QEMU_SMP=$n bash tools/oscomp/test_process_probe.sh "$a" "$d/probe-$k-$n.log"
  done
  for n in 1 2 4; do
    groups=(basic iperf)
    if [ "$n" = 4 ]; then
      [ "$k" = la ] || continue
      groups=(iperf)
    fi
    python3 -B tools/oscomp/run_official_matrix.py "$d/sdcard-$k.img" "$d/official-$k-$n" \
      "${groups[@]}" --arch "$a" --kernel "$d/final-$k" --smp "$n" --legacy-image --strict --timeout 120
  done
  python3 -B tools/oscomp/bench_process.py "$a" "$d/base-$k" "$d/final-$k" "$d/bench-$k"
done
```

本机 WSL 证据：`~/oscomp-work/process-stage18/`（含 probe/、两组 control）、`~/oscomp-work/process-accept/`（官方矩阵、串口、测试镜像与性能记录）。补充回归使用 `RV64_CC`、`LA64_CC` 指向标量非 PIE 包装器，运行 `SMP_SCALE_RUNS=1 bash tools/oscomp/test_smp_scale.sh all`；动态测试使用 `bash tools/oscomp/test_pthread_abi.sh <fixture-root> <log>`。

**边界**：rusage 采集用户态和内核态时间，RSS、缺页、I/O、IPC、信号和上下文切换等未采集字段为零占位。故障注入只覆盖指定路径。未扩展 PID namespace、pidfd、ptrace、cgroup、容器或调度策略。本次未跑完整 24 组竞赛套件。
