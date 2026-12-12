# 测试状态

以下记录双架构官方原盘复测与专项回归结果。原盘复测均使用 `--legacy-image`。

## 1. 官方 2025 初赛原盘

### `basic` 组

| 平台与模式 | `basic-musl` | `basic-glibc` | 备注 |
|---|---:|---:|---|
| RISC-V64 单核 | **102/102** | **102/102** | 正常退出，`--strict` 通过 |
| RISC-V64 双核（`SMP=1`，5 次） | **102/102** | **102/102** | 正常退出，连续 5 次 `--strict` 通过 |
| LoongArch64 单核 | **102/102** | **102/102** | 正常退出，`--strict` 通过 |

### 完整 24 项矩阵基线（QEMU 8.2.2，单核 1 GiB，每组 120 s，0 次内核 panic）

复跑命令见 [对接官方评测](oscomp-evaluation.md#3-完整-24-项评测矩阵)。

| 架构 | 完成 | 脚本异常 | 超时 | 提前截断 | 备注 |
|---|---:|---:|---:|---:|---|
| RISC-V64 | **21** | 0 | 2 | 1 | `basic` 双库 102/102、`lua` 双库 9/9、`busybox` 双库 52/55、`iperf` 双库 6/6。`lmbench` 双库超时，`ltp-glibc` 清单被提前截断 |
| LoongArch64 | **21** | 0 | 3 | 0 | 双库 `ltp` 跑到清单末尾。超时组为双库 `lmbench` 与触发 QEMU 8.2.2 TCG `ll.w` 缺陷的 `libcbench-musl` |

### PR23 和 PR24 原盘验收复测

使用 macOS 原生 QEMU 11.1.3，以单核、QEMU 内存配置 1 GiB 和 `--legacy-image --timeout 120 --strict` 复测 `basic busybox libcbench lmbench iperf`。每个架构的 musl 和 glibc 共 10 组均正常退出，0 次内核 panic。`basic` 四组均为 **102/102**，`busybox` 四组均为 **52/55**，`iperf` 四组均为 **6/6**。

| 平台 | `lmbench-musl` | `lmbench-glibc` |
|---|---:|---:|
| RISC-V64 | 64.94 s | 55.07 s |
| LoongArch64 | 58.62 s | 53.61 s |

LoongArch64 `libcbench-musl` 在 QEMU 11.1.3 下耗时 **1.43 s**，同一份未改动的基线内核在 QEMU 8.2.2 下仍复现卡在 `b_malloc_thread_stress`。两版 QEMU 的 LoongArch `ll.w` 翻译在保存链接地址与写回目标寄存器的顺序上存在差异。[QEMU 8.2.2 源码](https://github.com/qemu/qemu/blob/v8.2.2/target/loongarch/insn_trans/trans_atomic.c.inc#L5-L15) · [QEMU 11.1.3 源码](https://github.com/qemu/qemu/blob/v11.1.3/target/loongarch/tcg/insn_trans/trans_atomic.c.inc#L25-L28)

旧版原盘的 `hello` 引用了镜像构建机的路径。启动器识别该占位文件，在内存 Overlay 中提供可直接执行的 `hello` 和可用的 `/bin/sh`、`cp`，随后运行原盘脚本的全部 24 条 `lmbench_all` 命令。启动器复用一次 `lmbench` 自动校准的结果，校准回退到 1 s 时改用 5 ms 功能回归采样并记录在串口日志中。本次四组均使用了 5 ms，耗时用于功能验收。

网络 ABI 和 VirtIO TCP 回显在 RISC-V64 单核及双核、LoongArch64 单核共六组均通过。

### PR21 Pipe WaitQueue 原盘复测

RISC-V64 和 LoongArch64 均以单核、1 GiB 和每组 120 s 运行原盘。两架构的 `basic-musl` 与 `basic-glibc` 在改动版中均为 **102/102**。

### PR25 LTP 定向攻克与原盘复测

以 `379ec5bf` 为基线。两架构均以单核、1 GiB、QEMU 8.2.2 和 `--legacy-image --timeout 120 --strict` 运行 2025 初赛原盘：

1. **内核批量修复聚类**：
   - 定位与向量 I/O、零拷贝传输：`pread64`/`pwrite64`/`preadv`/`pwritev`/`preadv2`/`pwritev2`、`readv`/`writev` 边界校验、`sendfile`（含显式偏移指针读写校验）、`fallocate`（预分配、`KEEP_SIZE` 与 `PUNCH_HOLE`）、`lseek` 负偏移 `EINVAL` 与管道/套接字 `ESPIPE`。
   - 内存管理与资源上限：`mremap`（原地扩缩、`MREMAP_MAYMOVE`、`MREMAP_FIXED`、0 长度共享映射）、`madvise` 映射空洞/参数校验、`getrlimit`/`setrlimit`/`prlimit64` 及 `RLIMIT_CPU` 软硬时限信号（`SIGXCPU`/`SIGKILL`）。
   - 信号、间隔定时器与健壮锁：`rt_sigpending`、`rt_sigsuspend`、`getitimer`/`setitimer`（含旧值写回与周期重装）、`set_robust_list`/`get_robust_list` 及线程退出 `FUTEX_OWNER_DIED` 唤醒、`IDLE_PID` 默认信号保护。
   - 进程凭证、DAC 权限与虚拟文件系统：完整 UID/GID/附属组与 `capget`/`personality` 系统调用、`faccessat`/`openat`/`chmod`/`fchmod`/`fchmodat`/`fchmodat2`/`chown`/`fchown`/`fchownat`/`utimensat` 权限及 sticky 目录校验、`O_PATH` 套接字 `EBADF`、`/proc/cmdline`、`/proc/sys/{kernel,fs,vm}` 与 `/proc/<pid>/{maps,mounts,fd,task}`，并将 EXT4 目录缓存上限提升至 512 KiB 以消除 `ltp/testcases/bin` 大目录重复读盘。
2. **原盘 LTP 执行器（`oscomp_runner`）**：补齐 `/etc/{passwd,group,hosts,protocols}`（含 `nobody` 账户）与 `/bin/sh` 环境；针对初赛原盘 `ltp_testcode.sh` 未过滤 `cgroup_fj_proc` 等后台辅助程序导致的永久挂起，流式解析原盘自带 `/$libc/ltp/runtest/syscalls` 清单并附带单测例进程组 `SIGTERM→SIGKILL` 限时回收，同时保留自定义 `ltp_testcode.sh` 子集盘的直接执行兼容。

专项子集对照（按用例退出码 0 计通过，RV64/LA64 双库一致）：

| 子集 | `379ec5bf` 基线 | PR25 | 备注 |
|---|---:|---:|---|
| `pread` / `pwrite` / `preadv` / `pwritev` 及 v2 | 0/30 | **28/30** | 仅 `preadv203`、`preadv203_64` 需块设备 loop 挂载 |
| `getrlimit02`、`setrlimit03` 至 `setrlimit06` | 1/5 | **5/5** | 含 `RLIMIT_CPU` 触发 `SIGXCPU`/`SIGKILL` |
| `rt_sigsuspend01`、`sigpending02`、`sigsuspend01` | 0/3 | **3/3** | — |
| 合计（每组） | 1/38 | **36/38** | |

原盘移除执行器内部 `LTP_GROUP_BUDGET_MS` 截断（改由宿主机统一控制整组超时，客机仅控制单用例超时）并修复 `mremap(MREMAP_FIXED)` 目标页表预分配与回滚后，使用 macOS 原生 QEMU 11.1.3（单核、1 GiB、`--legacy-image --timeout 120 --strict`）复测，**双架构四组 LTP 全部在 120 s 内完整跑到 1,397 项系统调用清单末尾，0 次内核 panic**，`basic` 双架构双库保持 **102/102**：

| 平台 / libc | 状态 / 耗时 | 运行用例数 | 退出码 0（另 `TCONF` 跳过） | 官方判分 `Summary.passed` | `TPASS` 行数 |
|---|---|---:|---:|---:|---:|
| RV64 `ltp-musl` | **complete** / 69.3 s | 1,397 | **488** (+303) | **2,534** | 3,312 |
| RV64 `ltp-glibc` | **complete** / 73.8 s | 1,397 | **495** (+297) | **2,577** | 3,385 |
| LA64 `ltp-musl` | **complete** / 53.3 s | 1,397 | **488** (+303) | **2,528** | 3,308 |
| LA64 `ltp-glibc` | **complete** / 47.6 s | 1,397 | **496** (+297) | **2,584** | 3,395 |

> 注：此前在容器内 QEMU 8.2.2 下，RV64 `ltp-glibc` 曾因 102 s 内部预算提前停在 `futex_waitv02`（1,368/1,397 项）；移除内部截断后，容器 QEMU 8.2.2 因仿真速度较慢会触发 120 s 宿主机超时，原生 QEMU 11.1.3 下四组均可在 48~74 s 内完整跑完。

`make all`、`make all SMP=1` 和 `make kernel-la` 均零告警通过。单核官方 `basic` 双架构双库均为 **102/102**，RV64 双核双库为 98/102（与基线一致），`busybox` 双架构双库保持 **52/55**。`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_page_cache_policy.sh`、`test_smp.sh`、`test_overlay_fs.sh`、`ext4_probe`、`easy-fs` 宿主测试及双架构 VFS、网络、Pipe 等待、ELF 动态/按需加载和 EasyFS 持久化等全套专项回归全部通过。

### PR-26 全量原盘判分复测

以 `bca16c8f`（PR-25）为基线，使用 2025 初赛原盘、QEMU 11.1.3、单核、QEMU 内存参数 1 GiB、`--legacy-image` 和每组 120 s 宿主机上限。每个架构各启动 24 组，每组独立启动 QEMU。基线 RV64 glibc LTP 在并发采样时触发过超时，表中采用同一基线内核随后完成的 76.11 s 复测。测试套件、判分器版本及启动命令见 [对接官方评测](oscomp-evaluation.md#3-完整-24-项评测矩阵)。

#### 24 组矩阵对照

基线双架构各完成 24/24 组。PR-26 双架构各完成 22/24 组，超时均为 UnixBench，双架构全矩阵内核 panic 为 0。下表为基线 → PR-26。带公开判分器的组列得分，`iozone` 为 20 项判分之和并保留两位小数。其余组列用例成功数、有效测项数或耗时。`ltp` 两个数字依次为退出码 0 的用例数和 `Summary.passed` 总和。cyclictest 的压力源状态指 `hackbench` 的启动与退出结果。

| 测试组 | RV64 musl | RV64 glibc | LA64 musl | LA64 glibc |
|---|---:|---:|---:|---:|
| `basic` | 102/102 → 102/102 | 102/102 → 102/102 | 102/102 → 102/102 | 102/102 → 102/102 |
| `busybox` | 52/55 → 54/55 | 52/55 → 54/55 | 52/55 → 54/55 | 52/55 → 54/55 |
| `lua` | 9/9 → 9/9 | 9/9 → 9/9 | 9/9 → 9/9 | 9/9 → 9/9 |
| `libctest` | 106/220 → 217/220 | 85/220 → 179/220 | 0/220 → 217/220 | 85/220 → 179/220 |
| `libcbench` | 27 项 → 27 项 | 27 项 → 27 项 | 27 项 → 27 项 | 27 项 → 27 项 |
| `lmbench` | 65.62 s → 67.49 s | 50.31 s → 50.07 s | 56.98 s → 62.72 s | 57.81 s → 55.65 s |
| `unixbench` | 0/27 项 → 8/27 项（超时） | 0/27 项 → 8/27 项（超时） | 0/27 项 → 8/27 项（超时） | 0/27 项 → 8/27 项（超时） |
| `iozone` | 0.00 → 23.81 | 0.00 → 29.63 | 0.00 → 39.26 | 0.00 → 39.57 |
| `cyclictest` | 4/4，压力源失败 → 4/4，压力源退出 | 4/4，压力源失败 → 4/4，压力源退出 | 0/4，压力源失败 → 0/4，压力源退出 | 0/4，压力源失败 → 4/4，压力源退出 |
| `ltp` | 485 / 2,530 → 699 / 3,605 | 495 / 2,579 → 704 / 3,599 | 487 / 2,527 → 704 / 3,616 | 494 / 2,579 → 707 / 3,731 |
| `iperf` | 6/6 → 5/6 | 6/6 → 6/6 | 5/6 → 5/6 | 6/6 → 6/6 |
| `netperf` | 0/5 → 5/5 | 0/5 → 5/5 | 0/5 → 5/5 | 0/5 → 5/5 |

#### LTP 二轮实测

四组最终内核均在 120 s 内执行到原盘系统调用清单末尾，0 次内核 panic。基线每组执行 1,397 项。PR-26 额外过滤 `dirtyc0w`、`dirtypipe`、`leapsec01`，每组实际执行 1,394 项。执行器改用单调时钟限制单项耗时，默认从 450 ms 调整为 320 ms，定时器、信号等需要等待的指定用例使用 1,250 ms。发送 `SIGTERM` 后的宽限从 80 ms 调整为 50 ms。

| 平台 / libc | 退出码 0，基线 → PR-26 | `Summary.passed`，基线 → PR-26 | PR-26 `TCONF`（退出码 32） | PR-26 耗时 |
|---|---:|---:|---:|---:|
| RV64 musl | 485 → **699** | 2,530 → **3,605** | 307 | 93.25 s |
| RV64 glibc | 495 → **704** | 2,579 → **3,599** | 302 | 112.82 s |
| LA64 musl | 487 → **704** | 2,527 → **3,616** | 307 | 62.95 s |
| LA64 glibc | 494 → **707** | 2,579 → **3,731** | 303 | 67.11 s |

下表合计双架构双库的退出码 0 用例。统计范围为前后两次均执行且均未返回 `TCONF` 的案例，可直接比较同一批用例。

| 用例聚类 | 基线 → PR-26 | 可比较用例数 |
|---|---:|---:|
| `eventfd`、`timerfd`、`signalfd`、`memfd_create` | 0 → 40 | 52 |
| `fcntl`、`flock` | 80 → 220 | 284 |
| 硬链接、`copy_file_range`、`splice`、`vmsplice`、`tee` | 0 → 46 | 88 |
| SysV 共享内存、信号量、消息队列 | 0 → 133 | 184 |
| `getpriority`、`setpriority`、`prctl` | 0 → 8 | 40 |

#### 失败项与环境限制

- BusyBox 原盘引导环境提供可执行的 `ls` 和 `/dev/rtc`，`which ls`、`hwclock` 恢复。脚本的 54 个不同命令均输出成功，包括启动子进程后执行的 `kill $!`。固定版本判分器还要求原盘命令表中缺失的 `kill 10`，因此四组官方分均为 54/55。
- musl `libctest` 剩余静态 `crypt`、静态 `pleval` 和动态 `crypt`。glibc 剩余失分主要涉及 locale、宽字符、正则、线程取消和 DNS 解析。逐项结果可从各组的 `score.json` 查询。
- LA64 原盘 musl 的 `sched_getparam`、`sched_getscheduler` 和 `sched_setscheduler` 均直接返回 `ENOSYS`，串口插桩确认 `sched_getparam` 未到达内核。该组的四个 `cyclictest` 子项仍失败，`hackbench` 可正常启动并退出。调度 API 保存进程级策略和优先级，内核仍使用 FIFO 就绪队列。
- 基线的 UnixBench 脚本可退出，但待测程序因解释器路径缺失而无法启动。原盘 UnixBench 的 27 项依次运行，脚本传入的采样时长合计 390 s。四份原盘用户态目录均缺少 `sort.src`，影响三个 SHELL 子项。用 PR-26 首轮内核在补入官方 `sort.src` 的镜像副本上诊断，四组都在 480 s 内输出前 26 项。最终内核按原脚本参数单独运行 `./syscall 10 exec`，双架构双库均取得最后一项数据。
- 双架构 musl 的 `iperf BASIC_UDP` 在矩阵中出现客户端连接拒绝。原脚本在后台启动服务端后立即连接，使用同一最终内核单独复测时，两组均为 6/6。

#### 构建与专项回归

`make all`、`make all SMP=1`、`make kernel-la` 均通过，三个日志各 0 条告警。RV64 双核原盘 `basic` 双库均为 98/102，失分集中在 `test_pipe` 输出，单核双架构双库均为 102/102。

`test_vfs_abi.sh`、`test_pipe_wait.sh` 在 RV64 单核、双核和 LA64 单核通过。`test_net_abi.sh` 在双架构单核通过。`test_elf_demand.sh`、`test_elf_dynamic.sh`、`test_overlay_fs.sh`、`test_pthread_abi.sh`、`test_smp.sh` 及宿主机矩阵解析单测（9/9）通过。新增检查覆盖普通模式解释器缺失、放弃 UID 0 时清除 capability、`splice` 背压、timerfd/signalfd 唤醒、SysV 映射替换及文件锁释放。

### PR-27 核心基座 S1 与双核串口串行化复测

以 `9aeabdd3`（PR-26）为基线，建立根 Cargo Workspace，抽出 Layer 0 `crates/hx-abi`（`#![forbid(unsafe_code)]`）与 Layer 1 `crates/hx-sync`（`IrqGuard`、`IrqSpinLock`、`RwSpinLock`、`SleepMutex`、`PerCpu`、回调式 `WaitQueue` 与 `Pollable`），并通过“进程级 TTY 行缓冲 + Level 7 串口关中断叶子锁”双层机制串行化多核控制台输出，设计细节见 [并发与事件基座设计](DESIGN_MANUAL.md#二并发基座与任务调度)。

1. **零告警构建与宿主机单测**：
   - `make all`、`make all SMP=1`、`make kernel-la` 三套目标均 **0 条告警**通过，根目录评测产物 `./kernel-rv` 与 `./kernel-la` 契约不变。
   - `cargo test -p hx-abi -p hx-sync -p easy-fs` 宿主机单测全绿：`hx-abi` **6/6**、`hx-sync` **11/11**、`easy-fs` **9/9**；评测脚本 Python 单测 **9/9** 通过。
2. **官方 2025 初赛原盘复测**（macOS 原生 QEMU 11.1.3，1 GiB RAM，`--legacy-image --strict`，全部正常退出，0 次内核 panic）：

| 平台与模式 | 测试组 | musl | glibc | 耗时（musl / glibc） |
|---|---|---:|---:|---|
| RISC-V64 单核（`--smp 1`） | `basic` | **102/102** | **102/102** | 1.45 s / 1.44 s |
| LoongArch64 单核（`--smp 1`） | `basic` | **102/102** | **102/102** | 1.21 s / 1.26 s |
| RISC-V64 双核（`SMP=1`，`--smp 2`，连续 5 次） | `basic` | **5/5 次 102/102** | **5/5 次 102/102** | 1.43~1.48 s / 1.44~1.49 s |
| RISC-V64 双核（`SMP=1`，`--smp 2`） | `busybox` | **54/55** | **54/55** | 3.43 s / 3.71 s |

3. **专项回归**：`test_smp.sh`（RV64 双核）、`test_loongarch_boot.sh`（LA64 单核）及 `test_pipe_wait.sh`（RV64 双核、RV64 单核、LA64 单核）全部通过。

### PR-28 核心基座 S2：`hx-mm-types` 与 `hx-arch` 双架构 HAL 收口复测

以 `ff035c8a`（PR-27）为基线，抽出 Layer 0 `crates/hx-mm-types`（`#![forbid(unsafe_code)]`，含 `PhysAddr`/`VirtAddr`/`PhysPageNum`/`VirtPageNum`/`VPNRange`/`PteFlags`/`MapPermission` 与三层通用页表算法）及 Layer 1 `crates/hx-arch`（双架构 `ArchCpu`、`TrapFrameOps`、`ArchMmu`、`ArchUserAccess`、`ArchSignalFrame`、`ArchIrqController` 桩接口、统一 `TrapCause`、FDT/`fw_cfg` 启动解析与汇编入口），将 `os/src/` 的 `#[cfg(target_arch)]` 从 17 文件 77 处收口至 15 处（仅剩 `main.rs` 2 处板级模块选择与 `drivers/` 13 处待 PR-30 统一的 VirtIO 传输选择），设计细节见 [双架构 HAL 与内存类型基座设计](DESIGN_MANUAL.md#五指令集架构抽象层)。

1. **零告警构建与宿主机单测**：
   - `make all`、`make all SMP=1`、`make kernel-la` 三套目标均 **0 条告警**通过，根目录评测产物 `./kernel-rv` 与 `./kernel-la` 契约不变。
   - `cargo test -p hx-mm-types -p hx-arch -p hx-abi -p hx-sync -p easy-fs` 宿主机单测 **37/37** 全绿：`hx-mm-types` **7/7**、`hx-arch` **4/4**、`hx-abi` **6/6**、`hx-sync` **11/11**、`easy-fs` **9/9**；评测脚本 Python 单测 **9/9** 通过。
2. **官方 2025 初赛原盘复测**（macOS 原生 QEMU 11.1.3，1 GiB RAM，`--legacy-image --strict`，全部正常退出，0 次内核 panic）：

| 平台与模式 | 测试组 | musl | glibc | 耗时（musl / glibc） |
|---|---|---:|---:|---|
| RISC-V64 单核（`--smp 1`） | `basic` | **102/102** | **102/102** | 1.42 s / 1.41 s |
| LoongArch64 单核（`--smp 1`） | `basic` | **102/102** | **102/102** | 1.27 s / 1.25 s |
| RISC-V64 双核（`SMP=1`，`--smp 2`，连续 5 次） | `basic` | **5/5 次 102/102** | **5/5 次 102/102** | 1.43~1.48 s / 1.44~1.48 s |
| RISC-V64 单核（`--smp 1`） | `busybox` | **54/55** | **54/55** | 3.31 s / 3.24 s |
| LoongArch64 单核（`--smp 1`） | `busybox` | **54/55** | **54/55** | 2.13 s / 2.07 s |
| RISC-V64 双核（`SMP=1`，`--smp 2`） | `busybox` | **54/55** | **54/55** | 3.31 s / 3.32 s |

3. **专项回归**（QEMU 10.1.0）：`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_loongarch_boot.sh` 与 `test_smp.sh`（RV64 双核）全部通过。

### PR-29 核心基座 S3：`hx-driver-core` 与 `hx-vfs-core` 五层 VFS 基座复测

以 `e04bc861`（PR-28）为基线，抽出 Layer 0 `crates/hx-driver-core`（`#![forbid(unsafe_code)]`，含 4 KiB 多扇区 `BlockDevice`/`flush`、`NetDevice`、`CharDevice`、`IrqHandler`）与 Layer 0 `crates/hx-vfs-core`（`#![forbid(unsafe_code)]`，含 `FileSystemType`/`FileSystemRegistry`、`FileSystem`、`Dentry`、`Inode`、`OpenFile`、`PageCacheView` 与路径解析器），解除主内核对 `easy_fs::BlockDevice` 的直接耦合（仅留极薄 `EasyFsBlockAdapter`），移除 `File` Trait 上 6 个反向耦合方法改由 `as_any()` + `hx_sync::Pollable` 接入，用动态 `FS_REGISTRY` + `KernelFs` 替代封闭 `enum MountBackend`，并将 `os/src/fs/mod.rs` 从 2,270 行瘦身至 503 行，设计细节见 [多扇区设备与五层 VFS 基座设计](DESIGN_MANUAL.md#七文件系统与页缓存)。

1. **零告警构建与宿主机单测**：
   - `make all`、`make all SMP=1`、`make kernel-la`（`--locked`）三套目标均 **0 条告警**通过，根目录评测产物 `./kernel-rv` 与 `./kernel-la` 契约不变。
   - `cargo test -p hx-driver-core -p hx-vfs-core -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p easy-fs` 宿主机单测 **45/45** 全绿：`hx-driver-core` **3/3**、`hx-vfs-core` **5/5**、`hx-abi` **6/6**、`hx-sync` **11/11**、`hx-mm-types` **7/7**、`hx-arch` **4/4**、`easy-fs` **9/9**；评测脚本 Python 单测 **9/9** 通过。
2. **官方 2025 初赛原盘复测**（macOS 原生 QEMU 11.1.3，1 GiB RAM，`--legacy-image --strict`，全部正常退出，0 次内核 panic）：

| 平台与模式 | 测试组 | musl | glibc | 耗时（musl / glibc） |
|---|---|---:|---:|---|
| RISC-V64 单核（`--smp 1`） | `basic` | **102/102** | **102/102** | 1.44 s / 1.44 s |
| LoongArch64 单核（`--smp 1`） | `basic` | **102/102** | **102/102** | 1.22 s / 1.21 s |
| RISC-V64 双核（`SMP=1`，`--smp 2`，连续 5 次） | `basic` | **5/5 次 102/102** | **5/5 次 102/102** | 1.44~1.49 s / 1.49~1.50 s |
| RISC-V64 单核（`--smp 1`） | `busybox` | **54/55** | **54/55** | 3.39 s / 3.45 s |
| LoongArch64 单核（`--smp 1`） | `busybox` | **54/55** | **54/55** | 2.04 s / 2.04 s |
| RISC-V64 双核（`SMP=1`，`--smp 2`） | `busybox` | **54/55** | **54/55** | 3.43 s / 3.50 s |

3. **专项回归**（QEMU 10.1.0）：`test_vfs_abi.sh`（RV64 单核/双核 + LA64 单核）、`test_overlay_fs.sh`、`test_persistent_fs.sh`（RV64 单核/双核 + LA64 单核）、`test_page_cache_policy.sh reuse`（`lru`：`hits=256 misses=128 sectors=1024`，与基线一致）、`test_net_abi.sh --virtio`（RV64 单核/双核 + LA64 单核）、`test_pipe_wait.sh`（RV64 单核/双核 + LA64 单核）与 `test_smp.sh`（RV64 双核）全部通过。

### 网络测例（`iperf` / `netperf`）

- **Netperf 2.7.0**：使用独立 EXT4 盘（含按架构静态构建的 `netperf` / `netserver`），RISC-V64 与 LoongArch64 单核均 **5/5**（UDP/TCP stream、RR、CRR）。
- **原盘 iperf3**：已补齐 `TCP_INFO`，TCP/UDP 基础、5 路并行与反向模式在 RISC-V64 与 LoongArch64 双库（`iperf-musl` / `iperf-glibc`）原盘复测均稳定 **6/6**（120 s `--strict` 正常退出，0 次内核 panic）。
- **原盘 lmbench**：已补齐 `AF_UNIX`（`SOCK_STREAM` / `SOCK_DGRAM` / `SOCK_SEQPACKET`）、`socketpair`、`EPOLLET`、`epoll_pwait` 临时信号掩码、`SIGSEGV` 用户态恢复与 `mmap`/`munmap` 地址空间回收。双架构双库原盘耗时与校准配置见上方 PR23 和 PR24 复测记录。

## 2. 专项回归覆盖

| 专项 | 覆盖范围 |
|---|---|
| `test_exec_entry.sh` | 双架构（含 RV64 双核）：内嵌 runner 组选择、ELF 初始栈/寄存器、RISC-V `clone` 子栈指针 |
| `test_vfs_abi.sh` | 双架构（含 RV64 双核）：符号链接、UTF-8 路径、`mount`/`umount2`/`statfs`、`/proc/self`、`/dev/{random,urandom,zero}`、`/lib64`、`/dev/shm` 跨进程共享 `futex` 与 `clear_child_tid` |
| `test_net_abi.sh` | 双架构（含 RV64 双核）：无网卡 IPv4 TCP/UDP 回环、`TCP_INFO`、`AF_UNIX`（流式/数据报/顺序包、路径与抽象命名空间、`socketpair`、`SO_PEERCRED`）、半关闭、非阻塞、`ppoll`/`epoll`（含 `EPOLLET` 与 `epoll_pwait` 临时信号掩码）及 `--virtio` 宿主↔客机 TCP 回显 |
| `test_persistent_fs.sh` | 双架构（含 RV64 双核，含 `PAGE_CACHE_POLICY=none`）：EasyFS 数据盘 4 次重启回归、`fsync`/`msync`、盘上 ELF 执行、空白/只读盘错误处理与只读根盘哈希校验 |
| `test_smp.sh` | RV64 双核：`getcpu`/`sched_getaffinity`、跨核 CoW、共享文件截断 `SIGBUS`、超容量跨核管道逐字节校验 |
| `test_pipe_wait.sh` | RV64 单核与双核、LoongArch64 单核均通过空管道等待、满管道释放空间、多读者唤醒、EOF、`EPIPE`、`SIGKILL`、线程组退出及 `SIGALRM`。原 `run_pipe_test` 在 RV64 单核与双核各通过 1,000 轮 |
| `test_loongarch_boot.sh` | LoongArch64 ELF 直启、VirtIO PCI 只读 EXT4 与 `clone` TLS/child TID |
| `test_overlay_fs.sh` | 768 MiB 下 100 MiB 顺序写、>2 GiB 稀疏写、预算回收、`MAP_SHARED`+`truncate`/`SIGBUS`、`O_TMPFILE`；下层 EXT4 只读不变 |
| `test_pthread_abi.sh` | 动态 musl / glibc 各 16×8 并发线程及动态 glibc BusyBox |
| `test_elf_dynamic.sh` / `test_elf_demand.sh` | musl/glibc PIE 与高地址非 PIE `PT_INTERP` 动态装载、按需加载、共享页缓存与 `mprotect` |
| `test_fork_cow.sh` / `test_mmap_vma.sh` / `test_basic_abi.sh` | `fork` CoW、六参数 `mmap`/VMA 拆分、`MAP_FIXED`、跨 EOF `SIGBUS` 与基础 ABI |
| `hx-abi` / `hx-sync` / `hx-mm-types` / `hx-arch` / `hx-driver-core` / `hx-vfs-core` 宿主测试 | Linux ABI 错误码/结构体布局、每核嵌套关中断锁/读写锁/可睡眠锁/`PerCpu`/回调式 `WaitQueue`、地址页号与三层页表 OOM 回滚、RV64/LA64 PTE 与信号 `mcontext` 编解码、4 KiB 多扇区块设备与网卡/字符/IRQ 契约、动态 FS 注册挂载/路径解析/符号链接 `ELOOP`/`rename`/硬链接/`PageCacheView`（6/6 + 11/11 + 7/7 + 4/4 + 3/3 + 5/5） |
| `test_ext4.sh` & EasyFS 宿主测试 | EXT4 宿主测例（含 64 KiB+ 可写 EXT4 持久化往返、`lru`/`adaptive`/`none` 页缓存策略、稀疏/unwritten/extent 树）+ `easy-fs` 宿主测试 9/9（空间统计、满盘回滚、重命名、截断与盘间缓存隔离） |
| PR-30 统一 VirtIO 0.7.0 与可写 EXT4 回归 | RV64 单核/双核 `SMP=1` 与 LA64 全量零告警构建；`test_ext4.sh`、`test_vfs_abi.sh`（双架构）、`test_overlay_fs.sh`、`test_loongarch_boot.sh`、`test_smp.sh`、`test_net_abi.sh --virtio all`、`test_pipe_wait.sh` 全绿；QEMU 可写 EXT4 根盘用户态写入 `/filea` 并关机刷盘后，宿主机 `e2fsck -fn` 5 Pass 零错误（`EXIT=0`）且 `debugfs` 完整读出落盘数据 |
| PR-31 移除大内核锁（BKL）与真多核并发回归 | 全仓彻底删除 `kernel_lock`（`enter_kernel`/`leave_kernel`），引入 `PostSwitch` 切栈后延迟入队/唤醒/析构交接，解除进程单核绑定并启用远程 TLB shootdown；RV64 单核/双核 `SMP=1` 零告警通过，LA64 编译通过；无 BKL 双核 `test_smp.sh`、`test_pipe_wait.sh` 与 `test_mmap_vma.sh`、`test_fork_cow.sh`、`test_vfs_abi.sh`（双架构）、`test_loongarch_boot.sh`、`test_ext4.sh` 全部通过 |
| PR-32 外部中断控制器与低功耗事件等待回归 | `hx-arch` 落地 RISC-V64 PLIC（`0x0c00_0000` 映射 + claim/complete）与 LoongArch64 EIOINTC+PCH-PIC 驱动；内核新增 `trap/irq.rs` 路由表并接入 VirtIO 网卡外部中断（实测 `VirtIO external IRQ 2 enabled`）与非阻塞 `poll_from_irq()`；空闲核切入 `wfi` / `idle 0` 低功耗等待；RV64 单核/双核 `SMP=1` 零告警、LA64 编译通过，`test_net_abi.sh --virtio all`、`test_smp.sh`、`test_pipe_wait.sh`、`test_loongarch_boot.sh` 全绿 |
| PR-33 LoongArch64 SMP 多核与 Phase B 收官 | `hx-arch` 补齐 LoongArch64 `smp.rs`（IOCSR Mailbox + IPI 唤醒从核、`CSR_CPUID`、`fw_cfg` 核数探测、IPI 远程 TLB 失效）与 `_start_secondary` 汇编入口，`Makefile` 支持 `make kernel-la SMP=1`；修复无 BKL 下 `waitpid`/`exit` 的 `parent↔child` AB-BA 死锁与 Lost-Wakeup；官方 2025 原盘双架构单核/双核 `basic --strict` 验收全满分：RV64 单核 `102/102`、RV64 双核 `SMP=1` 连续 5 轮双库 `102/102`（~1.55s）、LA64 单核 `102/102`、LA64 双核 `SMP=1` 连续 3 轮双库 `102/102`（~1.25s）；宿主机全部基座单测 46/46 全绿 |
| easy-fs `usertests` | RV64 单核/双核：29 正常用例 + 8 预期失败用例 + 1,000 轮管道测试全部通过 |

### PR-34 双架构 2/4/8 核压测与 Linux ABI

基线为 `5b692579`。扩核压测使用 macOS 原生 QEMU 11.1.3、1 GiB RAM 参数和 `SMP=1` 内核。每次启动校验 384 次并发 fork 的私有页隔离、25,170,816 字节管道传输、256 次 pthread 创建与回收、65,536 次互斥更新、8 次远程映射截断的 `SIGBUS`、8 次带活跃线程和阻塞线程的 `exit_group`。进程和线程分别记录实际执行的 CPU 位图。

| 架构 | 核数 | 基线通过／运行 | PR-34 通过／运行 | 进程／线程 CPU 位图 | 管道与 CoW／pthread 中位耗时 |
|---|---:|---:|---:|---|---:|
| RV64 | 2 | 0/1 | **3/3** | `0x03`／`0x03` | 1,139／319 ms |
| RV64 | 4 | 0/1 | **3/3** | `0x0f`／`0x0f` | 1,180／357 ms |
| RV64 | 8 | 0/1 | **3/3** | `0xff`／`0xff` | 5,572／1,235 ms |
| LA64 | 2 | 0/1 | **3/3** | `0x03`／`0x03` | 691／233 ms |
| LA64 | 4 | 0/1 | **3/3** | `0x0f`／`0x0f` | 724／259 ms |
| LA64 | 8 | 0/1 | **3/3** | `0xff`／`0xff` | 4,548／4,303 ms |

基线对照用同一负载，每种配置一次，均触发 25 s 宿主机上限。早期对照中 RV64 有通过管道和 pthread 阶段的启动，丢唤醒随调度时序变化。PR-34 的 18 次启动均正常退出，0 次内核 panic，0 次超时，144 次截断探测均在不同 CPU 上检查到预期的 `SIGBUS`。耗时是这批 QEMU TCG 启动的客户机单调时钟读数，部分高核启动与原盘任务并跑。

并发修复包括持管道状态锁登记等待后再释放锁，futex 固定页后串行化值比较与等待登记，在退出状态与线程计数之间保持 PCB 临界区，切到空闲栈后回收当前线程，向空闲 CPU 发送调度 IPI，RV64 串行提交 OpenSBI RFENCE，以及 LA64 在释放映射前等待仍处于用户态的远端 CPU 离开并在恢复用户态及切栈时失效本地 TLB。新增的线程组退出负载在修复前的 LA64 八核内核上连续两次复现 panic。

复跑时可设置 `RV64_CC` 与 `LA64_CC` 为对应的 Linux 交叉 C 编译器。两套需支持静态 libc 和 pthread。默认尝试 `riscv64-linux-gnu-gcc` 与 `loongarch64-linux-gnu-gcc`。本次压测使用 Zig 0.15.2 的双架构 musl 编译器入口。

```sh
tools/oscomp/test_smp_scale.sh all "$HOME/oscomp-work/smp-scale"
```

#### 原盘量化对照

双架构单核，QEMU 内存参数 1 GiB，每组宿主机上限 200 s，原盘和判分器沿用第 1 节。以下基线及修订版均使用仓库固定的架构工具链。四组 LTP 均到达同一份 1,394 项清单末尾。LTP 通过数按测试进程退出码 0 计，`Summary.passed` 是 LTP 框架逐项报告的子断言得分。

| 架构／libc | `libctest` 基线 → PR-34 | LTP 通过数 基线 → PR-34 | LTP `Summary.passed` 基线 → PR-34 | LTP `TCONF` 基线 → PR-34 |
|---|---:|---:|---:|---:|
| RV64 musl | 217/220 → 217/220 | 711 → **719** | 3,708 → 3,714 | 307 → 307 |
| RV64 glibc | 179/220 → 179/220 | 717 → **730** | 3,710 → 3,720 | 297 → 303 |
| LA64 musl | 217/220 → 217/220 | 719 → **727** | 3,728 → 3,732 | 307 → 307 |
| LA64 glibc | 179/220 → 179/220 | 726 → **735** | 3,785 → 3,758 | 303 → 303 |

以下 9 项在四组原盘中均由失败转为退出码 0。PR-34 第一轮并跑的 LTP 通过数按表序为 717、728、725、733，`Summary.passed` 分别为 3,389、3,701、3,580、3,726。表中采用减少并跑后的复测，RV64 两组各自独占 QEMU 运行。RV64 musl 的 `epoll_ctl03` 在基线、并跑和串行复跑中分别记录 256、33、256 个成功断言，退出码分别是 0、2、0。LA64 glibc 的 `execve05` 在限时前通过的子断言数从 96 降至 64，两轮退出码均为 2。

| 修复聚类 | 四组一致恢复的用例 | 内核语义 |
|---|---|---|
| 文件权限 | `chown02`、`chown04`、`fchown02`、`fchown04` | 只读挂载优先返回 `EROFS`，常规文件变更所有权按执行位清除 set-ID，并支持 `fchownat(AT_EMPTY_PATH)` 的路径描述符 |
| 信号与线程 | `sigaction01`、`tkill02`、`tgkill03` | `SA_RESETHAND` 只重置处理函数，线程 ID 按有符号 `pid_t` 校验并检查发送权限 |
| 参数与超时 | `futex_wait_bitset01`、`timerfd_gettime01` | 对实时和单调绝对超时采用对应时钟，`timerfd_gettime` 在写回前先区分无效 fd 和非 timerfd |

Linux 语义对照见 [信号实现](https://github.com/torvalds/linux/blob/v6.12/kernel/signal.c)、[timerfd 实现](https://github.com/torvalds/linux/blob/v6.12/fs/timerfd.c) 与 [chown(2)](https://man7.org/linux/man-pages/man2/chown.2.html)。

#### 剩余失败归因

| 根因 | 代表用例与证据 |
|---|---|
| 未实现或实现不完整 | LTP 的 `clone301`、`clone303` 涉及 `clone3`，`clock_nanosleep03` 缺时间命名空间及 `unshare`。`close_range02` 的 fd 子断言成功，后续 clone 子项失败。`renameat201`、`renameat202` 缺 `RENAME_EXCHANGE`。 |
| 参数与状态语义 | LTP 仍有 `sched_setattr01`、`sched_getattr01/02`、`futex_cmp_requeue01`、`madvise02/03/10` 等调度、同步或参数差异。 |
| 信号与线程取消 | `tgkill02` 仍缺 `RLIMIT_SIGPENDING` 队列限额。glibc 动态 `pthread_cancel_points`、`pthread_cancel`、`pthread_exit_cancel` 日志明确缺 `libgcc_s.so.1`。原盘 glibc 静态 `pthread_cancel_points` 的非阻塞 join 断言在 Linux 上用同一 RV64 ELF 和 QEMU user mode 复现。 |
| 文件权限与挂载 | 所有权聚类之外仍有 `capset02` 的继承集与 bounding set 校验，以及依赖只读挂载和设备环境的用例，如 `fchmod06`。 |
| 用户态库差异 | glibc 静态和动态各有 13 个 locale、扫描、宽字符与正则案例失分，包括 `clocale_mbfuncs`、`fnmatch`、`fscanf`、`fwscanf`、`mbc`、`sscanf`、`strftime`、`strtol`、`swprintf`、`wcstol`、`fgetwc_buffering`、`regex_ere_backref`、`regex_escaped_high_byte`。`daemon_failure` 原测例注明依赖 musl 行为。glibc 的静态 `daemon_failure`、`dn_expand_empty`、`dn_expand_ptr_0`、`clocale_mbfuncs` 和 `setvbuf_unget` 的失败或超时也在 Linux 上复现。 |
| 镜像与测试环境 | musl 官方分缺静态和动态 `crypt` 及静态 `pleval`，原盘日志没有这三项的执行标记，直接调用原盘静态入口在 Linux 上返回 255。glibc 判分同样缺这些项。LTP 的 loop、hugetlbfs、NUMA、core dump 及原盘执行器单项限时分别影响 `statx04`、`futex_wake04`、`get_mempolicy02`、`abort01` 与部分耗时或高迭代数用例。 |

#### 构建与专项验收

- 宿主测试 **51/51**，分别为 `hx-abi` 8、`hx-sync` 12、`hx-mm-types` 7、`hx-arch` 5、`hx-driver-core` 3、`hx-vfs-core` 7、`easy-fs` 9。
- `make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1` 各 **0 条告警**，分别使用仓库固定的 RV64 nightly 与 LA64 Rust 1.98.1。
- `test_smp.sh`（RV64 双核）、`test_smp_scale.sh`（双架构 2/4/8 核）、`test_pipe_wait.sh`（RV64 单／双核和 LA64 单核）、`test_fork_cow.sh`（RV64）、`test_pthread_abi.sh`（RV64 动态 musl、glibc 及动态 BusyBox）、`test_vfs_abi.sh`（双架构单／双核）全部通过。
- 官方双核 `basic --strict` 的双架构双库均为 **102/102**，评测矩阵解析单测 **9/9**。

- 锁序审查记录的文件映射首次缺页边界已收口：将 `VmaSpace` 缺页拆分为两阶段（`prepare_fault` 在进程自旋锁内校验并克隆 `VmaBacking`，随后释放进程锁执行可能进入 OverlayFS `SleepMutex` 或块设备 I/O 的 `VmaBacking::load`，最后重新加锁复核并通过 `finish_fault` 安装页表项），并同步覆盖 `handle_user_page_fault`、`resolve_user_page`、`resolve_futex_word` 与 `mlock` 的 `populate_process_range`。已在 `tools/oscomp/tests/smp_scale.c` 中新增 16 线程并发 OverlayFS 文件 `MAP_SHARED`/`MAP_PRIVATE` 首次缺页压测（`smp-scale-file-fault-ok`），双架构 2/4/8 核连续 12/12 通过（全核参与 `0x3`/`0xf`/`0xff`，0 panic），`test_overlay_fs.sh`、`test_mmap_vma.sh`、`test_fork_cow.sh` 全绿。

### PR-35 可扩展 SMP 调度器（`hx-sched` + Per-CPU RunQueue + Affinity + Work Stealing）

新建 Layer 0 纯算法 crate `crates/hx-sched`（`#![forbid(unsafe_code)]`，含预分配侵入式节点 `FifoRunQueue`、`RoundRobin` 时间片调度器与局部性优先选核算法），将主内核全局单一 `TASK_MANAGER` 演进为 64B 对齐的 `PerCpu<IrqSpinLock<LocalRunQueue>>` + 无锁负载计数 + 非阻塞 `try_lock` 队尾 Work Stealing + 空闲核精准唤醒 IPI，打通真实 `sched_setaffinity` / `sched_getaffinity`（含跨核迁移）并新增 `/proc/schedstat` 观测接口，完整保留 `PostSwitch` 安全切栈交接不变量；同时修复 `os/src/fs/stdio.rs` 中 `buffer_line_output` 误用 `try_inner_exclusive_access()` 导致多核下 TTY 行缓冲被单字节绕过乱序的竞态。设计细节见 [SMP 调度器设计](DESIGN_MANUAL.md#24-模块化-smp-调度器与核亲和性)。

#### 2/4/8 核压测对照（PR-34 全局 FIFO → PR-35 Per-CPU RunQueue + Work Stealing）

使用相同 `tools/oscomp/test_smp_scale.sh` 负载（macOS 原生 QEMU 11.1.3，1 GiB RAM，每种配置 3 轮中位数，双架构共 18/18 通过，0 panic，0 超时）：

| 架构 | 核数 | 通过／运行 | 管道与 CoW 耗时（PR-34 → PR-35） | pthread 耗时（PR-34 → PR-35） |
|---|---:|---:|---:|---:|
| RV64 | 2 | **3/3** | 1,139 → 1,164 ms | 319 → 313 ms |
| RV64 | 4 | **3/3** | 1,180 → 1,225 ms | 357 → 329 ms |
| RV64 | 8 | **3/3** | 5,572 → **3,795 ms**（-31.9%） | 1,235 → **770 ms**（-37.7%） |
| LA64 | 2 | **3/3** | 691 → **552 ms**（-20.1%） | 233 → **185 ms**（-20.6%） |
| LA64 | 4 | **3/3** | 724 → **471 ms**（-34.9%） | 259 → **183 ms**（-29.3%） |
| LA64 | 8 | **3/3** | 4,548 → **663 ms**（-85.4%，6.86×） | 4,303 → **231 ms**（-94.6%，18.6×） |

#### 构建与专项验收

- **宿主机单测 55/55 全绿**：`hx-sched` 4、`hx-abi` 8、`hx-sync` 12、`hx-mm-types` 7、`hx-arch` 5、`hx-driver-core` 3、`hx-vfs-core` 7、`easy-fs` 9。
- **四套内核构建 0 条告警**：`make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1`。
- **亲和性与多核回归全绿**：`test_sched_affinity.sh`（RV64 2/4 核、LA64 2/4 核，验证 `sched_setaffinity`/`getcpu` 绑定迁移与 `/proc/schedstat` 计数）、`test_smp_scale.sh`（双架构 2/4/8 核 18/18）、`test_smp.sh`、`test_pipe_wait.sh`、`test_fork_cow.sh`。
- **官方原盘 `basic --strict`**：RV64 2 核与 4 核（连续 2 轮）、LA64 2 核与 4 核（连续 3 轮）双库均 **102/102**。

### PR-36 统一内存压力感知与动态分片 Adaptive 页缓存

在 `os/src/mm/frame_allocator.rs` 中引入 `TOTAL_FRAMES`/`FREE_FRAMES` 无锁原子统计、三级物理内存水位线（`WMARK_MIN` / `WMARK_LOW` / `WMARK_HIGH`）与每核防递归直接回收触发；将 `os/src/fs/page_cache.rs` 从单一全局固定 256 页升级为 **16 分片条带化 `IrqSpinLock<Option<CacheShard>>` + 水位驱动动态容量（支持 `PAGE_CACHE_FIXED_256=1` 基线对照）+ Active/Inactive 与 Adaptive 抗扫描污染淘汰 + 全路径非阻塞 `try_lock` 批量直接回收 `reclaim_batch()`**；同步扩展 `/proc/page_cache` 与 `/proc/meminfo`（含 `Cached` 与可回收 `MemAvailable`）。设计细节见 [统一内存压力感知与动态分片页缓存设计](DESIGN_MANUAL.md#72-16-分片动态自适应页缓存)。

#### 页缓存策略对照（128 MiB 单核，`mixed128` 128 页热点 + 1,024 页顺序扫描）

| 模式与策略 | 容量（页） | 磁盘扇区读（512 B） | 热点命中／未命中 | 耗时 |
|---|---:|---:|---:|---:|
| 固定 256 页 `lru`（`PAGE_CACHE_FIXED_256=1`） | 256 | 28,672 | 0 ／ 384 | 279.2 ms |
| 固定 256 页 `adaptive`（`PAGE_CACHE_FIXED_256=1`） | 256 | 23,968 | **384 ／ 0** | 222.7 ms |
| 动态 16 分片 `lru`（默认） | 动态（~7,570） | **9,216**（-67.9%） | **384 ／ 0** | **161.6 ms** |
| 动态 16 分片 `adaptive` | 动态（~7,570） | **9,216**（-67.9%） | **384 ／ 0** | **164.5 ms** |

#### 低内存直接回收与多核并发压测（`test_page_cache_reclaim.sh`，RV64 4 核，128 MiB RAM）

- 8 MiB 文件预热 + 4 线程并发分片读：`shards=16`，动态容量扩展至 `7,513` 页，驻留 `2,072` 页（`active=2,052`）；
- 匿名页分配压入 `wmark_low` 后：动态容量自动收缩至 `259` 页，驻留页降至 `1,792` 页，触发 **`direct_reclaims=280`**，全程 **0 OOM panic**。

#### 构建与全量回归验收

- **宿主机单测**：**55/55** 全绿；**四套内核构建**（RV64/LA64 × UP/SMP）均 **0 条告警**。
- **专项回归全绿**：`test_page_cache_policy.sh`（固定/动态 × `lru`/`adaptive`、`mixed128`/`reuse`）、`test_page_cache_reclaim.sh`（4 核 128 MiB）、`test_ext4.sh`（含 16 分片 LRU/Adaptive/可写持久化）、`test_overlay_fs.sh`、`test_mmap_vma.sh`、`test_fork_cow.sh`、`test_smp_scale.sh`（双架构 2/4/8 核 6/6）。
- **官方原盘双核 `basic --strict`**：RV64 与 LA64 双库均为 **102/102**。

### PR-37 PR-36 基线 2025 初赛 24 组全量复测与回归清零

以 `668ce92e`（PR-36）为基线，使用 macOS 原生 QEMU 11.1.3、单核、1 GiB RAM、`--legacy-image --timeout 120` 串行复测完整 24 组 2025 初赛原盘矩阵（全矩阵 0 次内核 panic）。

1. **发现并修复的回归**：
   - 首轮 24 组复测暴露双架构 `lmbench-musl` / `lmbench-glibc` 启动失败（`mkdir: can't create directory '/': Resource busy`）。根因为 VFS 五层重构后 `resolve_parent_at("/")` 返回 `Errno::EBUSY`，而创建类系统调用未按 POSIX/Linux 语义映射为 `Errno::EEXIST`。
   - 在 `os/src/syscall/fs.rs` 新增 `resolve_create_parent_at`，为 `sys_mkdirat`、`sys_symlinkat`、`sys_linkat`、`sys_mknodat` 统一将根目录 `EBUSY` 映射为 `EEXIST`。修复后双架构 `lmbench` 全部 `--strict` 完整通过。
2. **24 组最新全量基线（对比 PR-26 历史全矩阵，0 次内核 panic）**：

| 测试组 | RV64 musl | RV64 glibc | LA64 musl | LA64 glibc |
|---|---:|---:|---:|---:|
| `basic` | **102/102** (1.52 s) | **102/102** (1.56 s) | **102/102** (1.32 s) | **102/102** (1.31 s) |
| `busybox` | **54/55** (2.66 s) | **54/55** (2.55 s) | **54/55** (2.07 s) | **54/55** (2.01 s) |
| `lua` | **9/9** (0.45 s) | **9/9** (0.45 s) | **9/9** (0.24 s) | **9/9** (0.24 s) |
| `libctest` | **217/220** (5.65 s) | **179/220** (17.49 s) | **217/220** (4.87 s) | **179/220** (13.47 s) |
| `libcbench` | **27/27** (6.32 s) | **27/27** (4.64 s) | **27/27** (2.47 s) | **27/27** (1.82 s) |
| `lmbench`（修复后） | **complete** (113.05 s, `ENOUGH=100ms`) | **complete** (55.27 s) | **complete** (45.16 s) | **complete** (54.30 s) |
| `unixbench`（120 s 限时） | timeout | timeout | timeout | timeout |
| `iozone`（20 项总分） | **26.17** (90.94 s) | **28.77** (92.28 s) | **31.66** (86.80 s) | **31.92** (87.59 s) |
| `cyclictest` | **complete** (67.48 s) | **complete** (69.06 s) | complete (26.89 s, 0/4) | **complete** (47.81 s) |
| `ltp`（1,394 项，exit0 / `Summary.passed`） | **720 / 3,712** (79.12 s) | **731 / 3,722** (91.33 s) | **728 / 3,734** (58.22 s) | **736 / 3,759** (65.48 s) |
| `iperf` | **6/6** (12.66 s) | **6/6** (12.68 s) | **6/6** (12.41 s) | **6/6** (12.44 s) |
| `netperf` | **5/5** (8.53 s) | **5/5** (8.57 s) | **5/5** (8.31 s) | **5/5** (8.39 s) |

> 注：RV64 `lmbench-musl` 因内核变快通过了自动校准（`ENOUGH=100000 us`，未回退到 `5000 us` smoke 采样），单组在 113.05 s 完整完成全部 24 条测项（退出码 0）；四组 `iperf` 在本次串行矩阵与双核回归中均稳定 **6/6（0 error）**；四组 LTP 退出码 0 通过数较 PR-26 提升 21~29 项、耗时缩短 5~21 s。

3. **双架构双核（`SMP=1`, `--smp 2`, `--strict`）核心初赛组验收**：
   - **RV64 双核**：`basic` 102/102（1.59 s / 1.53 s）、`busybox` 54/55（2.68 s / 2.60 s）、`lua` 9/9（0.40 s / 0.45 s）、`iperf` **6/6**（12.52 s / 12.58 s，0 error）。
   - **LA64 双核**：`basic` 102/102（1.30 s / 1.32 s）、`busybox` 54/55（2.00 s / 2.03 s）、`lua` 9/9（0.24 s / 0.24 s）、`iperf` **6/6**（12.36 s / 12.37 s，0 error）。
4. **构建与宿主机单测**：`make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1` 均 **0 条告警**；宿主机单测 **55/55 全绿**。

### PR-38 2025 初赛 LTP ABI 定向复测

与 PR-37 使用相同 SHA-256 的 2025 官方原盘和判分器。QEMU 11.1.3，双架构单核，每组 1 GiB，单组宿主超时 120 s。复测通过 `run_official_matrix.py` 运行 `basic busybox libctest ltp --legacy-image --strict`。LTP 统计串口中测例退出码 0 的次数，以及各用例输出的 `Summary.passed` 总和。

#### 完整矩阵 PR-37 → PR-38 首轮

四组均按原顺序运行了 1,394 项，正常完成，内核 panic 为 0。下表为后续单例修订前的完整实测。

| 平台 | 退出码 0 通过数（净增） | `Summary.passed`（净增） | PR-38 耗时 |
|---|---:|---:|---:|
| RV64 musl | 720 → **732（+12）** | 3,712 → **3,744（+32）** | 84.34 s |
| RV64 glibc | 731 → **742（+11）** | 3,722 → **3,751（+29）** | 88.88 s |
| LA64 musl | 728 → **737（+9）** | 3,734 → **3,751（+17）** | 59.18 s |
| LA64 glibc | 736 → **745（+9）** | 3,759 → **3,712（−47）** | 64.94 s |

`basic` 四组均为 **102/102**，`busybox` 四组均为 **54/55**，`libctest` 双架构 musl **217/220**、glibc **179/220**，均与 PR-37 一致。四组的 `renameat201/202`、`sched_setattr01`、`sched_getattr01/02`、`madvise02/03/10`、`tgkill02`、`capset02` 均由非零退出变为退出 0。`clone301` 的两项子进程退出信号验证通过，`clone302` 的 `Summary.passed` 从 1 增至 12。

LA64 glibc 的 `execve05` 在复制辅助程序时中止，单项从 64 条通过断言降至 0。`access02` 的执行子项收到 `EOPNOTSUPP`，`execveat01/02` 和 `pipe2_02` 也在复制辅助程序时中止。另有四组 `madvise01` 从退出 0 变为 1，原因是有效的 `MADV_REMOVE` 请求现在收到 `EOPNOTSUPP`，底层打洞操作仍待实现。LA64 musl 的 `shmctl01` 日志记录了测例限时退出。

#### 构建与专项回归

- 宿主机指定八个 crate 共 **55/55** 项通过。VFS 单测共用 `hx-sync` 的单 CPU 启动桩，在测试内串行使用该桩，避免多个宿主线程共用 IRQ 嵌套计数。
- 首轮完整验收的 `make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1` 均成功，分别为 **0、0、0、0 条告警**。
- RV64 合成探针在可写 EXT4 上通过目录和普通文件跨目录交换、缺失目标、目录循环、非法标志组合与跨挂载检查。探针同时通过共享 futex 唤醒与转移、比较失败、同址转移，以及 `clone3` 结构体大小、坏地址、显式 TID 分配与回收检查。
- `test_vfs_abi.sh` 双架构单核和双核均通过，`test_pipe_wait.sh` 双架构双核均通过。RV64 的 `test_mmap_vma.sh` 和 `test_fork_cow.sh` 通过。`test_overlay_fs.sh` 首轮的跨挂载断言仍期待 `EROFS`，按 Linux 的 `EXDEV` 更新断言并加入双向交换检查后通过复核。[Linux renameat2 ABI](https://man7.org/linux/man-pages/man2/renameat2.2.html)
- 评测日志目录为 `~/oscomp-work/pr38/acceptance.S6ZO5c`。探针源码和串口位于同级的 `abi-probe` 目录。

#### 矩阵后的定向修订

glibc 的 `posix_spawn` 使用 `CLONE_VM | CLONE_VFORK | CLONE_CLEAR_SIGHAND`，会在 `clone3` 返回 `EINVAL` 时回退到旧 clone 接口。首轮 `EOPNOTSUPP` 阻止了回退。修订版对当前内核无法提供的独立进程地址空间共享返回 `EINVAL`，并为常规 fork 型 `clone3` 实现 `CLONE_CLEAR_SIGHAND`。LA64 修订版单核构建零告警，探针验证了子进程的自定义处理器恢复默认、继承忽略状态，以及父进程处置保持原值。[glibc posix_spawn 实现](https://codebrowser.dev/glibc/glibc/sysdeps/unix/sysv/linux/spawni.c.html)

在 LA64 glibc 上逐项复核，以下为独立运行的原始结果。四组合计仍以上一张完整矩阵为准，修订版没有重新跑完整清单。

| 单例 | 修订后退出码 | 修订后 `Summary.passed` | 观察结果 |
|---|---:|---:|---|
| `access02` | 0 | 16 | 执行子项通过 |
| `execve05` | 0 | 8 | 辅助程序复制和用例执行完成 |
| `execveat01` | 1 | 3 | 完成辅助程序复制，仍有原有的 `EACCES` 差异 |
| `execveat02` | 1 | 3 | 完成辅助程序复制，仍有原有的 `EACCES` 差异 |
| `pipe2_02` | 0 | 1 | 辅助程序复制和用例执行完成 |
| `sched_setscheduler01` | 1 | 6 | 恢复非法策略的 `EINVAL`，坏指针用例仍返回 `ESRCH` |

#### 剩余边界

- `clone3` 复用现有 clone 路径。独立进程的 `CLONE_FS` 共享、PID namespace、PID fd 和 cgroup 迁移仍待实现。`clone303` 在原盘上需要 cgroup v2 环境。调度属性保存在线程上，当前 `hx-sched` 仍使用原有的运行队列策略。[Linux clone3 实现](https://kernel.googlesource.com/pub/scm/linux/kernel/git/stable/linux-stable.git/+/refs/tags/v6.1.5/kernel/fork.c#2824) · [Linux sched_attr ABI](https://man7.org/linux/man-pages/man2/sched_getattr.2.html)
- RV64 musl 单例追踪确认原盘 `futex_cmp_requeue01` 向 `FUTEX_WAIT` 传入 `tv_nsec = -1000000`，等待调用返回 `EINVAL`。使用合法相对超时的独立探针完成了实际共享等待队列的转移。其余三组原盘用例仍报告超时，保留了已执行子项的得分。[Linux futex 超时校验](https://github.com/torvalds/linux/blob/master/kernel/futex/syscalls.c) · [Linux requeue 实现](https://code.googlesource.com/linux/torvalds/linux/+/fdce8bd38037a4a2b2961ca4abffaab195690b30/kernel/futex/requeue.c)

### PR-39 初赛 I/O 复测

VirtIO DMA 在双架构上线性直映射 RAM 时直接提交物理地址，其余缓冲区走 bounce。主盘读写在提交后释放队列自旋锁。RV64 运行期由 PLIC 中断回收完成项并唤醒等待者，LA64 在轮询间让出 CPU。启动挂载阶段使用短锁轮询。RV64 主盘屏蔽了 `virtio-drivers 0.7.0` 中未更新 `used_event` 的 `EVENT_IDX`，以便持续接收完成中断。页缓存以单次加载共享结果，并用脏页版本校验保留回写期间的新写入。

#### 2025 官方原盘 PR-38 → PR-39

基线复用 PR-38 首轮验收归档的四套内核。两版均使用同一批镜像和判分器、QEMU 11.1.3、1 GiB 内存和 `--legacy-image --timeout 200 --strict`。每个架构分别运行单核与双核，每种配置下 musl 和 glibc 的 `iozone`、`lmbench`、`basic` 各启动一次。两版各 **24/24** 组正常完成，内核 panic 均为 **0**，八组 `basic` 各为 **102/102**。

| 架构 | 核数 | libc | iozone 20 项总分 | lmbench 整组墙钟耗时 | lmbench `ENOUGH`（µs） |
|---|---:|---|---:|---:|---:|
| RV64 | 1 | musl | 26.42 → 25.99 | 51.37 s → 111.45 s | 5,000 → 50,000 |
| RV64 | 1 | glibc | 28.83 → 28.45 | 112.76 s → 54.67 s | 50,000 → 5,000 |
| RV64 | 2 | musl | 28.85 → 28.68 | 112.89 s → 50.64 s | 50,000 → 5,000 |
| RV64 | 2 | glibc | 29.93 → 29.06 | 53.48 s → 54.24 s | 5,000 → 5,000 |
| LA64 | 1 | musl | 32.04 → 32.03 | 162.80 s → 161.06 s | 100,000 → 100,000 |
| LA64 | 1 | glibc | 32.74 → 32.67 | 51.73 s → 52.42 s | 5,000 → 5,000 |
| LA64 | 2 | musl | 33.38 → 33.19 | 161.88 s → 111.47 s | 100,000 → 50,000 |
| LA64 | 2 | glibc | 33.59 → 33.71 | 51.49 s → 51.30 s | 5,000 → 5,000 |

本轮 `iozone` 仅 LA64 双核 glibc 上涨 0.12 分，其余七组低于各自基线。四组 `lmbench` 的自动校准采样长度发生变化，这些行的墙钟耗时对应不同的采样量。

#### 构建与专项回归

- 指定八个 crate 的宿主机单测 **55/55**。四套内核分别通过 `make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1`，每套构建均为 **0 条告警**。
- `test_ext4.sh` 通过，包括官方盘 `/glibc/basic/brk` 的 56,472 字节比对、新增的批量和区间回写丢脏复现，以及加载失败后重试。丢脏复现在修复前断言失败，修复后通过。 `test_overlay_fs.sh` 通过。
- `test_persistent_fs.sh` 在 RV64 双核与 LA64 单核均通过，两个架构分别记录 `WRITE PASS`、`VERIFY PASS`、`BLANK PASS`、`READONLY PASS`。宿主 vendor 目录缺少 `clap`，初次运行在打包工具构建阶段退出 101。补跑通过 `EASY_FS_FUSE` 复用了本地打包工具和本轮内核。
- `test_page_cache_reclaim.sh` 使用默认 LRU 的 RV64 SMP 内核通过，4 核、128 MiB 下观测到 `direct_reclaims=280`。 `test_smp_scale.sh` 双架构各在 2、4、8 核运行三次，共 **18/18** 次通过。

原始记录位于 `~/oscomp-work/pr39.FjMWsu`。各矩阵的 `run.meta.json` 记录镜像、内核及 SHA-256，`matrix.json` 记录每组状态、判分和耗时。

### PR-40 初赛进程与内存复测

用户地址空间在调度切入时登记活跃 CPU，阻塞、让出或退出时清除，exec 在替换页表时转移本核登记。CoW 与小范围页表修改按页失效。累积超过 16 页或拆除中间页表时，对该地址空间的活跃 CPU 执行全刷。共享内核映射仍走全核失效。LA64 保留 trap 返回和切栈中的全刷屏障。

物理页分配器给每个 CPU 配置 64 帧缓存，常规补充和回收以 16 帧为一批。三级水位线统计全局池和各 CPU 缓存中的全部空闲帧。全局池耗尽后可以取走其他 CPU 缓存中的空闲帧，低于 `low` 水位线时继续触发直接回收。

#### 构建与专项回归

- 指定八个 crate 的宿主机单测 **55/55**。`make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1` 均退出 0，每套构建 **0 条告警**。
- `test_smp_scale.sh` 在 RV64 和 LA64 的 2、4、8 核配置各跑三轮，**18/18** 通过。LA64 八核每轮均记录 `smp-scale-shootdown-ok rounds=8 cross_cpu=8`。
- `test_fork_cow.sh` 通过，包含子进程写隔离和内存不足回滚。`test_mmap_vma.sh` 通过。`test_page_cache_reclaim.sh` 在 RV64 4 核、128 MiB 下通过，记录 `direct_reclaims=280`，内核正常退出。

#### 2025 官方原盘 PR-39 → PR-40

两版均在 macOS 上使用 QEMU 11.1.3，配置双核和 1 GiB 内存，并使用同一 SHA-256 的官方原盘和判分器。通过 `run_official_matrix.py --legacy-image --strict` 串行运行。`basic`、`libcbench`、`lmbench` 每组宿主超时为 200 s。PR-39 的 `basic` 和 `lmbench` 取自上轮归档，其余 PR-39 数据用同一批归档内核复测。耗时为宿主侧计时。

| 架构 | libc | basic 得分及耗时 | libcbench 耗时 | lmbench 耗时 |
|---|---|---|---:|---:|
| RV64 | musl | 102/102 → 102/102，1.65 → 1.52 s | 6.09 → 5.95 s | 50.64 → 112.09 s |
| RV64 | glibc | 102/102 → 102/102，1.59 → 1.51 s | 4.67 → 4.44 s | 54.24 → 51.80 s |
| LA64 | musl | 102/102 → 102/102，1.36 → 1.32 s | 3.22 → 3.11 s | 111.47 → 51.10 s |
| LA64 | glibc | 102/102 → 102/102，1.31 → 1.32 s | 1.77 → 1.89 s | 51.30 → 51.69 s |

两版 `libcbench` 各组均输出 27 项结果。`lmbench` 各组均正常结束。两个 musl 组的采样长度变化，整组耗时对应不同的采样量。

| 架构 | libc | lmbench `ENOUGH`（µs） | fork+exit（µs） | fork+execve（µs） | 文件缺页（µs） |
|---|---|---:|---:|---:|---:|
| RV64 | musl | 5,000 → 50,000 | 753.62 → 566.76 | 1,814.33 → 1,636.67 | 25.63 → 24.92 |
| RV64 | glibc | 5,000 → 5,000 | 942.00 → 783.29 | 3,440.00 → 3,436.50 | 26.66 → 26.57 |
| LA64 | musl | 50,000 → 5,000 | 397.50 → 385.00 | 994.75 → 1,031.83 | 11.79 → 12.85 |
| LA64 | glibc | 5,000 → 5,000 | 959.00 → 921.17 | 2,906.50 → 2,686.50 | 14.95 → 15.29 |

`ENOUGH` 相同的两组中，RV64 glibc 的 fork+exit 耗时下降 16.8%，LA64 glibc 的 fork+execve 耗时下降 7.6%。LA64 glibc 的 `libcbench` 整组耗时上升 0.12 s。

#### UnixBench 原盘吞吐

PR-39 的 RV64 musl 组首次在 480 s 上限处输出 26/27 项后超时。对照复测统一将宿主超时设为 600 s，沿用原盘脚本和测量时长。两张原盘的 musl、glibc 目录均缺少 `sort.src`，Shell 子项输出缺文件错误。表中列出进程相关子项的原始吞吐，现有判分器没有 UnixBench 总分。

| 架构 | libc | 整组耗时（s）与输出项数 | CONTEXT（lps） | SPAWN（lps） | EXECL（lps） | EXEC（lps） |
|---|---|---|---:|---:|---:|---:|
| RV64 | musl | 480.22 → 480.36，27/27 → 27/27 | 75,573 → 61,395 | 10,766 → 11,472 | 3,433 → 3,332 | 4,665 → 4,684 |
| RV64 | glibc | 480.78 → 480.87，27/27 → 27/27 | 60,029 → 64,361 | 7,908 → 10,564 | 1,593 → 1,569 | 2,232 → 2,001 |
| LA64 | musl | 479.97 → 478.98，27/27 → 27/27 | 119,797 → 126,185 | 20,043 → 25,528 | 6,359 → 6,665 | 6,670 → 7,232 |
| LA64 | glibc | 480.12 → 480.16，27/27 → 27/27 | 127,520 → 128,470 | 19,197 → 19,482 | 3,312 → 3,371 | 3,101 → 2,795 |

PR-39 的 LA64 musl 组首轮在 PIPE 之后未输出 SPAWN，600 s 超时，串口没有内核 panic。用同一份 PR-39 内核和原盘补测，第二轮正常结束，表中取第二轮数据。PR-40 的 16 个原盘组均正常结束，内核 panic 为 0。UnixBench 的 SPAWN 在四种配置中均提升，RV64 glibc 提升 33.6%，LA64 musl 提升 27.4%。同次对照中，RV64 musl 的 CONTEXT 和双架构 glibc 的 EXEC 吞吐下降。

原始记录位于 `~/oscomp-work/pr40.BPNqsq`。`acceptance-status` 记录命令退出码，`run.meta.json` 记录镜像和内核 SHA-256，`matrix.json` 记录测试组状态、判分和耗时。

### PR-41 Debug Lockdep 与 2025 初赛多核验收

`LOCKDEP=1` 为每核启用 16 层持锁栈。启用时检查已标级锁的嵌套顺序、同锁递归获取、持自旋锁进入阻塞点，以及硬中断处理期间获取不允许的锁。线程切出时把仍持有的睡眠锁记录保存在该线程的内核栈上，切回时恢复到当前 CPU。启动和 `exec` 在释放任务状态锁后初始化用户栈，`exec` 在发布新地址空间前映射线程栈与 trap frame。

#### 构建与 lockdep 回归

| 门禁 | PR-40 基线 | PR-41 实测 |
|---|---|---|
| 指定八个 crate 宿主机单测 | 55/55 | **55/55**，退出 0 |
| `cargo test -p hx-sync --features lockdep` | — | **22/22**，退出 0 |
| `make all`、`make all SMP=1`、`make kernel-la`、`make kernel-la SMP=1` | 4/4，0 条告警 | **4/4**，每套退出 0，0 条告警 |
| `LOCKDEP=1 SMP=1` 双架构构建 | — | **2/2**，每套退出 0，0 条告警 |
| 双架构双核原盘 `basic`，musl / glibc | 4 组各 102/102 | **4 组各 102/102**，退出 0 |
| `test_smp_scale.sh`，双架构各跑 2、4、8 核，每种三轮 | 18/18 | **18/18**，退出 0 |
| `test_ext4.sh`，宿主探针启用 lockdep | — | **两个原盘均通过**，退出 0。原盘 `/glibc/basic/brk` 的 RV64 56,472 字节和 LA64 59,712 字节均与 `debugfs` 一致 |
| `test_page_cache_reclaim.sh` | RV64 四核 / 128 MiB，回收 280 页 | **RV64 双核 / 128 MiB 回收 280 页，LA64 双核 / 256 MiB 回收 312 页**，均退出 0 |

开启 lockdep 的内核回归中，锁序违规和内核 panic 均为 0。LA64 回收专项使用 256 MiB，覆盖平台启动时采用的 255 MiB 物理内存上限。

#### 2025 初赛核心组双核对照

使用 macOS 原生 QEMU 11.1.3、1 GiB、2025 官方 EXT4 原盘及仓库固定的判分器，串行执行 `run_official_matrix.py --legacy-image --strict --timeout 240`。内核以默认功能集加 `SMP=1` 构建。双架构双库 **32/32** 组正常完成，内核 panic 为 **0**。

箭头左侧是已有实测基线。双核的 `basic`、`lmbench` 取自 PR-40，`iozone` 取自 PR-39，`busybox`、`lua`、`iperf` 取自 PR-37。`libctest`、`netperf` 采用 PR-37 的单核得分作为历史参考。

| 测试组 | RV64 musl | RV64 glibc | LA64 musl | LA64 glibc |
|---|---:|---:|---:|---:|
| `basic` | 102/102 → 102/102 | 102/102 → 102/102 | 102/102 → 102/102 | 102/102 → 102/102 |
| `busybox` | 54/55 → 54/55 | 54/55 → 54/55 | 54/55 → 54/55 | 54/55 → 54/55 |
| `lua` | 9/9 → 9/9 | 9/9 → 9/9 | 9/9 → 9/9 | 9/9 → 9/9 |
| `libctest` | 217/220 → 217/220 | 179/220 → 179/220 | 217/220 → 217/220 | 179/220 → 179/220 |
| `iozone`（20 项总分） | 28.68 → 28.97 | 29.06 → 29.00 | 33.19 → 32.99 | 33.71 → 33.26 |
| `lmbench`（宿主耗时 / `ENOUGH`） | 112.09 s / 50,000 µs → 53.96 s / 5,000 µs | 51.80 s / 5,000 µs → 51.21 s / 5,000 µs | 51.10 s / 5,000 µs → 51.20 s / 5,000 µs | 51.69 s / 5,000 µs → 53.69 s / 5,000 µs |
| `iperf` | 6/6 → 6/6 | 6/6 → 6/6 | 6/6 → 6/6 | 6/6 → 6/6 |
| `netperf` | 5/5 → 5/5 | 5/5 → 5/5 | 5/5 → 5/5 | 5/5 → 5/5 |

RV64 musl 的 `lmbench` 两次使用了不同的自动校准采样长度。

#### 2025 初赛核心组四核实测

四核沿用双核的镜像、判分器、内核和超时配置。双架构双库 **32/32** 组正常退出，内核 panic 为 **0**。网络组分数来自串口的子项判定。

| 测试组 | RV64 musl | RV64 glibc | LA64 musl | LA64 glibc |
|---|---:|---:|---:|---:|
| `basic` | 102/102 | 102/102 | 102/102 | 102/102 |
| `busybox` | 54/55 | 54/55 | 54/55 | 54/55 |
| `lua` | 9/9 | 9/9 | 9/9 | 9/9 |
| `libctest` | 217/220 | 178/220 | 217/220 | 179/220 |
| `iozone`（20 项总分） | 32.33 | 32.91 | 35.09 | 35.54 |
| `lmbench`（宿主耗时 / `ENOUGH`） | 114.50 s / 50,000 µs | 57.31 s / 5,000 µs | 49.88 s / 5,000 µs | 50.94 s / 5,000 µs |
| `iperf` | 6/6 | 6/6 | 6/6 | 0/6 |
| `netperf` | 5/5 | 5/5 | 5/5 | 5/5 |

RV64 四核 `libctest-glibc` 的动态 `strtod_simple` 报告 NaN 往返检查失败。LA64 四核 `iperf-glibc` 的服务端守护进程启动返回 `Bad file descriptor`，六个客户端子项随即收到 `Connection refused`。该组脚本仍以 0 退出，故执行器状态为 `complete`。

两个组分别用 PR-40 归档内核对照一次，再用同一份 PR-41 四核验收内核单组复测一次。两次均使用同一原盘、四核、1 GiB 和每组 60 s 宿主超时。全量验收的首轮数据保留在上表。

| 四核异常组 | PR-40 对照 | PR-41 首轮 | PR-41 单组复测 |
|---|---:|---:|---:|
| RV64 `libctest-glibc` | 179/220 | 178/220 | 179/220 |
| LA64 `iperf-glibc` | 6/6 | 0/6 | 6/6 |

两处首轮失败在一次定向复测中均未复现，发生条件尚未确认。

原始记录位于 `~/oscomp-work/pr41.lnPhUW`。`acceptance-status` 记录各命令退出码，`run.meta.json` 记录原盘与内核 SHA-256，`matrix.json` 和各组串口日志保留组状态、子项得分及耗时。

### PR-42 四核偶发故障与 LTP ABI

#### 四核故障定位

- **RV64 `strtod_simple`**。PR-41 的用户态 trap 只保存通用寄存器。计时器抢占或主动让权后，另一个线程能改写同一套硬件 FP 寄存器。相邻两次进入用户态还可能在不同 CPU 上执行。`test_exec_entry.sh` 的定向探针在 PR-41 内核上报告父线程让权后 FP 寄存器或 `fcsr` 改变。修订后，每次用户态 trap 都保存和恢复 32 个 FP 寄存器及 `fcsr`，信号帧也携带这部分状态。带 FP 干扰任务的原盘定向试验中，基线完成 98 次 `strtod_simple`，其中 27 次测例明确报告失败。修订内核在同一宿主限时内完成 123 次，未报告该测例的失败。两轮整组均触发 180 s 宿主限时。
- **LA64 `iperf-glibc` 守护进程**。四核冷启动探针在 PR-41 归档内核复现 `EBADF`。系统调用追踪记录 `openat(AT_FDCWD, …)` 先返回 `EFAULT`，随后 `close(-1)` 返回 `EBADF`。缺页追踪复现了在安装文件后备页时进程锁忙，旧的 try-lock 路径把临时竞争当成无效地址。路径字符串复制现在在子系统加锁前完成，并等待进程锁后重新校验地址空间。冷启动探针在归档内核上失败 1/80 次，在带缺页追踪的旧路径上失败 3/350 次，在修订内核上失败 0/350 次。三组使用同一份本地派生测试盘。

#### LTP 失败归类与改动

| 模块 | 基线测例与行为 | PR-42 改动或剩余边界 |
|---|---|---|
| 进程启动 | `execveat01/02` 的 `AT_EMPTY_PATH` 统一失败 | 从已打开的 inode 执行 ELF，检查执行权限、无效 fd 和符号链接规则，并保留成功 `exec` 写入的入口寄存器。按 fd 启动的脚本依赖可见路径。`execveat03` 仍受原盘设备检测限制。 |
| 内存映射 | `madvise01` 的共享 tmpfs 映射收到 `EOPNOTSUPP` | `MADV_REMOVE` 复用打洞接口，释放可回收整页，并就地清零仍有共享别名的页。EXT4 原生打洞仍由它的现有能力决定。 |
| futex 与线程状态 | `futex_wait03` 和 `futex_wake02` 轮询 `/proc` 中的睡眠状态，原先取整个线程组的聚合状态 | `/proc/<pid>/stat` 和 `task/<tid>/stat` 报告所选线程状态。`futex_cmp_requeue01` 的非法超时边界见 PR-38。 |
| 描述符与权限 | `dup204` 比较复制前后的 inode，`fcntl37` 检查放弃 `CAP_SYS_RESOURCE` 后扩容上限 | 每条匿名管道分配独立 inode 并由两端共享，`F_SETPIPE_SZ` 按有效能力判定。文件锁、目录通知与 `CLONE_FILES` 的剩余失败另有对应测例。 |
| 调度与信号 | `sched_setscheduler01` 的坏参数指针被不存在的 PID 掩盖 | 设置调度参数时先读取用户参数。RV64 信号帧增加 FP 状态编解码，剩余信号测例依原盘日志追踪。 |

网络 ABI 的 lockdep 验证还覆盖了 `accept`。描述符容量检查移至监听套接字与网络锁之外，消除进入进程锁时的反向加锁。

在原盘副本上将清单缩至 21 项做单核定向对照，单例限时和判分口径沿用原配置。RV64 musl、RV64 glibc、LA64 musl、LA64 glibc 的退出码 0 数分别为 **10→19、9→19、11→19、11→19**。四组的 `execveat01/02`、`madvise01`、`futex_wait03`、`futex_wake02`、`fcntl37`、`fcntl37_64`、`sched_setscheduler01` 均转为通过，已通过用例没有转为失败。`futex_wait05` 仍受测试时间边界影响，`execve05` 的定向复测仍未通过。

#### 2025 官方原盘 LTP 全量验收

QEMU 11.1.3，1 核、1 GiB。使用本地 PR-41 归档内核的同原盘复测作基线，镜像、QEMU、测试顺序及判分器版本一致。PR-42 串行运行 `run_official_matrix.py … ltp --legacy-image --timeout 240 --strict`。四组各执行 1,394 项，全部正常结束，内核 panic 为 0。逐例对比，PR-41 已通过的测例全部仍通过。

| 平台 | 退出码 0（净增） | `Summary.passed`（净增） | PR-42 耗时 |
|---|---:|---:|---:|
| RV64 musl | 730 → **741（+11）** | 3,747 → **3,767（+20）** | 90.31 s |
| RV64 glibc | 742 → **751（+9）** | 3,751 → **3,774（+23）** | 99.33 s |
| LA64 musl | 736 → **746（+10）** | 3,748 → **3,759（+11）** | 64.68 s |
| LA64 glibc | 744 → **755（+11）** | 3,782 → **3,804（+22）** | 70.07 s |

#### 构建与专项回归

- 双架构单核、`SMP=1` 以及 `SMP=1 LOCKDEP=1` 共六套内核构建成功，均为 0 条告警。宿主机八个 crate 单测 **55/55**，`hx-sync --features lockdep` **22/22**。
- 双架构四核 lockdep 内核通过 `test_exec_entry.sh`、`test_vfs_abi.sh`、`test_pipe_wait.sh`，双架构单核通过 `test_net_abi.sh --virtio`。RV64 另外通过 `test_mmap_vma.sh`、`test_fork_cow.sh`、`test_overlay_fs.sh`。11 项专项的串口中没有内核 panic 或 lockdep 违规。
- 四核正式内核串行完成双架构双库的 `basic`、`busybox`、`libctest`、`iperf`、`netperf`，共 **20/20** 组正常结束。`basic` 各 **102/102**，`busybox` 各 **54/55**，`libctest` musl 各 **217/220**、glibc 各 **179/220**，`iperf` 各 **6/6**，`netperf` 各 **5/5**。PR-41 首轮的 RV64 `libctest-glibc` 与 LA64 `iperf-glibc` 两组分别恢复至 **179/220** 与 **6/6**。早期并行运行的 `iozone` 分数低于 PR-41，最终串行验收用于比较 ABI 功能得分。

四核故障的原始对照、FP 干扰与冷启动探针在 `~/oscomp-work/pr42.QvGqUD`。最终源码的构建、专项和原盘记录在 `~/oscomp-work/pr42-serial.EGpTT1`，其中 `status` 记录退出码，`kernels.sha256` 记录内核摘要，`case-summary.txt` 保留逐例差异。

### PR-48 双架构低内存回收（2026-12-12）

`5ac302f3` 上的 **32,000 页上限确实使 LA64 压力不足**。未修改探针时 RV64 回收 1,091 页，LA64 在回收增长断言处失败。只加诊断后，LA64 写满预算仍比低水位多 23,090 个空闲帧。分批施压后双架构共 6/6 通过。RV64 fork OOM 回归当时阻塞整体验收，已在下方 PR-48b 复测通过。

Linux 容器，QEMU 10.0.2，动态页缓存，四核。RV64 用 128 MiB、Rust nightly-2022-08-05、GCC 12.2.0 / glibc 2.36、`adaptive`。LA64 用 256 MiB、Rust 1.98.1、Zig 0.15.2 / musl、`lru`。`LA64_CC` 指向执行 `zig cc -target loongarch64-linux-musl "$@"` 的脚本。两端均静态链接 pthread。

| 阶段 | 架构 | 预热空闲帧 | min / low | 预算 / 实触页 | 压力后空闲帧 | 回收增量（页） | 容量（页） | 通过 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| 仅加诊断 | RV64 | 27,258 | 603 / 1,811 | 25,703 / 25,703 | 1,811 | 1,098 | 15,095 → 256 | 1/1 |
| 仅加诊断 | LA64 | 59,929 | 1,254 / 3,763 | 32,000 / 32,000 | 26,853 | 0 | 16,384 → 16,384 | 0/1 |
| 最终 1–3 轮 | RV64 | 27,260 | 603 / 1,811 | 26,401 / 24,832 | 1,816 | 231 | 15,095 → 276 | 3/3 |
| 最终 1–3 轮 | LA64 | 59,929 | 1,254 / 3,763 | 58,419 / 54,528 | 3,768 | 200 | 16,384 → 266 | 3/3 |

每架构三次独立启动的表内读数相同。六轮均有 `page-cache-reclaim-ok` 和 `Idle process exit with exit_code 0`，脚本退出码均为 0，无 panic 或超时。`direct_reclaims` 累计淘汰的页数，回收后空闲帧可以回升至低水位以上。探针每批最多写 256 页，每批后重读统计，为下一批、页表和元数据、最低水位以上的余量各留一批空间。另用临时副本限制预算为 257 页，实触 257 页后报 `budget-exhausted`，原断言失败，脚本退出码为 1。

```bash
logs=$(mktemp -d)
for n in 1 2 3; do
    ARCH=riscv64 QEMU_MEM=128M QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$logs/final-rv-$n.log"
    ARCH=loongarch64 QEMU_MEM=256M QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$logs/final-la-$n.log"
done
WORK="$logs/fork-final" bash tools/oscomp/test_fork_cow.sh
```

本机归档在 `.logs/pr48-5ac302f3/runs/`，原版、仅加诊断和最终串口分别为 `baseline-*.log`、`diagnostic-*.log`、`final-*.log`。同名 `.build` 和 `.rc` 记录构建及脚本退出码。

#### 独立内核修复项（本次未改内核）

- **fork 内存不足回滚**。RV64 默认单核 128 MiB，工作副本 4 次和干净的 `5ac302f3` 1 次均在 `fork-cow-isolation-ok` 后耗尽帧。`fork-final.trace` 和 `fork-pristine.trace` 指向 `MemorySet::fork`（`memory_set.rs:625`）的 `data_frames.insert`。BTreeMap 节点分配 368 字节失败，触发 `heap_allocator.rs:88` panic。建议让子映射元数据分配失败可返回 `ENOMEM`，回滚已建子映射。验收需两次失败后父页仍可读写，释放压力后再次 fork 成功，出现 `fork-cow-oom-ok`、`fork-cow-test-ok` 并正常退出。本次均未达到。
- **并发 openat 重复分配描述符**。RV64 试跑在预热前偶发 `worker pread` 返回 `EBADF`。同步四线程打开文件后，在任何关闭前记录到 `4 4 4 3`（`fd-diagnostic-rv-1.log`）。`sys_openat` 选槽与安装分两次加锁，中间槽位仍为空。建议选槽时预留并在错误路径释放，验证同时存活的描述符互异且可独立关闭。探针改由主线程预先分别打开文件，同步复测得到 `3 4 5 6`（`fd-preopen-rv-1.log`），保留四线程并发读取和数据校验。

### PR-48b 用户内存耗尽时为内核堆保留页帧（2026-12-12）

在 `82de9bcc` 上复现了上述 fork OOM panic。修复后，普通单页和连续页分配原子检查并扣减空闲帧，至少留下 `wmark_min` 帧供 SLUB 和内核堆使用。保留区有限，不能保证任意大小或连续性的堆分配都成功。

沿用 PR-48 的环境和命令，未改测试探针。以下正式回归均正常退出，无 panic 或超时。

| 回归 | 结果 |
|---|---|
| RV64 单核 128 MiB，`test_fork_cow.sh` | 3/3。普通分配在剩余 606 帧时被拒绝。两次受压 fork 均返回 `ENOMEM`，父页可读写，释放压力后再次 fork 成功。三轮均有 `fork-cow-isolation-ok`、`fork-cow-oom-ok`、`fork-cow-test-ok` |
| 四核 `test_page_cache_reclaim.sh` | RV64 3/3，每轮回收 230–231 页。LA64 3/3，每轮回收 200 页 |
| RV64 `test_mmap_vma.sh` 与宿主单测 | `mmap-vma-test-ok`，Buddy 7/7、SLUB 4/4、八个 crate 55/55 |

另在临时内核副本验证边界。RV64 在保留线上方仅剩一页时拒绝普通两页请求，允许最后一页普通分配。到达水位后 SLUB 仍能取一页，内核堆仍能取连续三页。释放后空闲帧数恢复至初值。双架构各做 64 轮四核同时争抢最后一页，每轮仅一次成功。本机日志和临时测试代码在 `.logs/pr48b-82de9bcc/runs/`。

### PR-49 双架构内存基线（2026-12-12）

内核 `bc9795a5`，工作区探针原样复制到 `tools/oscomp/tests/mem_bench.c`（SHA-256 `1f000bffbab3eff8a697ddc8593fa8e891612561f70f8d235045a6f975523ecd`）。在 i9-14900HX 的 WSL2 Linux 容器内用 QEMU 10.0.2 串行运行。两端均为 release、动态页缓存 `lru`、关闭 LOCKDEP，单核 `SMP=0`，四核 `SMP=1`。探针用 `-O2 -static -pthread`。

| 架构 | QEMU 内存 | Rust | 用户态编译器 / libc |
|---|---:|---|---|
| RV64 | 1 GiB | nightly-2022-08-05 | riscv64-linux-gnu-gcc 12.2.0 / glibc 2.36 |
| LA64 | 256 MiB | 1.98.1 | Zig 0.15.2 / musl 1.2.5 |

在仓库根目录复跑。脚本默认查找 `riscv64-linux-gnu-gcc` 和 `loongarch64-linux-gnu-gcc`，可用 `RV64_CC`、`LA64_CC` 指定可执行文件。本次 LA64 使用以下 Zig 包装脚本。宿主机需要 Python 3、`mkfs.ext4` 和 GNU `timeout`，`QEMU_TIMEOUT` 默认 90 秒。

```bash
export LA64_CC="$(mktemp)"
printf '%s\n' '#!/bin/sh' 'exec zig cc -target loongarch64-linux-musl "$@"' > "$LA64_CC"
chmod +x "$LA64_CC"
bash -n tools/oscomp/test_mem_bench.sh
QEMU_MEM=1G bash tools/oscomp/test_mem_bench.sh riscv64 1 /tmp/mm-rv1.log
QEMU_MEM=1G bash tools/oscomp/test_mem_bench.sh riscv64 4 /tmp/mm-rv4.log
QEMU_MEM=256M bash tools/oscomp/test_mem_bench.sh loongarch64 1 /tmp/mm-la1.log
QEMU_MEM=256M bash tools/oscomp/test_mem_bench.sh loongarch64 4 /tmp/mm-la4.log
```

每列是一次独立冷启动。平铺盘的 `oscomp_runner` 内置 shell 会忽略参数和子进程退出码，临时盘上的 `run_bench` 用 `execl` 执行 `./mem_bench --size-mb 16 --rounds 5 --threads N` 并用 `waitpid` 检查退出状态。N 等于核数，表中为探针内部 5 轮的汇总值。吞吐量保留 CSV 的 `MB/s` 标签，探针按 1 MiB = 1,048,576 字节计算。

| 负载 / 指标 | 单位 | RV64 1 核 | RV64 4 核 | LA64 1 核 | LA64 4 核 |
|---|---|---:|---:|---:|---:|
| anon / fault_latency | ns/page | 17349.91 | 16961.94 | 14034.74 | 13908.94 |
| anon / unmap_latency | ns/page | 1689.24 | 1844.30 | 4841.05 | 4522.77 |
| anon / throughput | MB/s | 205.08 | 207.62 | 206.75 | 211.71 |
| vma / map_touch_latency | ns/vma | 30126.76 | 29706.37 | 30267.94 | 27614.02 |
| vma / unmap_latency | ns/vma | 27206.72 | 27300.55 | 24763.96 | 24223.14 |
| mprotect / call_latency | ns/call | 22029.69 | 23022.11 | 23090.54 | 21954.34 |
| mprotect / page_latency | ns/page | 5507.42 | 5755.53 | 5772.63 | 5488.59 |
| brk / grow_fault_latency | ns/page | 17230.48 | 16119.76 | SKIP | SKIP |
| brk / shrink_latency | ns/page | 1657.57 | 1693.75 | SKIP | SKIP |
| cow / ro_scan_latency | ns/page | 169.14 | 193.64 | 352.49 | 328.59 |
| cow / cow_write_latency | ns/page | 18258.36 | 23776.87 | 17525.63 | 15420.80 |
| cow / cow_throughput | MB/s | 213.94 | 164.29 | 222.89 | 253.31 |
| mt / agg_throughput | MB/s | 199.55 | 279.78 | 203.16 | 343.97 |
| mt / eff_page_time | ns/page | 19575.19 | 13962.06 | 19227.57 | 11356.42 |

四组均通过，探针与内核退出码均为 0，无 panic 或超时，两次四核启动各确认 4 个不同的 hart 上线。LA64 的 musl 对非零 `sbrk` 增量直接返回 `ENOMEM`，两份日志均明确打印 `skipping brk`。本机原始串口日志在 `.logs/pr49-bc9795a5/runs/mm-{rv1,rv4,la1,la4}.log`，同目录有 `logs.sha256`、构建输出和校验样本。单次启动无法估计启动间波动。

PR-50 和 PR-51 各自保存改动前后同配置内核，固定该 PR 的新版探针、交叉编译器和 libc，再交替指定 `KERNEL`。脚本跳过内核构建，仍从当前仓库构建 runner 和探针。下面以 RV64 单核的一对独立日志为例，LA64 换用对应镜像、`loongarch64` 和 `256M`。四核镜像需启用 SMP。仅在同架构、同配置内比较。

```bash
KERNEL=/tmp/before-rv QEMU_MEM=1G bash tools/oscomp/test_mem_bench.sh riscv64 1 /tmp/before-rv1-1.log
KERNEL=/tmp/after-rv  QEMU_MEM=1G bash tools/oscomp/test_mem_bench.sh riscv64 1 /tmp/after-rv1-1.log
```

### PR-52 复测 PR-51 的 fork 游标复用（2026-12-12）

**对照。** `9fabaa3b` 合并了 PR-49～51。复用 `.logs/pr51-bc9795a5/kernels/{before,after}-{la1,rv4,la4}`。A（before）已含 PR-50 的 `intersecting`，B（after）只在 `VmaSpace::fork_child` 和 `write_protect_private` 中把逐页 `covering` 改为段内复用。对 `vma.rs` 逐步核验，`bc9795a5` 加归档 `original/worktree.patch` 得到 `original/vma.rs`，再应用 `pr51.patch` 的内核部分得到当前文件。7 个源文件、73 项归档产物及两组镜像清单的 SHA-256 全部匹配。

**历史样本。** 在副本中复算 PR-51 的 40 次正式启动，排除两次 `pre`，76 组统计与原 `summary.csv` 一致。下表每项 5 对，均为 AB 顺序，单独列示。所有表格中，变化为 `100 × (median(B) / median(A) − 1)`，逐对变化为 `100 × (Bᵢ / Aᵢ − 1)`。正值表示变慢，快慢次数按逐对符号计数。

| 历史指标 | A 中位数（范围） | B 中位数（范围） | 变化 | B 更快 / 更慢（对） | 逐对变化（%，第 1～5 对） |
|---|---:|---:|---:|---:|---|
| LA64 单核连续 fork（µs） | 2095.23（2084.22–2172.32） | 2040.60（1964.35–2275.75） | -2.61% | 4 / 1 | -5.29, -5.28, -2.10, -7.82, +9.19 |
| RV64 四核匿名 unmap（ns/page） | 1607.29（1581.25–1686.95） | 1707.30（1625.01–1794.06） | +6.22% | 1 / 4 | +6.57, +6.98, +13.46, -3.49, +0.73 |
| LA64 四核 advise_512（ns/call） | 10962.03（10524.52–12481.17） | 11625.14（11005.52–12011.96） | +6.05% | 2 / 3 | +9.58, -8.60, +12.16, +7.03, -1.67 |

**复现条件。** 在 WSL2 Linux 容器内从 `git archive 9fabaa3b` 展开独立副本，另行复制本机 `.logs/pr51-bc9795a5/` 到副本同一路径。沿用 PR-49 的宿主、QEMU 10.0.2、Rust 和用户态工具链。两组均为 release、动态 LRU、`LOCKDEP=0`，仅四核启用 SMP。每配置预定 10 对，奇数对 AB、偶数对 BA，串行启动。每次新建 EXT4 盘并启动独立 QEMU，探针内部 5 轮只计一个样本。按 PR-49 配好 `LA64_CC` 后，从仓库根目录运行：

```bash
set -e
archive="$PWD/.logs/pr51-bc9795a5"
sha256sum -c "$archive/source.sha256"
(cd "$archive" && sha256sum -c artifacts.sha256)
out=$(mktemp -d)
for cfg in la1 rv4 la4; do
    case $cfg in
        la1) arch=loongarch64 cores=1 mem=256M cpus=2 ;;
        rv4) arch=riscv64     cores=4 mem=1G   cpus=2,4,6,8 ;;
        la4) arch=loongarch64 cores=4 mem=256M cpus=2,4,6,8 ;;
    esac
    for i in {1..10}; do
        order="before after"
        if (( i % 2 == 0 )); then order="after before"; fi
        for v in $order; do
            image="$archive/kernels/$v-$cfg"
            log="$out/$cfg-r$i-$v.log"
            KERNEL="$image" LOCKDEP=0 QEMU_MEM="$mem" taskset -c "$cpus" \
                bash tools/oscomp/test_mem_bench.sh "$arch" "$cores" "$log"
        done
    done
done
```

**新增样本。** 下表为每组 10 次启动的中位数（最小值–最大值）。fork 取父进程 `fork_return_us`（µs），匿名 unmap 取 `anon_fault_unmap.unmap_latency`（ns/page），advise 取 `advise_512.call_latency`（ns/call）。中位数取排序后第 5、6 个值的均值。

| 配置与指标 | A | B | 变化 | B 更快 / 更慢（对） |
|---|---:|---:|---:|---:|
| la1 连续 fork | 2149.80（2038.37–2354.39） | 2071.045（1978.51–2190.15） | -3.66% | 9 / 1 |
| la1 分散 fork | 2489.495（2390.38–2647.46） | 2127.725（2081.01–2293.87） | -14.53% | 10 / 0 |
| rv4 连续 fork | 3568.43（3412.88–3780.44） | 2972.25（2827.96–3261.64） | -16.71% | 10 / 0 |
| rv4 分散 fork | 3845.06（3757.48–3940.70） | 3084.14（2949.56–3183.38） | -19.79% | 10 / 0 |
| rv4 匿名 unmap | 1647.415（1603.09–1712.51） | 1656.76（1590.45–1794.94） | +0.57% | 5 / 5 |
| la4 连续 fork | 2270.79（2161.63–2526.40） | 1959.38（1839.82–2044.60） | -13.71% | 10 / 0 |
| la4 分散 fork | 2620.62（2519.76–2697.02） | 2013.625（1935.09–2190.36） | -23.16% | 10 / 0 |
| la4 advise_512 | 11024.205（10594.11–12379.72） | 11945.575（11134.27–12719.75） | +8.36% | 1 / 9 |

| 逐对变化（%） | 第 1～5 对 | 第 6～10 对 |
|---|---|---|
| la1 连续 fork | -4.09, -5.15, -11.79, -8.65, -6.16 | -0.69, +7.45, -6.30, -1.63, -2.40 |
| la1 分散 fork | -19.71, -13.50, -19.71, -18.54, -12.56 | -10.48, -13.35, -15.06, -14.22, -4.38 |
| rv4 连续 fork | -16.39, -21.01, -17.61, -11.88, -18.03 | -18.34, -14.26, -22.82, -7.93, -10.32 |
| rv4 分散 fork | -23.62, -22.92, -22.10, -24.05, -19.65 | -18.83, -18.20, -18.20, -19.69, -15.28 |
| rv4 匿名 unmap | -3.63, +2.70, +8.60, +3.49, +9.33 | -2.71, -1.91, -1.08, -3.40, +0.67 |
| la4 连续 fork | -5.41, -11.55, -23.49, -16.12, -12.73 | -16.10, -12.22, -17.74, -15.04, -11.52 |
| la4 分散 fork | -16.68, -23.42, -26.92, -22.81, -18.73 | -22.21, -26.22, -24.33, -22.85, -21.56 |
| la4 advise_512 | +4.34, +5.73, -2.20, +11.17, +6.04 | +11.45, +5.10, +12.23, +8.22, +11.19 |

**判断与建议。**

- 连续 fork 在 16 MiB 中触及 4096 页。la1 有 9 对更快，但中位数只降低 3.66%，仍未达到 10% 目标。rv4 和 la4 分别降低 16.71% 和 13.71%。分散 fork 在 256 段各触及 16 页，三种配置各 10 对全部更快，降幅 14.53%～23.16%。两种布局分别评价，计时均包含父进程返回前的调度等待。
- 四核优先定位门槛为中位数变慢超过 5% 且至少 8/10 对变慢。**la4 的 advise_512 达到门槛**，AB 顺序 4/5 对变慢，BA 顺序 5/5 对变慢。rv4 匿名 unmap 两个方向各 5 对，未复现稳定回退。两项计时区间均不直接调用 fork，现有结果无法确定因果。建议保留当前实现，优先在 la4 单独运行探针的 `--only advise`，与全套负载对照，再决定是否调整游标实现。
- 另有两项非预设指标也达到门槛，建议独立复核。rv4 的 `cow_fault.ro_scan_latency` 增加 12.65%（9/10 对变慢），la4 的 `advise_4096.call_latency` 增加 5.24%（8/10 对变慢）。两项均为探索性发现。

**校验与留档。** 新增 60/60 次脚本、探针和内核正常退出，30 对顺序完整，无重复、缺失、重试、panic 或超时。逐份用 `check_log` 校验 CSV、单位和退出标记，RV64 每份 20 项，LA64 每份 18 项（musl 的 brk 为 SKIP）。四核均有 hart 0～3 上线，单核镜像没有 SMP 上线行，按 `-smp 1`、`threads=1` 和镜像核对。临时删掉连续 fork 指标、改错单位、模拟非零退出、删去一个上线核的样本均被拒绝。每配置的探针、启动器和 runner 二进制摘要分别一致。本次未跑实体硬件、LOCKDEP 并发或独立 mmap/CoW/OOM 回归。

本机 `.logs/pr52-9fabaa3b/` 下，`runs/` 按配置、对号和版本保存串口、脚本输出、QEMU 命令、CPU 亲和性及二进制摘要。`order.txt`、`status.txt`、`runs.sha256` 记录顺序、返回码和校验和，`environment.txt`、`kernels.sha256`、`vma.diff` 记录环境与对照。`history.csv` 与 `summary.csv` 分列历史和新增结果，含所有指标的范围、逐对变化和方向计数。

### PR-53 双架构 mmap、fork CoW 和 OOM 回归（2026-12-12）

基于 `9fabaa3b`，内核未改。在 WSL2 Linux 容器文件系统内串行运行 QEMU 10.0.2，单核、release、默认 LRU、未启用 SMP 或 LOCKDEP。用户态为 Rust `no_std`，不链接 libc；RV64 用 `nightly-2022-08-05`，LA64 用 `1.98.1`。修改前用 `bash -x` 实测：两个脚本传 `ARCH=loongarch64` 或 `ARCH=invalid` 均返回 0，实际使用 RV64 用户程序、`kernel-rv`、OpenSBI 和 VirtIO MMIO，不能作为 LA64 通过的证据。

修改后按 [开发指南](DEVELOPMENT.md#双架构-mmap-与-fork-回归) 运行四组正式回归，fork 均设 `FORK_BENCH_ONLY=0`。核对 ELF、QEMU 命令和客机输出的编译目标，四组均正常关机（`Idle process exit with exit_code 0`），无 panic、内核故障或超时。

| 客机 / 块设备 | mmap / VMA | fork CoW / OOM | 退出清零 |
|---|---|---|---|
| `riscv64` / MMIO | 256 MiB，通过 | 128 MiB，通过，首次拒绝分配 `free=605 reserve=606` | 两项通过，`child_tid` 在 `a4` |
| `loongarch64` / PCI | 256 MiB，通过 | 256 MiB，通过，首次拒绝分配 `free=1254 reserve=1254` | 两项通过，`child_tid` 在 `$a3` |

两端均有 `mmap-vma-test-ok`、`fork-cow-isolation-ok`、`fork-cow-oom-ok`、`fork-cow-test-ok`。`mmap-vma-clear-tid-ok` 表示私有文件映射上的非零值清为 0，另一映射仍读到 `B`；`fork-cow-clear-tid-ok` 表示父线程读到栈上哨兵从 1 变为 0。受压时连续两次 fork 返回 `-ENOMEM`，父页仍可读写，释放压力后再次 fork 成功。

补测：不设 `ARCH` 的两个入口均按 RV64 默认内存通过；双架构同时指定 `KERNEL` 和 `USER_BIN_DIR` 的四组通过，未调用 make 或 cargo。仅性能模式另测 2/2 通过，不计作隔离或 OOM 验收。两个脚本传 `ARCH=invalid` 均在构建前返回 1；LA64 预编译入口设 `QEMU_MEM=320M QEMU_TIMEOUT=0.01` 时均捕获状态 124 并返回 1。

本机 `.logs/pr53-9fabaa3b/` 的 `before-*` 为修改前实测，`final/` 为最终源码的独立串口、构建输出和命令跟踪。`final/status.txt`、`final/verified.txt` 记录返回码和逐份核验结果，`final/{sources,binaries}.sha256` 记录测试源码、脚本、内核、探针及 runner 摘要。本次未测实体机、SMP 或 LOCKDEP。

### PR-54 按叶页表分组回收（2026-12-12）

**对照条件。** A 从 `9fabaa3b` 重建，保留 PR-52 建议沿用的 fork 游标。首版 B 用 `peekable()`，修订版 C 用一个 `Option<VirtPageNum>` 保存下一页。两版相对 A 的内核差异仅为 `PageTable::unmap_leaf` 和 `VmaSpace::unmap` 的有序遍历。三组共用工作区的 PR-53 入口和相同的新版测试程序。宿主为 i9-14900HX，QEMU 10.0.2 在 WSL2 Linux 容器文件系统内串行运行。RV64 用 nightly-2022-08-05、GCC 12.2.0、glibc 2.36，LA64 用 Rust 1.98.1、Zig 0.15.2、musl 1.2.5。性能镜像均为 release、动态 LRU、`LOCKDEP=0`，仅四核启用 SMP。

**首版复核。** A/B 各配置先跑 5 对，RV64 单核稀疏 fork 变慢 10.33%，四核连续和分散 fork 也出现回退。全部补到 10 对后，单核稀疏 fork 变化收窄至 +0.56%。四核连续 fork 由 2959.15 增至 5106.52 µs（+72.57%），分散 fork 由 3088.27 增至 5234.27 µs（+69.49%），两项均为 10/10 对变慢。尽管 B 的整体释放延迟降低 28.58%～85.32%，仍淘汰 B。

另用临时启动器给同一探针传 `--only fork`，RV64 四核单独对照 A/B 和 A/C 各 5 对。连续、分散 fork 相对各自配对基线的变化分别为 B +77.21%、+71.96%，C -6.07%、-3.67%。计时在父进程从 fork 返回时结束，早于本轮的 `munmap`。独立复测确认了镜像间差异，尚无法确定首版回退的底层原因。未修改 fork 或调度逻辑。下表只比较 A 与 C。

**正确性。** 原内核和候选均通过下表各项。单页、对齐的 512 页、513 页末组、跨三张叶表的稀疏区间均验证重新映射读零。稀疏用例在两端叶表各留一个哨兵，撤销和重建中间区间后值均不变。`mremap` 缩小后可重用尾部，同表固定替换保留迁入的 A、C，源区空洞对应的目的页由 X 变为零。旧数据帧和页表帧仍由 `MemorySet` 持有至 TLB 刷新完成。

| 检查 | A | C | 核验内容 |
|---|---:|---:|---|
| 宿主 `hx-mm-types` | 8/8 | 8/8 | 同表留一页回收 0，删除末页回收 1，清空最后一张叶表时连同中间表回收 2，重复检查均为 0 |
| 双架构单核 mmap、CoW / OOM | 4/4 | 4/4 | `mmap-vma-leaf-unmap-ok`、隔离、退出清零、OOM 及正常退出 |
| 四核页缓存回收 | 2/2 | 2/2 | RV64 128 MiB、LA64 256 MiB，直接回收分别为 231、200 |
| 双架构 LOCKDEP | 18/18 | 18/18 | 2、4、8 核各 3 次，核数、进程、线程、跨核 TLB、文件缺页及组退出 |

从源码提取 VPN 循环及 `indexes()` 在宿主模型中记录调用。空集、单页、满表、513 页、稀疏、顶层目录不同而中间索引相同、4096 页共 7 组，C 的逐页清除、刷新记录、退休帧顺序与预期一致。对齐 512 页和 4096 页的判空调用由 512、4096 次分别降到 1、8 次。该模型只核对调用位置和次数，正式内核无计数。

**额外帧数检查。** 双架构单核 256 MiB，在 528 个不同的 4 MiB 区间依次映射、跨两表触及 3 页、整体释放。第 16 轮起每 64 轮采样一次 `/proc/page_cache`。A 和 C 在第 144～528 轮的 7 个采样点，RV64 均为 62078 帧，LA64 均为 62105 帧，未见持续下降。这是全局空闲帧数。首批临时 C 探针把系统调用放在断言中，Zig 的 `NDEBUG` 使 LA64 跳过释放。该批已排除，以上为改用显式检查后的重跑结果。

**性能方法。** 修改前单独预跑 A，RV64 单核、四核和 LA64 单核、四核的整体释放分别为 1641.71、1708.86、4214.36、4551.04 ns/页。预跑不纳入统计。A/C 从头配对，每次重建 EXT4 盘并冷启动 QEMU，奇数对 AC、偶数对 CA，单核绑宿主 CPU 2，四核绑 2、4、6、8。RV64 用 1 GiB，LA64 用 256 MiB。每次启动的预热后 5 轮只计一个样本。整体释放取写满 16 MiB 后的 `anon_fault_unmap.unmap_latency`（ns/page），单页离散释放取 512 个单页映射先偶后奇逐个撤销的 `vma_frag_mmap.unmap_latency`（ns/vma）。

**实测结果。** A/C 共 40 对、80 次独立启动，全部正常退出。每格为 10 次的中位数（最小值–最大值），变化按 `100 × (median(C) / median(A) − 1)` 计算。正值表示延迟增加。

| 配置 | 释放 | A | C | 变化 | C 较慢 |
|---|---|---:|---:|---:|---:|
| RV64 1 核 | 整体 | 1595.185（1497.12–1687.39） | 1103.88（1057.80–1122.67） | -30.80% | 0/10 |
| RV64 1 核 | 单页 | 25270.195（24833.87–26806.80） | 25017.755（24495.98–26122.81） | -1.00% | 2/10 |
| RV64 4 核 | 整体 | 1685.05（1566.59–1762.50） | 1156.24（1109.21–1275.04） | -31.38% | 0/10 |
| RV64 4 核 | 单页 | 26716.33（25558.87–28202.34） | 26151.975（25315.94–26840.59） | -2.11% | 4/10 |
| LA64 1 核 | 整体 | 4266.055（3972.70–4533.70） | 710.65（702.38–755.31） | -83.34% | 0/10 |
| LA64 1 核 | 单页 | 23820.48（23195.19–25043.89） | 23664.31（23024.73–25753.71） | -0.66% | 6/10 |
| LA64 4 核 | 整体 | 4244.915（3895.03–4486.63） | 644.84（624.85–724.60） | -84.81% | 0/10 |
| LA64 4 核 | 单页 | 22421.915（22146.64–23145.45） | 21844.605（21372.27–24302.10） | -2.57% | 3/10 |

| 逐对变化（%） | 第 1～5 对 | 第 6～10 对 |
|---|---|---|
| rv1 整体 | -33.73, -37.31, -28.26, -25.99, -29.85 | -30.36, -26.86, -30.40, -32.50, -31.00 |
| rv1 单页 | -0.12, -0.07, +2.82, -7.67, -2.39 | -0.08, -0.75, -8.29, +0.89, -1.59 |
| rv4 整体 | -33.65, -34.11, -25.80, -24.71, -26.82 | -34.34, -26.27, -35.99, -30.86, -28.25 |
| rv4 单页 | -7.28, +0.31, -5.34, +0.62, -7.41 | -0.08, +1.31, -5.48, -0.08, +0.77 |
| la1 整体 | -82.32, -82.92, -84.45, -82.64, -82.27 | -84.25, -83.70, -81.47, -83.67, -82.99 |
| la1 单页 | +0.77, -0.52, +0.31, +4.08, -0.88 | +1.90, -3.68, +7.19, -8.06, +1.02 |
| la4 整体 | -83.90, -82.95, -84.09, -84.99, -83.61 | -84.86, -84.72, -83.70, -84.90, -85.66 |
| la4 单页 | +0.39, +7.93, -6.24, -2.28, -3.16 | -5.04, -3.50, -1.83, -3.34, +0.23 |

**建议保留 C。** 整体释放 40/40 对更快，四组中位延迟降低 30.80%～84.81%。单页离散释放的中位延迟变化为 -2.57%～-0.66%，逐对方向不一致，收益主要在一次释放同表多页。RV64 四核的连续、分散 fork 分别变化 -1.10%、-0.52%。76 组指标中没有中位数恶化超过 5% 且至少 8/10 对变差的项目。LA64 单核 `advise_512` 增加 4.02%、RV64 单核分散 fork 增加 3.57%，各 8/10 对变慢，建议跟踪。LA64 四核 `advise_512` 本次下降 4.39%，本对照无法解释 PR-52 的历史差异。

**留档与范围。** 本机 `.logs/pr54-9fabaa3b/` 下，`AC/runs/` 和 `AC/summary.csv` 为最终对照，根目录的 `runs/` 和 `summary.csv` 为首版。两个目录均保留启动顺序、返回码、命令和探针摘要。各配置的探针、启动器与 runner 摘要在各自对照内一致。每份日志通过 `check_log`，RV64 有 20 项，LA64 有 18 项（musl 的 brk 为 SKIP）。`kernels/`、`images.sha256`、`serial.sha256`、`environment.txt`、`kernel-C.diff` 记录镜像、校验和、环境和内核差异。`A/`、`C/` 保存专项及并发日志，`pre/`、`fork/`、`drift/`、`model_*.rs` 和 `model_*.log` 保存预跑和附加核验。未测实体机。

**复现。** 在 HeXiXi 根目录按 PR-49 配置 `LA64_CC`。先设置共用的绝对输出路径 `out`。在 A、C 源码上分别设 `v=A`、`v=C`，各执行一次下面的构建和回归。A 也要带上相同的 PR-53 入口和本次新增测试。宿主测试使用 Windows stable，QEMU 全部在 Linux 内执行。

```bash
cargo +stable test --locked -p hx-mm-types
mkdir -p "$out/kernels" "$out/$v"
for cores in 1 4; do
    smp=0
    if [ "$cores" = 4 ]; then smp=1; fi
    make all SMP="$smp" LOCKDEP=0 KERNEL_OUT="$out/kernels/$v-rv$cores"
    make kernel-la SMP="$smp" LOCKDEP=0 LA_KERNEL_OUT="$out/kernels/$v-la$cores"
done
for arch in riscv64 loongarch64; do
    if [ "$arch" = riscv64 ]; then cfg=rv1; mem=128M; else cfg=la1; mem=256M; fi
    image="$out/kernels/$v-$cfg"
    ARCH="$arch" KERNEL="$image" bash tools/oscomp/test_mmap_vma.sh "$out/$v/$arch-mmap_vma.log"
    ARCH="$arch" KERNEL="$image" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$v/$arch-fork_cow.log"
    ARCH="$arch" QEMU_MEM="$mem" QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$out/$v/$arch-reclaim.log"
done
LOCKDEP=1 SMP_SCALE_CORES="2 4 8" bash tools/oscomp/test_smp_scale.sh all "$out/$v/smp"
```

保存镜像后用同一探针交替运行。每 5 对为一批。

```bash
set -e
for start in 1 6; do
  for cfg in rv1 rv4 la1 la4; do
    case $cfg in
      rv*) arch=riscv64; memory=1G ;;
      la*) arch=loongarch64; memory=256M ;;
    esac
    cores=${cfg:2}
    if [ "$cores" = 1 ]; then cpus=2; else cpus=2,4,6,8; fi
    for ((i=start; i<start+5; ++i)); do
      if ((i % 2)); then order="A C"; else order="C A"; fi
      for v in $order; do
        KERNEL="$out/kernels/$v-$cfg" LOCKDEP=0 QEMU_MEM="$memory" taskset -c "$cpus" \
          bash tools/oscomp/test_mem_bench.sh "$arch" "$cores" "$out/AC/runs/$cfg-$i-$v.log"
      done
    done
  done
done
```

### PR-55 私有匿名首读共享零页（2026-12-12）

**建议默认关闭，仅在读多写少的场景试用 `SHARED_ZERO_PAGE=1`。** 共享零页能推迟数据帧分配。本次 16 MiB 映射先读后写满时，每页都需要再次处理写缺页，内存紧张时可能在写入中途收到 SIGSEGV。本次施压前成功锁页的用例均写完。

**基线与范围。** A 是本次改动前的 `9fabaa3b` 工作区快照，包含已有 PR-53 入口和 PR-54 C 版回收逻辑。B 只叠加 PR-55 内核和构建选项。两组共用新探针和用户态测试，未改动 PR-54 路径。先用新探针在 A 上各启动一次，4096 页首读耗 4224～4230 帧，再写 64 页均耗 0 帧，确认逐页分配后才构建候选。预跑不计入正式样本。

B 在激活内核地址空间后用 `frame_alloc` 取得已清零帧，永久保留一个强引用。分配失败回到原路径。仅用户态普通读缺页、未锁定的 `VmaBacking::Anonymous` 可复用它。固定区 `MapArea`、文件、ELF、共享匿名、首写、执行及内核预填充沿用原路径。写入和锁页共用 `make_writable`、重映射及单页 TLB 刷新，刷新后才释放旧引用。只读权限仍由 VMA 限制。

**测量。** i9-14900HX，WSL2 Linux 容器文件系统，QEMU 10.0.2，release、动态 LRU、`LOCKDEP=0`。RV64 用 1 GiB、nightly-2022-08-05、GCC 12.2.0 / glibc 2.36，LA64 用 256 MiB、Rust 1.98.1、Zig 0.15.2 / musl 1.2.5，brk 为 SKIP。单核绑定宿主 CPU 2，四核绑定 2、4、6、8。每个子项独立映射 16 MiB，按 4 KiB 步长测每页首字节。稀疏写每 64 页写一页，再复核 64 个写入值和 4032 个零。每次冷启动预热 1 轮、正式 5 轮取均值。每配置先跑 5 对，奇数 AB、偶数 BA。若直接首写中位数增加至少 3%，或既有指标恶化超过 5% 且至少 4/5 对变差，追加 5 对。报告 B 与 A 的中位数之比减一，方括号为各次启动的最小值和最大值。

计时区外在映射前后、读后、写后、解除映射后采集 `/proc/page_cache` 的 `free_frames`，用阶段前值减后值。全局计数包含页表、内核元数据和其他活动，不能折算为进程 RSS。B 启动时常驻的一帧已在采样前分配。

| 配置 / 对数 | 首读净耗帧 A → B | 稀疏写新增帧 A → B | 直接全写帧 A → B | 读后全写新增帧 A → B | 读后全写总帧 A → B |
| --- | --- | --- | --- | --- | --- |
| rv1 / 10 | 4229 → 103 (-97.56%) | 0 → 64 | 4229 → 4229 | 0 → 4126 | 4229 → 4229 |
| rv4 / 10 | 4225 → 103 (-97.56%) | 0 → 64 | 4225 → 4226.5 | 0 → 4123.5 | 4225 → 4226.5 |
| la1 / 10 | 4230 → 105 (-97.52%) | 0 → 64 | 4230 → 4230 | 0 → 4125 | 4230 → 4230 |
| la4 / 10 | 4226 → 103 (-97.56%) | 0 → 64 | 4226 → 4226 | 0 → 4123 | 4226 → 4226 |

全部 80 次正式启动的三个子项共 1200 轮，映射阶段与解除映射后的全程净耗帧均为 0。首读耗帧范围按表中顺序为 A 的 4229、4224～4227、4230、4225～4226，B 的四组各自恒定。40 对均超过 90% 的节省目标，稀疏写后 B 仍只耗 167～169 帧。写满后基本回到 A 的用量。

**耗时（A → B，µs/页）。** 首读和稀疏写取 `zero_sparse`，稀疏写阶段按 64 个实际写页计。两种读写合计均先在每次启动内将两段总时间除以 4096，再跨启动取中位数。全写合计使用独立的 `zero_full` 读、写两段。均不含统计采样、写后校验和解除映射。

| 配置 | 首读 | 稀疏写每写页 | 读后稀疏写合计 | 直接首写 | 读后全写的写阶段 | 读后全写两段合计 |
| --- | --- | --- | --- | --- | --- | --- |
| rv1 | 20.88 → 17.30 | 0.48 → 25.04 | 20.89 → 17.68 (-15.35%) | 21.64 → 21.68 (+0.21%) | 0.19 → 22.86 | 21.98 → 39.25 (+78.59%) |
| rv4 | 22.50 → 17.27 | 0.49 → 28.84 | 22.51 → 17.73 (-21.27%) | 22.57 → 21.64 (-4.13%) | 0.19 → 28.49 | 23.24 → 45.29 (+94.88%) |
| la1 | 17.12 → 13.67 | 1.03 → 19.39 | 17.14 → 13.96 (-18.56%) | 20.75 → 19.63 (-5.40%) | 0.34 → 17.52 | 21.73 → 31.59 (+45.38%) |
| la4 | 17.02 → 14.39 | 1.07 → 19.85 | 17.03 → 14.69 (-13.74%) | 20.57 → 20.77 (+0.96%) | 0.36 → 18.55 | 21.36 → 32.88 (+53.91%) |

| 配置 / 指标 | A → B 中位数 [范围]，µs/页 | 各对变化（%） |
| --- | --- | --- |
| rv1 直接首写 | 21.64 [20.61, 23.90] → 21.68 [20.95, 24.16] | +0.93, +1.85, +1.67, +0.94, +2.45, +0.04, -0.51, +0.34, +4.32, -3.43 |
| rv1 读后全写合计 | 21.98 [20.69, 25.33] → 39.25 [38.44, 45.14] | +86.50, +71.96, +85.64, +84.91, +70.89, +78.21, +80.85, +80.74, +67.22, +89.37 |
| rv4 直接首写 | 22.57 [21.66, 30.30] → 21.64 [21.28, 23.45] | +6.17, -26.92, -8.55, -0.34, -4.11, -5.24, -4.78, -2.85, -0.02, -6.49 |
| rv4 读后全写合计 | 23.24 [21.58, 25.80] → 45.29 [43.68, 54.64] | +112.21, +76.11, +94.04, +85.65, +92.53, +88.98, +153.17, +98.68, +103.28, +95.34 |
| la1 直接首写 | 20.75 [20.29, 21.64] → 19.63 [19.01, 20.58] | -9.13, -6.31, -6.06, -3.97, -6.02, -2.56, -3.62, -5.43, -5.12, -7.62 |
| la1 读后全写合计 | 21.73 [20.37, 23.53] → 31.59 [30.64, 33.98] | +44.42, +66.57, +41.60, +49.96, +47.38, +46.01, +35.26, +37.65, +51.06, +44.35 |
| la4 直接首写 | 20.57 [19.73, 22.22] → 20.77 [19.57, 22.69] | -3.38, +2.95, +4.59, +2.13, -6.11, -1.28, +0.70, +5.21, +0.94, +3.37 |
| la4 读后全写合计 | 21.36 [19.90, 22.91] → 32.88 [30.83, 35.87] | +46.67, +69.59, +67.10, +56.11, +40.06, +39.30, +56.92, +59.09, +53.43, +49.51 |

**判读。** 40/40 对稀疏读写合计更快，40/40 对读后全写更慢。直接首写 `zero_direct.write_latency` 四组都没有超过 5% 的稳定回退。既有 `anon_fault_unmap.fault_latency` 依次变化 +1.17%、−2.55%、−6.65%、+4.84%，最后一组 9/10 对变慢，接近阈值。

既有指标中有两项中位数恶化超过 5% 且至少 8/10 对变差。RV64 四核 `brk` 收缩从 1558.39 增到 1698.49 ns/页（+8.99%，8/10），LA64 四核稀疏 fork 返回从 439.80 增到 473.78 µs（+7.73%，8/10）。这两个用例都直接写入，不能从本次对照确定变慢原因。RV64 单核整体解除映射从前 5 对的 +11.21% 收窄到 +3.79%（7/10），LA64 单核 CoW 只读扫描从 +5.65% 收窄到 +0.42%（6/10）。

**语义回归。** A、B 都通过 PR-53 的双架构 mmap 和完整 fork 测试，包括隔离、子写、`read` 代写、`mprotect`、DONTNEED、`mincore`、共享匿名写可见、线程退出清零与 fork OOM 回滚。普通 `mlock` 先预填充，已映射页会被跳过。B 在设置锁定位之前持地址空间锁处理已驻留的零页，其他 CoW 页不变。128 页先读一半再锁，RV64 / LA64 锁定阶段分别净耗 131 / 130 帧，之后全写均新增 0 帧。`MLOCK_ONFAULT` 锁定时两端均耗 64 帧，后半段仍未驻留，首次读后半段均耗 65 帧，之后全写新增 0 / 1 帧。

四核回收在 A、B 均通过，RV64 128 MiB 用 adaptive，LA64 256 MiB 用 LRU，直接回收计数分别为 231 和 200。开启 LOCKDEP 后，2、4、8 核每档各 3 次，A、B 各通过 18/18。额外对 B 跑四线程同页不同字节写入，512 页隔页写、屏障后互读、DONTNEED 再读零，双架构各通过 12 轮，CPU 掩码均为 0xf。未见 panic、挂起或锁序报错。

另外以最终源码不设开关重建单核，两端 mmap 和 fork 专项通过。A、B、默认构建的 `--only zero` 共 6 次通过，稀疏场景首读两端均依次耗 4231、104、4231 帧。独立运行与整套运行的内核分配器初始状态不同。日志校验接受零值和负帧差，拒绝零或负计时、NaN 帧差、缺项、重复项和错误单位。

**低内存复现。** RV64 单核 128 MiB，LA64 单核 256 MiB。子进程按 64 页一批写入独立压力区，直到空闲帧比 `wmark_min` 多约 2048 帧。不同顺序的压力区大小不同，用相近的剩余余量对照，父进程记录完成的写页数和退出信号。

| 顺序 | A，两架构 | B，RV64 / LA64 |
|---|---|---|
| 先施压，再全读并稀疏写 | 读阶段 SIGSEGV | 全读完成，均写完 64 页 |
| 先全读，施压后全写 | 均写完 4096 页 | 写完 2083 / 2091 页后 SIGSEGV |
| 先全读并锁定，施压后全写 | 均写完 4096 页 | 均写完 4096 页 |
| 先全读，施压后锁定 | 锁定成功 | 两端 ENOMEM，DONTNEED 成功，释放压力后重试锁定并写满成功 |

以上 SIGSEGV 均限于受压子进程。B 不保证读过的未锁定页日后能在低内存下完成写入。另做 80 次映射、全读、稀疏写、解除映射循环，每 10 轮采样。四条序列各自恒定，RV64 的 A / B 为 29558 / 29556，LA64 为 62098 / 62095。

**本机留档。** `.logs/pr55-9fabaa3b/` 下的 `source-A.tar`、`initial.diff`、`pr55.diff` 和 `kernel.diff` 区分原工作区与本次修改。`kernels/`、`kernels.sha256`、`common.sha256`、`environment.txt` 保存镜像、源码摘要与环境。`pre/`、`runs/`、`order.txt`、`status.txt`、`serial.sha256` 和 `summary.csv` 保存命令、探针摘要、原始日志、范围及逐对变化。帧数逐对取 B−A，其余取百分比。`A/`、`B/`、`only/`、`pressure/` 和 `zero-smp/` 保存回归及压力日志。附加探针源码和运行脚本为同目录的 `pressure.{c,sh}` 和 `zero-smp.{c,sh}`。`pre-initial/` 保留首次 LA64 编译诊断，补全 C11 `_Noreturn` 后双端重跑。`initial/` 为增加开关前的试验，未计入正式数据。未在实体机验证，未注入启动时零帧分配失败，也未分解上述回退的原因。

**复现。** 在 HeXiXi 根目录按 PR-49 设置 `LA64_CC`，指定绝对路径 `out`。在改动前内核与最终候选源码上分别设 `v=A`、`v=B`，两边使用同版新测试。对每组运行以下命令。性能使用已保存镜像，`--only zero` 可单独追加在日志路径之后。

```bash
mkdir -p "$out/kernels" "$out/$v" "$out/runs"
export SHARED_ZERO_PAGE=0
if [ "$v" = B ]; then export SHARED_ZERO_PAGE=1; fi
for n in 1 4; do
    smp=0
    if [ "$n" = 4 ]; then smp=1; fi
    make all SMP="$smp" LOCKDEP=0 KERNEL_OUT="$out/kernels/$v-rv$n"
    make kernel-la SMP="$smp" LOCKDEP=0 LA_KERNEL_OUT="$out/kernels/$v-la$n"
done
for arch in riscv64 loongarch64; do
    if [ "$arch" = riscv64 ]; then cfg=rv1; mem=128M; else cfg=la1; mem=256M; fi
    image="$out/kernels/$v-$cfg"
    ARCH="$arch" KERNEL="$image" bash tools/oscomp/test_mmap_vma.sh "$out/$v/$arch-mmap_vma.log"
    ARCH="$arch" KERNEL="$image" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$v/$arch-fork_cow.log"
    ARCH="$arch" QEMU_MEM="$mem" QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$out/$v/$arch-reclaim.log"
done
LOCKDEP=1 SMP_SCALE_CORES="2 4 8" bash tools/oscomp/test_smp_scale.sh all "$out/$v/smp"
```

性能按上节配对循环使用 `A B` / `B A`，将日志写到 `$out/runs/$cfg-$i-$v.log`。单次命令如下。

```bash
KERNEL="$out/kernels/$v-$cfg" LOCKDEP=0 QEMU_MEM="$memory" taskset -c "$cpus" \
    bash tools/oscomp/test_mem_bench.sh "$arch" "$cores" "$out/runs/$cfg-$i-$v.log"
```

## 3. 关键性能基准（RISC-V64 单核）

| 场景 | 基线 | 当前 |
|---|---|---|
| ELF 按需冷启动（8 MiB 文件 / 32 MiB 内存，256 MiB RAM，5 次中位数） | 8,475 帧 / 16,412 扇区 / 2,124.1 ms | **268 帧 / 28 扇区 / 3.3 ms** |
| `fork→exec` CoW（40 MiB 私有驻留页，256 MiB RAM，5 次中位数） | 复制 10,504 页 / 峰值 +41.2 MiB / 153.0 ms | **复制 1 页 / 峰值 +1.1 MiB / 12.2 ms** |

### 页缓存策略对照（128 MiB 单核，32 MiB EXT4，3 次中位数，512 B 扇区读）

| 负载 | `none` | `lru`（默认） | `adaptive` |
|---|---:|---:|---:|
| 32 页热点 + 顺序扫描 | 25,600 | 25,600（热点未命中 96） | **21,616**（未命中 0） |
| 128 页热点 + 顺序扫描 | 28,672 | 28,672（热点未命中 384） | **23,920**（未命中 0） |
| `reuse`（连续重读 128 页×3） | 3,072 | **1,024** | **1,024** |
| `revisit`（满缓存后重读 128 页×3） | 5,120 | **3,072** | 4,040 |
| BusyBox 启动 8 次 | 1,192 | **239** | **239** |

> 默认采用 `lru`；可通过 `PAGE_CACHE_POLICY=adaptive|none` 切换，`/proc/page_cache` 提供统计快照。

## 4. Pipe WaitQueue 调度开销

QEMU 8.2.2，RISC-V64，256 MiB。每种配置运行 5 次，表中为中位数。基线使用 `31aa0ce7` 加相同计数器，工作负载为 12 次间隔 15 ms 的单字节写入。

| 核数 | 任务派发次数，基线 → WaitQueue | 让出 CPU 后重新入队次数，基线 → WaitQueue |
|---|---:|---:|
| 单核 | 36 → 32 | 34 → 18 |
| 双核 | 207,792 → 43 | 207,790 → 29 |
