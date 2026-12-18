# 测试状态

[构建环境](BUILD.md) · [专项回归命令](DEVELOPMENT.md) · [官方盘评测与已知限制](oscomp-evaluation.md)

[进程模块改造验收](PROCESS_ACCEPTANCE.md)：双架构功能回归、故障注入、官方 basic / iperf 子项及配对性能测量。

## 官方盘基线

以下为 2025 初赛原盘的历史成绩。PR-42 使用 QEMU 11.1.3、1 GiB 内存和 `--legacy-image --strict`。四核串行复测的 20 组均正常结束。单核 LTP 每组跑完 1,394 项，表中统计退出码为 0 的用例数。

| 架构 | basic | busybox | libctest | iperf | netperf | LTP |
|---|---|---|---|---|---|---|
| RV64 musl | 102/102 | 54/55 | 217/220 | 6/6 | 5/5 | 741 |
| RV64 glibc | 102/102 | 54/55 | 179/220 | 6/6 | 5/5 | 751 |
| LA64 musl | 102/102 | 54/55 | 217/220 | 6/6 | 5/5 | 746 |
| LA64 glibc | 102/102 | 54/55 | 179/220 | 6/6 | 5/5 | 755 |

LTP 的 `Summary.passed` 按子项计数，与上表口径不同。各组子项、吞吐、ELF 启动、管道调度和页缓存基准见[设计手册第十章](DESIGN_MANUAL.md#十系统验证与性能评估)。历史原盘仍有未通过项，例如 `execve05` 和受计时影响的 `futex_wait05`。

## 回归入口

脚本位于 [tools/oscomp](../tools/oscomp/)。两种架构分别使用 `riscv64` 和 `loongarch64`，具体参数见[开发与测试指南](DEVELOPMENT.md)。

| 范围 | 脚本 | 主要检查 |
|---|---|---|
| 启动与装载 | `test_exec_entry.sh`、`test_elf_demand.sh`、`test_elf_dynamic.sh`、`test_loongarch_boot.sh` | 内嵌 runner、初始栈与寄存器、按需加载、动态解释器 |
| 进程与并发 | `test_basic_abi.sh`、`test_pthread_abi.sh`、`test_pipe_wait.sh`、`test_smp.sh`、`test_smp_scale.sh`、`test_sched_affinity.sh` | 线程、管道唤醒、跨核隔离、CPU 亲和性 |
| 文件系统 | `test_vfs_abi.sh`、`test_ext4.sh`、`test_overlay_fs.sh`、`test_persistent_fs.sh` | 路径与挂载、向量 I/O、稀疏写、重启持久化与只读根盘 |
| 网络 | `test_net_abi.sh` | IPv4、Unix 套接字、poll/epoll，另加 `--virtio` 验证宿主与客机 TCP 回显 |
| 内存 | `test_mmap_vma.sh`、`test_fork_cow.sh`、`test_mem_bench.sh` | VMA 拆合、共享与私有映射、CoW、OOM 回滚、锁页和预填充 |
| 页缓存 | `test_page_cache_policy.sh`、`test_page_cache_reclaim.sh` | 热点重访、压力回收、映射页保护与释放后重读 |

## 内存实验结论

以下结果来自 PR-48 至 PR-61 的历史对照。复查逐轮数据、完整命令及更早的原盘记录可用 `git show bf0d0898:docs/TEST_STATUS.md`。

| 实验 | 结果与限制 |
|---|---|
| 低内存回收（48、48b） | 固定 32,000 页无法让 LA64 触及低水位。改为按实际水位施压后双架构 6/6 通过。为内核堆保留最低水位后，RV64 fork OOM 复测通过。 |
| VMA 与 fork（49–53） | 分散驻留时复用 VMA 游标，三组 fork 中位耗时降低 14.53%～23.16%。LA64 四核的 `advise_512` 变慢，尚未确认因果。LA64 musl 跳过 brk。 |
| 叶页表回收（54、57） | 16 MiB 整体释放的中位延迟降低 30.80%～84.81%。连续 4,096 页执行 `MADV_DONTNEED` 时，页表判空从 4,096 次降到 8 次。 |
| 共享零页与继承（55、56） | `SHARED_ZERO_PAGE=1` 可以推迟分配，随后写满会再触发写缺页，默认关闭。fork 回归覆盖 DONTFORK、WIPEONFORK 和恢复继承。 |
| 首次适配（58） | 双架构单核和四核中，512 段、4,096 段碎片下查找中位延迟分别下降 43.07%～55.91%、72.72%～74.14%。 |
| CLOCK 对照（59） | 大工作集延迟降低，但固定 256 页时热点命中从 384/384 降到 0/384。保留默认动态 LRU。 |
| 锁页（60、61） | 通过 `VmLck` 观察锁页量，另用 `mincore` 验证驻留。检查累计额度、固定栈、重复锁定、共享别名和 `munlockall`。 |

## 锁页、预填充和回收实测

### PR-62　mlockall 当前与未来锁页（2026-12-14）

**实际起点。** `feat/mm-architecture` 的 `38185f26` 加 14 个已修改文件，保留未跟踪的计划目录。本机归档根为 `.logs/pr62-38185f26/`。起点见 `start.status`、`start.patch`、`start.tar` 和 `baseline.sha256`，共 286 个跟踪文件。会话中断后 HEAD 变为 `bf0d0898`，逐文件确认恢复时跟踪内容与第一阶段 `current.tar` 相同，包含脚本新标记。没有回退或改写该提交。相对实际起点的代码差异为 `pr62-code.patch`。最终构建输入见 `candidate2.tar` 和 `final/candidate/source.sha256`。

**方法和对照。** 参照 [mlock(2)](https://man7.org/linux/man-pages/man2/mlock.2.html)、[mremap(2)](https://man7.org/linux/man-pages/man2/mremap.2.html) 和同级 LTP 20240524 的 `mlockall01～03`。每例单独 fork，父进程收集所有退出码，逐例确认自身 VmLck 为 0。WSL2 Linux 6.6.87.2 在无限额度下执行 `gcc control.c -o control && ./control`。2 → 6 后已有两页仍驻留并拒绝 DONTNEED，新两页冷且拒绝 DONTNEED。随后 1 填充冷页，再设 2 保留当前锁，再设 5 后新页冷且允许丢弃。启用 2 前的未锁区经 mremap 扩至两页仍冷且允许丢弃。详见 `control.log`。

- 起点内核 `old/` 搭配新增探针 `red/`，两端的 1、2、3、5、6、7 均返回 0，旧区与新区 VmLck 都为 0，冷页未驻留且允许丢弃。0、4、8 已返回 -22。清除有效 CAP_IPC_LOCK 后，零额度 root 错误成功，普通用户零额度为 -1，7 字节额度错误成功。最终用户程序复测旧内核，两端均 17/20 失败，见 `final/old-probe/`。
- `current/` 只运行第一阶段的 8 个隔离用例并通过完整 mmap 脚本。1 与 5 的 VmLck 在 RV64 均为 1180 kB，在 LA64 均为 1184 kB。1 填充，5 保留冷页。加入第二阶段探针再跑此内核，双端 9 例失败，两个线程都成功映射且未计费，见 `red2/`。后续用户 ELF 大小有变，以下只使用最终实测值。
- 首版 FUTURE 的 `ResidentPage` 可见性导致两端编译失败（`trial/*.build`），修正后 `trial2/` 通过。增加共享零页、精确额度、固定替换 OOM 探针后跑首轮共用回归，再恢复无 FUTURE 时匿名 mmap 和 brk 的原有加锁路径，重新独立构建、回归并归档至 `final/`。原有编译警告保留。

**最终标志矩阵。** `final/same/` 对每个架构复用同一份用户程序和 runner，在默认及开启共享零页的镜像上结果一致。每行从 0 kB 开始。VmLck 两值依次为调用后、新建一页后。驻留与 DONTNEED 各按旧私有匿名冷页、新页排列，先用 mincore 采样再尝试丢弃。-22 表示拒绝丢弃。最后一列为 231 后 VmLck，随后再建一页，均冷且可丢弃。

| 架构 | 标志 | 返回 | VmLck kB | 驻留 | DONTNEED | 重置 kB |
|---|---|---:|---|---|---|---:|
| RV64 | 0、4、8 各自 | -22 | 0 → 0 | 0 / 0 | 0 / 0 | 0 |
| RV64 | 1 | 0 | 1192 → 1192 | 1 / 0 | -22 / 0 | 0 |
| RV64 | 2 | 0 | 0 → 4 | 0 / 1 | 0 / -22 | 0 |
| RV64 | 3 | 0 | 1192 → 1196 | 1 / 1 | -22 / -22 | 0 |
| RV64 | 5 | 0 | 1192 → 1192 | 0 / 0 | -22 / 0 | 0 |
| RV64 | 6 | 0 | 0 → 4 | 0 / 0 | 0 / -22 | 0 |
| RV64 | 7 | 0 | 1192 → 1196 | 0 / 0 | -22 / -22 | 0 |
| LA64 | 0、4、8 各自 | -22 | 0 → 0 | 0 / 0 | 0 / 0 | 0 |
| LA64 | 1 | 0 | 1200 → 1200 | 1 / 0 | -22 / 0 | 0 |
| LA64 | 2 | 0 | 0 → 4 | 0 / 1 | 0 / -22 | 0 |
| LA64 | 3 | 0 | 1200 → 1204 | 1 / 1 | -22 / -22 | 0 |
| LA64 | 5 | 0 | 1200 → 1200 | 0 / 0 | -22 / 0 | 0 |
| LA64 | 6 | 0 | 0 → 4 | 0 / 0 | 0 / -22 | 0 |
| LA64 | 7 | 0 | 1200 → 1204 | 0 / 0 | -22 / -22 | 0 |

**两端的专项结果。**

- CURRENT 也覆盖文件、共享匿名、固定栈与 PROT_NONE。文件和共享匿名的驻留位同旧冷页。PROT_NONE 始终为 0，拒绝丢弃，单独解锁后减少 4 kB。预读 128 页中的前 64 页，开启共享零页时 5 的锁定阶段消耗 64 帧，关闭时为 0。1 对应的全进程消耗在 RV64 为 136 / 72 帧，LA64 为 135 / 71 帧。全部读过后再写的帧差均为 0。
- 无能力时零软限额的 root 和 UID 1000 均为 -EPERM，4 仍为 -EINVAL，7 字节额度的 CURRENT 为 -ENOMEM。有能力时零额度可执行 5。以实测 VmLck 设置恰好足够的额度重试 1、5 均成功，少 1 字节均 -ENOMEM，原锁不变。
- 2 和 6 下，新堆页、锁定源原地扩张及固定搬迁的新增页、shmat、共享文件的初始驻留分别为 1 和 0。固定线程栈两种模式都驻留，增加 1024 kB，退出释放。旧未锁源扩张仍为 0 kB。2 → 6 后旧锁保留，1 覆盖未来策略，随后 2 保留已有锁。fork 子进程及 exec 后重新映射均为 0 kB，父进程的已有锁与未来策略保留。
- 一页额度用尽后，固定 mmap、SHM_REMAP 和锁区 mremap 扩张均 -EAGAIN，建线程 -ENOMEM，brk 保持旧值。失败的 5 保留原未来策略。额度放宽后固定替换抵扣目的锁，最终两页共 8 kB。两个线程竞争最后一页，四核每架构各 4 次均为一方成功、一方 -EAGAIN，合计 4 kB。
- 越过 EOF 和 1 GiB 真实内存压力下，3 均 -ENOMEM。已有锁仍为 4 kB，目标首页已驻留且可丢弃，EOF 后一页未驻留。未统计整个 OOM 区的残留驻留量。失败未开启未来锁。立即锁定的固定替换遇 EOF 或 OOM 时保留旧数据与锁，文件扩张至 EOF 外也保留源数据。
- 另用 `final/race/run` 将 `probe.rs` 插入用户测试副本，四核 LOCKDEP 等待 32 MiB 匿名区首页驻留，再由另一线程 DONTNEED 或 MAP_FIXED 替换首页。两端 CURRENT 均 -EAGAIN，VmLck 为 0，末页仍冷，替换写入值保留。另测 SHM_REMAP 成功并分离后回到 0 kB，brk 增长 1 GiB 触发拒绝分配，仍为 536870912。

**验收。** WSL2 下 Debian 12 容器 `hx-pr50`，独立 Linux 构建目录 `/tmp/pr62.1wkbEz/final/`。QEMU 10.0.2、RV64 nightly-2022-08-05、LA64 Rust 1.98.1。`/opt/la-cc` 调用 Zig 0.15.2 的 `zig cc -target loongarch64-linux-musl`。运行 `python3 logs/verify.py` 检查内核与用户 ELF 架构、Cargo 特性、RV64 重新 objcopy 和 LA64 ELF 摘要、在线核数与串口标记，结果见 `final/verified.txt`。

| 检查 | 实测结果 | 本机日志 |
|---|---|---|
| Windows stable 宿主单测 | 8/8 | `host-final.log` |
| 单核 256 MiB，默认和共享零页 | 双架构独立构建 4/4，同版用户程序复测 4/4 | `final/{candidate,zero,same}/` |
| RV64 128 MiB，默认和共享零页 | 2/2，均有 free=reserve=605 | `final/extended/*128M.log` |
| 四核 LOCKDEP mmap | 8/8 | `final/smp/`、`final/extended/*smp*.log` |
| 移除 mlockall 标记回放 | 保留最终成功行，两端脚本均拒绝 | `final/extended.run`、`final/extended/*no-marker.log` |
| 共用 mmap、fork CoW 含 OOM、四核回收 | 6/6，直接回收 RV64 29、LA64 229 | `final/common.run`、`final/common/*.log` |
| LOCKDEP 2、4、8 核各三次 | RV64 9/9，LA64 9/9 | `final/common/smp/` |
| 原版 LTP，RV64 | musl 和 glibc 各 9/9，六次退出 0 | `disk.txt`、`final/ltp/candidate.log` |

用 debugfs 核对 `../images/sdcard-rv.img` 两套 `ltp/testcases/bin` 和 `ltp/runtest/syscalls`，dump 各自的 mlockall01、02、03，沿用本机 PR-61 提取的 BusyBox、加载器和 libc，用 `final/run-ltp.sh` 独立建盘运行。上述 LTP 结果与自编探针分开统计。

**复跑。** 在 HeXiXi 根目录单独执行 `cargo +stable test --locked -p hx-mm-types`。Linux 容器先 `source /root/.cargo/env`，共用回归本次输出目录为 `/tmp/tmp.KNT3RqibOO`。专项另建目录，分别导出 `SHARED_ZERO_PAGE=0`、`1`，四核组导出 `SMP=1 LOCKDEP=1 QEMU_SMP=4`。执行 `make all KERNEL_OUT="$out/riscv64.kernel"`、`make kernel-la LA_KERNEL_OUT="$out/loongarch64.kernel"`，逐架构运行 `ARCH="$arch" KERNEL="$out/$arch.kernel" bash tools/oscomp/test_mmap_vma.sh "$out/$arch.log"`。小内存补测加 `QEMU_MEM=128M`，复用测试程序时用 `USER_BIN_DIR` 指向同架构 release 目录。

```bash
set -eu
export LA64_CC=/opt/la-cc
out="$(mktemp -d)"
echo "$out"
for arch in riscv64 loongarch64; do
    ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-mmap.log"
    ARCH="$arch" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$arch-fork.log"
    ARCH="$arch" QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$out/$arch-reclaim.log"
done
LOCKDEP=1 SMP_SCALE_CORES="2 4 8" bash tools/oscomp/test_smp_scale.sh all "$out/smp"
```

**边界。** 最终已运行的正向用例无失败。LA64 仍按固定物理内存上界用 256 MiB 机器内实际分配失败验证压力，未用 128 MiB 启动。未运行 LA64 原版 LTP、整盘计分或实体机。SysV 源 mremap 和覆盖 ELF、固定栈仍属禁止操作。没有实现动态栈扩展、设备直映或交换。版本复核可能因不相交的地址空间变更返回 -EAGAIN。未强制注入页表准备中途耗尽、并发文件截断或加载期间变更能力与限额。

### PR-63　恢复属性后合并私有匿名 VMA（2026-12-14）

**基线与证据。** 起点为 `feat/mm-architecture` 的 `bf0d0898` 加 11 个已修改文件，含 PR-62，保留未跟踪的计划目录。归档在本机 `.logs/pr63-bf0d0898/`。起点见 `start.status`、`start.patch`、`start.tar` 与 `logs/start.sha256`（286 个跟踪文件）。以下日志相对其中的 `logs/`。WSL2 Debian 容器 `hx-pr50` 的独立 Linux 目录为 `/tmp/pr63.E3QCt5/{A,B,verify}`。使用 QEMU 10.0.2、RV64 nightly-2022-08-05、LA64 Rust 1.98.1，`LA64_CC=/opt/la-cc` 调 Zig 的 `loongarch64-linux-musl`。A、B 同版探针的源码摘要只有 `os/src/mm/vma.rs` 不同。构建和核验见 `build{A,B}.run`、`{A,B}/source.sha256`、`verified.txt`。逐版核对 ELF 架构、特性、RV64 重新 objcopy、LA64 ELF 比对和镜像摘要。

**先测 A。** `protect_areas` 已在改权限后尝试合并，`set_locked` 和继承设置只拆分。新建两侧有空洞的三页私有匿名区，按半开区间只数 `/proc/self/maps` 中相交行。三种操作分别新建映射，全部输出后再断言。双架构旧内核均得到下表结果，见 `A/*-mmap.log`、`A/*-probe.log`。首版 RV64 探针因 GCC 的 `-Werror=maybe-uninitialized` 编译失败，见 `A/riscv64-old.check`。初始化计数变量后用同版探针重测两端，未用首版数据计时。

| 操作 | A 中页 | B 中页 | A 隔页 | B 隔页 |
|---|---|---|---|---|
| DONTFORK → DOFORK | 1→3→3 | 1→3→1 | 1→N→N | 1→N→1 |
| WIPEONFORK → KEEPONFORK | 1→3→3 | 1→3→1 | 1→N→N | 1→N→1 |
| mlock → munlock | 1→3→3 | 1→3→1 | 1→N→N | 1→N→1 |

**正确性。** N 为 64、512、4096。正式 40 次 A 均正常退出，校验器仅因九组恢复段数不符拒绝。40 次 B 全部通过。补充边界用例后，按架构复用同一份用户 ELF 在两版单核镜像重放，A 仍在三组计数输出后失败，B 全过。见 `{A,B}/*-final.log`、`extended.run`、`B/final.sha256`。最终代码相对起点见 `pr63-code.patch`。

- 中页内容 42 保留，三页 mincore 为 0/1/0。上锁增至 4 kB，DONTNEED 返回 -22，解锁回到 0 kB。隔页设置七段，局部恢复至三段。覆盖按需锁与立即锁不同、只读写入信号、跨空洞 -12 和两侧不连通。
- 子进程看不到 DONTFORK 页，WIPE 页先冷后读零，写入不影响父进程。恢复后子进程继承原内容。父进程隔页锁定，子进程清锁后存在七段兼容区，中页切换再恢复仅合并紧邻两段，剩五段，父进程仍为七段和 12 kB。
- 连续放置私有匿名、共享匿名、非零偏移文件、SysV、私有匿名五段。WIPE 被拒，DONTFORK 后子进程只保留 SysV，子写父可见。恢复继承和解锁后仍为五段，文件页读到 B，shmdt 成功。

**计时。** 每轮新映射，两侧各去掉一页，逐页写入 1。先改奇数页再逐个恢复，计两段循环总耗时。三次 maps 采样、恢复后全区 mincore 和内容检查均在计时外。fork 从调用前计至父进程返回，包含调度，排除 waitpid。预热一次后取五轮平均。每组先五对再五对，奇数 AB、偶数 BA，每次冷启动新盘。四组同时运行，各自用 taskset 限定在不重叠的宿主逻辑 CPU 0–7、8–15、16–23、24–31。RV1、RV4、LA1、LA4 分别为 RV64 和 LA64 的 1、4 核。RV64 1 GiB，LA64 256 MiB，LOCKDEP 关闭。LA64 musl 的 brk 因 errno=12 记 SKIP。

下表为十次启动的中位数 [最小,最大]，单位 µs。变化为 B 中位数相对 A 的百分比。所有新旧指标的中位数、范围、逐对 A、B 和变化见 `pairs10.csv`，前五对见 `pairs5.csv`，原始串口及校验见 `{A,B}/<arch>-<cores>-<i>.log{,.check}`。段数全部恢复。4096 页的 fork 返回缩短 47.86%～59.43%，切换增加 9.91%～22.88%。512 页 fork 缩短 18.48%～38.51%，64 页从缩短 12.35% 到增加 14.57%。切换一次只 fork 一次时，不能据此推断整体变快。

| 组 | 操作 | 页 | 切换 A | 切换 B | 变化 | fork A | fork B | 变化 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| RV1 | dontfork | 64 | 553.9 [513.5,749.6] | 641.7 [592.0,957.6] | +15.9% | 576.5 [502.1,738.3] | 513.4 [464.0,672.5] | -11.0% |
| RV1 | dontfork | 512 | 4264.7 [4057.3,4799.2] | 4986.6 [4655.9,6017.3] | +16.9% | 1216.4 [1165.0,1796.1] | 818.7 [705.2,979.9] | -32.7% |
| RV1 | dontfork | 4096 | 35424.4 [32420.7,44083.8] | 40820.1 [39293.1,44965.8] | +15.2% | 6423.3 [6002.8,7578.9] | 2733.2 [2558.7,2971.8] | -57.4% |
| RV1 | wipe | 64 | 559.3 [492.8,768.7] | 657.9 [567.6,759.9] | +17.6% | 558.5 [447.7,761.7] | 506.5 [419.9,572.4] | -9.3% |
| RV1 | wipe | 512 | 4264.7 [3913.3,6040.8] | 4910.9 [4668.8,5458.9] | +15.2% | 1238.4 [1052.9,1579.1] | 814.5 [743.1,945.2] | -34.2% |
| RV1 | wipe | 4096 | 34910.1 [32886.5,40382.9] | 41731.5 [38850.2,45679.0] | +19.5% | 6601.5 [6019.0,7917.9] | 2677.9 [2517.8,2816.7] | -59.4% |
| RV1 | lock | 64 | 576.0 [538.6,736.6] | 697.6 [637.5,830.6] | +21.1% | 533.6 [495.7,679.7] | 485.8 [438.1,573.9] | -8.9% |
| RV1 | lock | 512 | 4542.9 [4106.5,5239.6] | 5200.6 [4997.0,5467.8] | +14.5% | 1263.8 [1114.0,1538.1] | 777.1 [705.3,1006.6] | -38.5% |
| RV1 | lock | 4096 | 37511.4 [35314.7,40829.2] | 45194.6 [41993.9,53459.0] | +20.5% | 6414.2 [6111.1,8374.5] | 2715.3 [2531.7,3058.2] | -57.7% |
| RV4 | dontfork | 64 | 556.5 [479.6,645.4] | 635.1 [561.5,765.4] | +14.1% | 868.5 [757.3,1230.9] | 837.8 [693.7,950.8] | -3.5% |
| RV4 | dontfork | 512 | 4233.5 [3929.3,5465.0] | 4931.2 [4649.1,5741.9] | +16.5% | 1635.2 [1476.9,2130.8] | 1089.5 [1004.0,1373.0] | -33.4% |
| RV4 | dontfork | 4096 | 34502.9 [30808.8,40316.4] | 42395.9 [37002.4,46982.9] | +22.9% | 7146.1 [6501.8,8171.4] | 3144.6 [2838.7,3752.9] | -56.0% |
| RV4 | wipe | 64 | 520.4 [470.7,810.2] | 648.0 [562.0,738.5] | +24.5% | 819.2 [670.1,995.9] | 810.0 [601.3,954.8] | -1.1% |
| RV4 | wipe | 512 | 4016.2 [3623.2,5965.2] | 5042.9 [4227.0,5502.8] | +25.6% | 1504.0 [1382.2,1987.9] | 1091.8 [907.0,1299.2] | -27.4% |
| RV4 | wipe | 4096 | 34650.3 [31531.7,40971.7] | 40613.6 [39069.3,43897.0] | +17.2% | 7216.8 [6676.8,8570.8] | 3087.5 [2800.7,3696.9] | -57.2% |
| RV4 | lock | 64 | 581.0 [514.5,707.9] | 706.8 [654.9,893.3] | +21.6% | 836.3 [669.3,973.1] | 763.7 [684.9,1092.8] | -8.7% |
| RV4 | lock | 512 | 4374.7 [4054.6,6639.9] | 5309.1 [4661.0,6379.4] | +21.4% | 1506.8 [1413.9,1916.4] | 1126.0 [1016.6,1253.8] | -25.3% |
| RV4 | lock | 4096 | 37297.9 [32207.5,43837.2] | 44696.8 [39921.1,52933.3] | +19.8% | 7139.9 [6436.3,7578.3] | 3040.3 [2708.3,3600.1] | -57.4% |
| LA1 | dontfork | 64 | 833.3 [784.5,953.4] | 1091.8 [880.6,2071.4] | +31.0% | 425.3 [366.2,527.9] | 487.3 [369.4,646.9] | +14.6% |
| LA1 | dontfork | 512 | 6696.9 [6390.8,8844.8] | 8730.8 [7189.0,12236.6] | +30.4% | 841.7 [777.9,1104.9] | 686.1 [582.7,1024.0] | -18.5% |
| LA1 | dontfork | 4096 | 57334.3 [53421.2,65831.1] | 65069.1 [58340.1,71959.5] | +13.5% | 4533.5 [4078.2,4907.3] | 2305.6 [2033.2,2664.9] | -49.1% |
| LA1 | wipe | 64 | 895.0 [828.8,1034.8] | 987.5 [893.0,1184.0] | +10.3% | 399.0 [340.7,549.5] | 414.6 [330.2,493.3] | +3.9% |
| LA1 | wipe | 512 | 6935.5 [6333.2,7997.3] | 7709.9 [7299.7,8755.4] | +11.2% | 884.3 [759.6,1078.2] | 659.1 [582.0,757.0] | -25.5% |
| LA1 | wipe | 4096 | 54903.5 [52886.6,59680.2] | 66090.3 [60896.2,72035.8] | +20.4% | 4401.1 [4055.1,4823.2] | 2270.3 [2101.0,2834.8] | -48.4% |
| LA1 | lock | 64 | 945.0 [864.0,1354.1] | 1180.7 [1009.1,1266.0] | +24.9% | 424.4 [355.4,641.0] | 418.1 [354.1,486.8] | -1.5% |
| LA1 | lock | 512 | 7581.9 [7035.6,10105.2] | 8727.7 [7686.8,9749.6] | +15.1% | 877.9 [798.9,1046.1] | 678.2 [553.8,718.4] | -22.7% |
| LA1 | lock | 4096 | 60691.0 [57125.1,68813.3] | 68661.6 [63551.0,72596.9] | +13.1% | 4301.7 [4045.5,5470.7] | 2228.6 [2135.6,2479.2] | -48.2% |
| LA4 | dontfork | 64 | 881.3 [816.6,999.1] | 1140.8 [943.9,1807.4] | +29.4% | 410.6 [373.3,495.3] | 452.1 [363.4,750.2] | +10.1% |
| LA4 | dontfork | 512 | 6820.9 [6570.1,7008.9] | 8587.5 [7400.9,11199.4] | +25.9% | 859.6 [813.1,907.6] | 696.1 [593.1,1009.7] | -19.0% |
| LA4 | dontfork | 4096 | 58024.9 [54941.9,65458.1] | 63776.8 [59366.8,74753.2] | +9.9% | 4415.5 [4215.5,5146.5] | 2185.1 [2112.4,2959.0] | -50.5% |
| LA4 | wipe | 64 | 920.2 [817.1,1054.5] | 1019.5 [961.1,1163.2] | +10.8% | 432.4 [378.2,481.3] | 379.0 [354.9,494.1] | -12.3% |
| LA4 | wipe | 512 | 7130.6 [6458.5,7740.3] | 8133.7 [7626.0,8756.5] | +14.1% | 875.2 [832.2,932.3] | 647.2 [603.5,791.0] | -26.0% |
| LA4 | wipe | 4096 | 56821.5 [53218.5,66674.0] | 67478.8 [61971.7,75285.4] | +18.8% | 4510.1 [3977.2,5328.4] | 2250.9 [2135.8,2716.6] | -50.1% |
| LA4 | lock | 64 | 987.0 [936.5,1448.5] | 1140.6 [1061.2,1233.1] | +15.6% | 425.3 [350.0,665.4] | 418.9 [379.6,509.8] | -1.5% |
| LA4 | lock | 512 | 7791.3 [7114.8,9969.5] | 8968.7 [8074.9,9804.6] | +15.1% | 914.3 [854.8,1297.9] | 641.5 [568.5,758.0] | -29.8% |
| LA4 | lock | 4096 | 62691.4 [60176.8,69498.8] | 71418.6 [66182.6,74792.5] | +13.9% | 4357.2 [4133.0,5491.9] | 2271.7 [2145.3,2585.8] | -47.9% |

**既有指标排查。** 正式组有 16 项同时达到中位数恶化超过 5% 和至少 8/10 对变慢，含同一耗时换算出的吞吐或每页值。RV4 未触发。表内为 B 相对 A 的变化，括号为变慢对数，吞吐下降计慢。

1. 通过 `logs/icount.sh` 用相同镜像、同版 C 程序的 `--only` 子项各做一对 QEMU `-icount shift=0,sleep=off` 诊断。该列是指令计数驱动的虚拟时间变化，不能当作实际延迟。LA4 的 A 在启动阶段仅 hart 0 上线，`smp.rs:123` 等待 0xf 超时，未测到有效值，见 `icount/loongarch64-4-anon/A-1.log`。普通模式四核均能上线。
2. 等共用回归结束后，用 `logs/serial.sh` 和 `logs/isolate.sh` 在普通 QEMU 逐项串行冷启动。每个子项固定一张只读盘，单核绑定宿主逻辑 CPU 6，四核绑定 6、8、10、12。每项再做 10 对 AB/BA。单独记录于 `isolated/`，逐对结果和范围见 `compare.txt`，未替换正式结果。

| 组 | 既有指标 | 正式组 | icount | 串行单项 |
|---|---|---:|---:|---:|
| RV1 | anon_fault_unmap.fault_latency | +6.21% (9) | -0.02% | +3.47% (8) |
| RV1 | anon_fault_unmap.unmap_latency | +7.10% (8) | +0.00% | +4.63% (9) |
| RV1 | anon_fault_unmap.throughput | -5.65% (9) | +0.01% | -3.58% (9) |
| RV1 | mprotect_split.call_latency | +6.48% (8) | +0.38% | +4.23% (7) |
| RV1 | mprotect_split.page_latency | +6.48% (8) | +0.38% | +4.23% (7) |
| RV1 | brk_grow_shrink.shrink_latency | +7.47% (8) | +0.00% | +2.71% (8) |
| RV1 | advise_range_512.discard_latency | +7.01% (8) | +0.00% | +8.79% (6) |
| RV1 | zero_sparse.read_latency | +9.59% (8) | -0.02% | +1.27% (7) |
| LA1 | anon_fault_unmap.fault_latency | +5.42% (8) | -0.16% | +2.54% (6) |
| LA1 | anon_fault_unmap.unmap_latency | +9.21% (10) | -0.39% | +4.48% (5) |
| LA1 | anon_fault_unmap.throughput | -5.32% (8) | +0.20% | -2.84% (6) |
| LA1 | advise_4096.call_latency | +5.06% (8) | +1.13% | -5.09% (2) |
| LA1 | fork_sparse.fork_return_us | +7.61% (8) | -1.09% | -9.20% (4) |
| LA1 | mmap_find_4096.call_latency | +17.18% (8) | +0.12% | -15.36% (4) |
| LA4 | anon_fault_unmap.fault_latency | +7.52% (8) | 缺测 | +0.86% (6) |
| LA4 | anon_fault_unmap.throughput | -6.93% (8) | 缺测 | -0.47% (6) |

**判断依据。** 既有匿名缺页、brk、首适配、零页和 fork 负载没有执行新增的按区间设置锁或继承属性操作。旧 advise 用 DONTNEED，走丢弃分支。mprotect 交替修改四页，每次落在单段快路径。单核虚拟时间变化为 -1.09%～+1.13%。LA64 两种镜像的布局确有变化，B 的物理分配起点均后移两页，见 `layout.txt`。串行复测共 200 次启动，没有一项再次同时达到两道门槛。RV1 的解映射仍有 9/10 对变慢，中位数增加 4.63%。LA1 首适配从增加 17.18% 转为减少 15.36%，单对变化达 -38.11%～+69.99%。隔离测试同时改变了宿主并发、绑核和负载前序，无法区分调度、镜像布局和其他因素各自的影响。保留经段数及语义验证的局部合并，仍有小幅退化风险。

**回归与复现。** 宿主 Windows stable 执行 `cargo +stable test --locked -p hx-mm-types`，8/8 通过，见归档根 `host.log`。Linux 在对应源码根执行下列命令。构建时分别设 `v=A`、`v=B`，`root` 指向独立输出根。计时时统一从 B 源码运行，分别给定 arch、cores、i、v。完整顺序与 A 的预期失败检查见 `phase1.sh`、`phase2.sh` 和 `pairs`。运行 `python3 logs/results.py 10` 汇总，`python3 logs/compare.py` 对照单项。

```bash
set -eu
source /root/.cargo/env
export LA64_CC=/opt/la-cc
mkdir -p "$root/logs/$v"
for cores in 1 4; do
    SMP=$((cores>1)) LOCKDEP=0 make all KERNEL_OUT="$root/logs/$v/riscv64-$cores"
    SMP=$((cores>1)) LOCKDEP=0 make kernel-la LA_KERNEL_OUT="$root/logs/$v/loongarch64-$cores"
done
image="$root/logs/$v/$arch-$cores"
log="$root/logs/$v/$arch-$cores-$i.log"
KERNEL="$image" LOCKDEP=0 bash tools/oscomp/test_mem_bench.sh "$arch" "$cores" "$log"
```

共用回归在独立的 `verify/` 副本执行，输出为 `/tmp/tmp.FRDDvnzVMl`，已归档至 `common/` 和 `common.run`。结果如下。

| 检查 | 实测 |
|---|---|
| 两架构 mmap、fork CoW 含 OOM、四核回收 | 6/6，直接回收 RV64 29、LA64 229 |
| LOCKDEP 2、4、8 核各三次 | 两架构 18/18 |
| 四核 mmap、单核共享零页 mmap | 各 2/2，见 `B/*-smp.log`、`zero/` |
| 单核 `--only zero` | 2/2，见 `B/*-only-zero.log` |
| 缺行、重复、错误拆分、错误恢复、错误单位 | 两架构 10 个反例均被拒，见 `negative.run` |

```bash
set -eu
out="$(mktemp -d)"
echo "$out"
for arch in riscv64 loongarch64; do
    ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-mmap.log"
    ARCH="$arch" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$arch-fork.log"
    ARCH="$arch" QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$out/$arch-reclaim.log"
done
LOCKDEP=1 SMP_SCALE_CORES="2 4 8" bash tools/oscomp/test_smp_scale.sh all "$out/smp"
```

专项复用 `KERNEL="$image" ARCH="$arch" QEMU_SMP="$cores" bash tools/oscomp/test_mmap_vma.sh "$log"`，共享零页另以 `SHARED_ZERO_PAGE=1 SMP=0 LOCKDEP=0` 构建并核对特性，见 `extended.sh`。另用 debugfs 核对 `../images/sdcard-rv.img` 并提取 musl、glibc 的原版 LTP `mlock201`、`mlock203`，沿用本机 PR-62 的 BusyBox、加载器和 libc，执行 `bash logs/ltp.sh`，每套 8+1 项通过，四次退出均为 0，见归档根 `disk.txt` 和 `logs/ltp/B.log`。未测 LA64 原版 LTP、整盘计分或实体机。

### PR-64　页缓存热点与压力回归（2026-12-14）

**基线。** `feat/mm-architecture` 的 `bf0d0898` 加开始时 14 个修改文件（含 PR-62、63），保留未跟踪的计划目录。按工作区内容打包 286 个跟踪文件，在 WSL2 Linux 容器 `hx-pr50` 的 `/tmp/pr64.xHDWx2/` 展开两个无 `.logs`、无旧构建产物的副本。`reclaim/` 用起点源码，`src/` 只更新探针和策略脚本。参考 PR-59 的访问顺序，保留原断言和内核策略，未引入 CLOCK 或调试计数器。

**复跑。** 从 HeXiXi 根目录执行。使用 QEMU 10.0.2、RV64 Rust nightly-2022-08-05、LA64 Rust 1.98.1。按 PR-49 配置并导出 `LA64_CC`（本机为 `/opt/la-cc`，调用 Zig 的 `loongarch64-linux-musl`）。每项独立建盘、冷启动。串口写入 `*.log`，构建与脚本输出写入 `*.run`。

```bash
set -eu
out="$(mktemp -d)"
echo "$out"
unset USER_BIN_DIR KERNEL PAGE_CACHE_IMAGE PAGE_CACHE_POLICY PAGE_CACHE_FIXED_256 QEMU_MEM
for policy in lru adaptive; do
    env -u KERNEL -u PAGE_CACHE_IMAGE PAGE_CACHE_POLICY="$policy" PAGE_CACHE_FIXED_256=1 QEMU_MEM=128M \
        bash tools/oscomp/test_page_cache_policy.sh hot_stride "$out/$policy-hot.log" > "$out/$policy-hot.run" 2>&1
    env -u KERNEL -u PAGE_CACHE_IMAGE PAGE_CACHE_POLICY="$policy" PAGE_CACHE_FIXED_256=0 QEMU_MEM=256M \
        bash tools/oscomp/test_page_cache_policy.sh pressure "$out/$policy-pressure.log" > "$out/$policy-pressure.run" 2>&1
done
for policy in lru adaptive; do
    for fixed in 1 0; do
        for s in mixed128 reuse sequential revisit; do
            log="$out/$policy-$fixed-$s"
            env -u KERNEL -u PAGE_CACHE_IMAGE PAGE_CACHE_POLICY="$policy" PAGE_CACHE_FIXED_256="$fixed" QEMU_MEM=128M \
                bash tools/oscomp/test_page_cache_policy.sh "$s" "$log.log" > "$log.run" 2>&1
        done
    done
done
for arch in riscv64 loongarch64; do
    ARCH="$arch" QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$out/$arch-reclaim.log" > "$out/$arch-reclaim.run" 2>&1
done
```

**RV64 单核策略。** 新场景 4/4 通过。两组都按步长 17 遍历冷页，逐页核对全部 4 字节标记。热点统计只计冷读后的重访。`hot_stride` 使用 32 MiB EXT4，预热 128 页两遍，做三轮 1,024 页冷读和 128 页重访。`pressure` 使用独立 112 MiB EXT4，预热一遍，读 20,480 个冷页后重访一遍。固定组核对起止均为 256 页且全命中。256 MiB 动态组核对两次容量均在 257～16,384 页内，命中加未命中为 128。两组都要求淘汰增量为正。

| 串口日志 | 起止容量（页） | 淘汰增量 | 热命中 / 未命中 | refault 增量 | 读取扇区（512 B） | 耗时（µs） |
|---|---:|---:|---:|---:|---:|---:|
| `lru-hot.log` | 256 → 256 | 2,970 | 384 / 0 | 0 | 25,608 | 835,162 |
| `adaptive-hot.log` | 256 → 256 | 2,970 | 384 / 0 | 0 | 25,608 | 761,022 |
| `lru-pressure.log` | 16,384 → 16,384 | 4,378 | 0 / 128 | 0 | 165,896 | 5,167,409 |
| `adaptive-pressure.log` | 16,384 → 16,384 | 4,378 | 0 / 128 | 0 | 165,896 | 5,325,935 |

四个原场景 × 两种策略 × 两种容量共 16/16 通过。固定 `mixed128` 的 lru 热未命中 384 次，adaptive 热命中 384 次、旁路 2,766 次。`reuse` 各命中 256 次，`revisit` 各热命中 128 次。128 MiB 动态组的八次运行容量均为 15,147 页，全部零淘汰。零淘汰检查仅用于两个新场景。

**四核映射压力。** 两端均确认四核上线、映射持有期间数据正确、分片旁路、解除映射后回收与重读，均有 `page-cache-mapping-ok`、`page-cache-reclaim-ok` 和退出码 0。

| 串口日志 | 内存 / 策略 | 容量变化（页） | 直接回收（页） | pinned 变化（页） | 重读未命中 |
|---|---|---:|---:|---:|---:|
| `riscv64-reclaim.log` | 128 MiB / adaptive | 15,091 → 276 | 29 | 1,850 → 58 | 207 |
| `loongarch64-reclaim.log` | 256 MiB / lru | 16,384 → 256 | 229 | 1,815 → 23 | 707 |

**预期失败与边界。** 改动前用上述 lru 参数分别调用两个新场景，均报“未知负载”并退出 1，见 `pre-{hot_stride,pressure}.run`。改动后 34 个反例均退出 1，两个正对照退出 0。

- QEMU 实跑拒绝了场景盘错误、策略不符、动态内核运行热点、固定内核运行压力以及冷页 17 中部 4 字节损坏。动态热点因零淘汰触发探针 panic，内核仍打印退出码 0，脚本判失败。另验证了错误的内存和容量开关会在启动前被拒绝。
- 串口回放逐项删除 14 个数值字段，模拟零淘汰、起止容量错误、热计数错误、无结果或重复结果、panic、退出异常和超时。动态重访 1 命中、127 未命中的合成对照通过。旧盘若缺 `capacity` 或 `endcap` 需重新建盘。

本机留档为 `.logs/pr64-bf0d0898/`，起点见 `start.status`、`start.patch`、`start.tar`。以上日志在 `out/`，另有 `start.sha256`、`source.sha256`、`verified.txt`、`serial.sha256`、`negative.sh`、`negative.txt` 和 `negative/`。核对 ELF 架构、探针标记、Cargo 特性和 RV64 重新导出的四个内核镜像。`pilot/` 为整理冷读函数前的预跑。正式 22 项无失败，RV64 构建有原有的 `page_table.rs:183` 重复导入 `Ordering` 警告。每项仅一次采样，耗时含内容校验。未测 LA64 或多核策略耗时、实体机和整盘计分。

### PR-65　单次映射锁页（2026-12-14）

起点为 `bf0d0898` 加工作区 PR-62～64。按当前内容打包 286 个跟踪文件，在 Linux 容器的独立目录构建，使用 QEMU 10.0.2、RV64 nightly-2022-08-05 和 LA64 Rust 1.98.1。起点和日志在本机 `.logs/pr65-bf0d0898/`，下列文件名相对 `out/`。

| 检查 | 起点 | 修改后 |
|---|---|---|
| RV64、LA64 单核 `mmap_vma_test` 的 1 MiB 匿名 `MAP_LOCKED` | `VmLck` 为 0 kB，首尾驻留位 (0, 0)，子用例 8 退出 -6 | 1024 kB，首尾驻留位 (1, 1)，解除映射后回到 0 kB |
| 评测盘 RV64 musl、glibc 原版 `mmap14` | 均为 TFAIL，预期 1024K 实际 0K，退出 1 | 均为 TPASS，退出 0 |
| 双架构 mmap/VMA 完整脚本 | 旧内核加最终探针，两端均在锁页组失败 | 默认单核、四核加 LOCKDEP、单核共享零页共 6/6 通过 |
| 双架构默认单核 fork/COW | 本轮未跑旧版 | 2/2 通过，含 OOM 回滚 |

零额度且无有效能力时返回 `EPERM`，具备能力时可锁定 `PROT_NONE` 且不驻留。非整页长度向上取整，超额固定替换返回 `EAGAIN` 并保留原数据与锁，等额替换可成功。跨文件尾的两页共享映射锁定 8 kB，首尾驻留位 (1, 0)。后续普通映射保持延迟分配。`MCL_FUTURE | MCL_ONFAULT` 下显式锁页计费但保留冷页。Linux 对照见 `linux.c` 与 `linux.log`。

复跑入口见 [后续计划](superpowers/plans/2026-12-14-hexixi-mm-pr65-69.md#回归入口)。宿主 `cargo +stable test --locked -p hx-mm-types -p hx-abi` 共 16 项通过。客机命令与镜像摘要见 `check.sh`、`verified.txt`，串口见 `red-final-*.log`、`final-*.log`、`smp-*.log`、`zero-*.log` 和 `fork-*.log`。用 debugfs 从 `../images/sdcard-rv.img` 提取两版 `mmap14`，复用 PR-63 的 BusyBox、加载器与 libc 在独立 EXT4 子集盘执行，见 `red-rv-ltp.log` 和 `final-rv-ltp.log`。未跑 LA64 原版 LTP、整盘计分和实体机。

### PR-66　mmap 建图时预填充（2026-12-14）

基线为 `feat/mm-architecture` 的 `bf0d0898` 加未提交的 PR-62～65，起点有 18 个已修改文件和 10 个未跟踪计划文件。按工作区内容打包 286 个跟踪文件，在 WSL2 Linux 容器的 `/tmp/tmp.oIxnfbiiTd/repo` 构建。QEMU 10.0.2，RV64 使用 nightly-2022-08-05，LA64 使用 Rust 1.98.1 和 `/opt/la-cc`。容器无 stable，首条命令在 Windows 仓库根目录用独立 `CARGO_TARGET_DIR` 执行，16 项通过（`host.log`）。

```bash
cargo +stable test --locked -p hx-mm-types -p hx-abi

# 以下在 Linux 构建副本根目录执行
set -eu
unset KERNEL USER_BIN_DIR SMP LOCKDEP QEMU_SMP SHARED_ZERO_PAGE FORK_BENCH_ONLY QEMU
export LA64_CC=/opt/la-cc QEMU_TIMEOUT=75
out=$(mktemp -d)
echo "$out"
for arch in riscv64 loongarch64; do
    ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-default.log"
    ARCH="$arch" SMP=1 LOCKDEP=1 QEMU_SMP=4 bash tools/oscomp/test_mmap_vma.sh "$out/$arch-smp.log"
    ARCH="$arch" SHARED_ZERO_PAGE=1 bash tools/oscomp/test_mmap_vma.sh "$out/$arch-zero.log"
    ARCH="$arch" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$arch-fork.log"
done
```

**自编探针。** 双架构旧内核的普通映射均为 `00`，仅加 P 仍为 `00`，预期 `11`。两次均在首次读写前断言失败，子进程退出 -6，脚本退出 1（`*-red.log`）。修改后 mmap/VMA 6/6 通过，四核组均有 4 个 hart 上线。默认单核 fork/COW 2/2 通过，含 OOM 回滚。逐个移除 12 个成功标记的串口回放均被脚本拒绝（`markers.txt`）。

每组新建 4097 字节私有可写匿名映射，P 为 `MAP_POPULATE`，N 为 `MAP_NONBLOCK`，L 为 `MAP_LOCKED`。表内每格为首次访问前两页的 `mincore` 位。六次客机运行的 24 种组合均与 Linux 6.6.87.2 的 `linux.c` 对照一致。客机各次均返回 `0x10000000`，两页初值均为 0，首字节写 X 后读回 X。

| 锁页策略 | 无 P/N | P | N | P+N | VmLck | DONTNEED |
|---|---|---|---|---|---|---|
| 无 | 00 | 11 | 00 | 00 | 0 kB | 返回 0，驻留变为 00，重读为 0 |
| L | 11 | 11 | 11 | 11 | 8 kB | -22 |
| FUTURE | 11 | 11 | 11 | 11 | 8 kB | -22 |
| FUTURE + L | 11 | 11 | 11 | 11 | 8 kB | -22 |
| FUTURE + ONFAULT | 00 | 00 | 00 | 00 | 8 kB | -22 |
| FUTURE + ONFAULT + L | 00 | 00 | 00 | 00 | 8 kB | -22 |

禁用有效 `CAP_IPC_LOCK`，软限额为两页。各锁页组再申请一页均返回 `EAGAIN`，解除映射后均回到 0 kB。以下普通 P 映射的锁页额度不变。

| 场景 | 返回值和驻留位 | 内容或后续行为 |
|---|---|---|
| 共享匿名 | `0x30000000`，11 | 初值 0、0，写 S 后 DONTNEED，重读 S |
| PROT_NONE | `0x30000000`，0 | 直接读 SIGSEGV，改为可读后为 0 |
| 私有可写文件，偏移 4096 | `0x30000000`，11 | 初值 B、C，私有页写 X，同偏移共享映射仍为 B |
| 共享文件，偏移 16384，跨 EOF | `0x30000000`，10 | 第 11 字节 E，紧接着为 0，下一页 SIGBUS。立即 FUTURE 下同一请求返回 `ENOMEM`，未占额度 |
| 256 MiB 客机映射 1 GiB | `0x40000000`，首尾 10 | 串口报告拒绝分配。先解除中段，首尾读 0，尾页写 Z 后读回 Z，VmLck 为 0 kB |

带 P 的无效 fd、非对齐偏移、只读 fd 共享写、固定地址冲突分别返回 `EBADF`、`EINVAL`、`EACCES`、`EEXIST`。

**原版 LTP 20240524。** 用 debugfs 从 `../images/sdcard-rv.img` 提取 musl、glibc 的 `mmap12`，复用 PR-65 子集盘的 BusyBox、加载器和 libc，另建 EXT4 盘。两版在本轮新旧 RV64 单核上均于 `mmap12.c:64` 报 TFAIL、退出 1（`pre-rv-ltp.log`、`final-rv-ltp.log`）。建图已成功，procfs 的进程文件列表没有 `pagemap`，打开 `/proc/self/pagemap` 返回 `ENOENT`，未到按虚拟页索引读取 8 字节项并检查 bit 63 的步骤。该程序遇缺页仅打印 TINFO，后续复测仍需核对逐页输出。PR-65 的 `mmap14` 结果仅属历史记录。本轮未跑 LA64 原版 LTP、整盘计分或实体机。

**留档。** Linux 输出目录 `/tmp/tmp.TiqbrTvuxD` 已复制到本机 `.logs/pr66-bf0d0898/out/`。上级目录有 `start.status`、`start.patch`、`start.tar`、`host.log` 和 `disk.txt`。正式记录见 `matrix.sh`、`*.run`、`*.log`、`*.verify` 和 `verified.txt`，`pilot/` 为调整断言时机前的预跑。启动前比对内核与构建产物、Cargo 特性、ELF 架构及 EXT4 中的 runner 和探针。新旧内核使用相同探针，SHA-256 前 12 位为 RV64 `058f39e2c6aa`、LA64 `c113d7b56880`。保留 RV64 的 `Ordering` 重复导入及 LA64 fork 探针的编译警告。

### PR-67　只读 pagemap 驻留位与原版 mmap12（2026-12-14）

**基线。** `feat/mm-architecture` 的 `bf0d0898` 加工作区已有 18 个修改文件，含 PR-66。保留未跟踪的 10 个计划文件。用起始快照的内核配本轮探针，RV64、LA64 均先通过 `mmap-vma-populate-ok`，随后 `pagemap open=-2`（ENOENT），断言失败。两份 `*-red.log` 的 idle 退出码仍为 0，脚本均判失败。本节数据为本轮实测。

**复跑。** 宿主 Windows 用独立 `CARGO_TARGET_DIR` 执行首条测试，hx-abi 6 个单元测试、2 个布局测试及 hx-mm-types 8 个单元测试均通过。WSL2 的 Debian 容器 `hx-pr50` 无 stable，其余命令在独立的 Linux 仓库副本根目录执行。QEMU 10.0.2，RV64 nightly-2022-08-05，LA64 Rust 1.98.1，`/opt/la-cc` 调用 Zig 的 loongarch64-linux-musl 入口。mmap 均 256 MiB，fork 为 RV64 128 MiB、LA64 256 MiB。

```bash
set -eu
cargo +stable test --locked -p hx-mm-types -p hx-abi
unset KERNEL USER_BIN_DIR SMP LOCKDEP SHARED_ZERO_PAGE QEMU_SMP FORK_BENCH_ONLY QEMU
export LA64_CC=/opt/la-cc QEMU_TIMEOUT=75
out=$(mktemp -d)
echo "$out"
for arch in riscv64 loongarch64; do
    ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-default.log"
    ARCH="$arch" SMP=1 LOCKDEP=1 QEMU_SMP=4 bash tools/oscomp/test_mmap_vma.sh "$out/$arch-smp.log"
    ARCH="$arch" SHARED_ZERO_PAGE=1 bash tools/oscomp/test_mmap_vma.sh "$out/$arch-zero.log"
    ARCH="$arch" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$arch-fork.log"
done
```

**自编探针。** 双架构 8 组脚本全部通过。下表列出启动内核和探针的 SHA-256 前 12 位。每次检查 ELF 架构、Cargo 特性、启动参数、EXT4 中的 runner 和测试程序，RV64 重新 objcopy 比对，LA64 直接比对 ELF。所有内核含 `oscomp_runner`。四核均见 hart 0～3 上线，零页组仅额外开启 `shared_zero_page`。

| 架构 | 旧单核 | 新单核及 fork | SMP + LOCKDEP | 共享零页 | 新旧同版 mmap 探针 |
|---|---|---|---|---|---|
| RV64 | f0ac17b44869 | 074c8e2f8dd0 | 3bf7b74558d7 | 0029f96436ed | fe56d7ee814b |
| LA64 | 9e1f623305a4 | bc762ce08e04 | 7a94248343b6 | 53a491ab0666 | 83eaccf0129c |

- 6 次 mmap 回归均通过 PR-66 的 24 组组合及 `mmap-vma-pagemap-ok populate=256/256`。自建 1 MiB 私有可写文件映射，指定 `MAP_POPULATE`，访问内容前逐页断言整个 64 位项等于 `1 << 63`，并逐页核对 `mincore`。从通过日志移除任一必需标记均被脚本拒绝（13 项）。
- 同一 fd 重定位检查私有匿名页从 000 到 010，DONTNEED 后回到 000。重新写入再解映射中页，两侧写入后跨空洞读得 101，全部解映射后为 000。另验固定栈页、连续读、pread 不移动游标、跨用户缓冲页界、父子共享游标、继承与重开目标、拒绝打开其他 PID 和打开者退出后 EOF。两次完整 fork/COW 回归均通过隔离、clear-tid 和缺帧回滚检查。
- 按 [Linux pagemap 文档](https://docs.kernel.org/admin-guide/mm/pagemap.html) 定位与检查 bit 63。Linux 6.6.87.2 实测偏移 1 可定位，读取时报 EINVAL，非整项长度也报 EINVAL，对齐的远端越界读为 EOF，只读 fd 写入报 EBADF。客机另验末项短读、负 pread、接近有符号偏移上限的读取，以及按现有 procfs 约定拒绝写模式和截断打开（EROFS）。

**官方盘原版 LTP 20240524。** `../images` 只有 `sdcard-rv.img` 及其 xz 包。用 debugfs 从 `/{musl,glibc}/ltp/testcases/bin/mmap12` 提取原版 RISC-V ELF（SHA-256 前缀依次为 `c6b898cdda64`、`e1dd4dd154d6`），连同盘内 BusyBox、加载器、libc 和本轮 runner 新建 32 MiB EXT4 子集盘 `d624bb8650a5`，回读比对后只读启动。在 Linux 留档目录运行 `for v in red default smp zero; do bash logs/ltp.sh "$v"; done`。每格分别给出 musl / glibc 的程序结果。

| RV64 内核 | 退出码 | TPASS 次数 | All pages are present 次数 | 逐页 is not present 次数 | 串口 |
|---|---|---|---|---|---|
| 旧单核 | 1 / 1 | 0 / 0 | 0 / 0 | 未执行检查 | `red-rv-ltp.log` |
| 新单核 | 0 / 0 | 1 / 1 | 1 / 1 | 0 / 0 | `default-rv-ltp.log` |
| 四核 LOCKDEP | 0 / 0 | 1 / 1 | 1 / 1 | 0 / 0 | `smp-rv-ltp.log` |
| 共享零页 | 0 / 0 | 1 / 1 | 1 / 1 | 0 / 0 | `zero-rv-ltp.log` |

旧版两库均在 `mmap12.c:64` 报 TFAIL、ENOENT。原版缺页只打印 TINFO，表内分别统计逐页提示和第 90 行全驻留提示，第 114 行 TPASS 另验文件内容。未测 LA64 原版（缺官方盘）、整盘计分和实体机。

**留档与排错。** Linux 目录 `/tmp/tmp.IAT7b9dpyO/{repo,logs}`，本机 `.logs/pr67-bf0d0898/` 保存起点 `start.status/patch/tar`、`host.log`、`disk.txt`。其 `logs/` 下有 `matrix.sh`、`*.run`、`*.log`、`*.verify`、`linux.py`、`ltp.sha256`、`markers.txt` 和 `verified.txt`。补测退出行为后还原旧源码时，tar 时间戳导致 RV64 一次复用候选产物（`pilot/stale.*`，已排除）。刷新源码时间戳重编，确认两架构旧镜像与最初留存的旧内核逐字节一致。保留 RV64 的 Ordering 重复导入和 LA64 fork 探针的既有编译警告。

### PR-68　已有映射的 MADV_POPULATE_READ / WRITE（2026-12-14）

**基线与复跑。** `feat/mm-architecture` 的 `bf0d0898` 加工作区已有 21 个修改文件（含 PR-65～67），保留 10 个未跟踪计划文件。打包起点的 286 个跟踪文件。WSL2 容器 `hx-pr50` 的 `/tmp/tmp.cdxtoHmjs7/` 下，`repo` 构建旧内核，`candidate` 独立构建候选内核。最终对照共用候选的 `user` 目录和新版检查脚本。两架构的旧内核都通过 PR-67 后在独立子进程打印 `22/23 rc=(-22, -22) resident=(0, 0)`，子进程退出 -6，尽管 idle 退出 0，脚本均判失败。新内核同一探针得到 `(0, 0)` 和 `(1, 1)`。

容器只有 nightly-2022-08-05 和 1.98.1。首条在 Windows 根目录用独立 `CARGO_TARGET_DIR` 执行，hx-abi 6 项单元、2 项布局和 hx-mm-types 9 项单元测试全过。其余在 Linux 副本根目录执行，QEMU 10.0.2，LA64_CC 为 Zig 的 loongarch64-linux-musl 包装器。两端 mmap 均为 256 MiB，fork 分别为 128 / 256 MiB。

```bash
cargo +stable test --locked -p hx-mm-types -p hx-abi

set -eu
unset KERNEL USER_BIN_DIR KERNEL_OUT LA_KERNEL_OUT SMP LOCKDEP SHARED_ZERO_PAGE QEMU_SMP FORK_BENCH_ONLY QEMU QEMU_MEM CARGO_TARGET_DIR
export LA64_CC=/opt/la-cc QEMU_TIMEOUT=75
out=$(mktemp -d)
echo "$out"
for arch in riscv64 loongarch64; do
    ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-default.log"
    ARCH="$arch" SMP=1 LOCKDEP=1 QEMU_SMP=4 bash tools/oscomp/test_mmap_vma.sh "$out/$arch-smp.log"
    ARCH="$arch" SHARED_ZERO_PAGE=1 bash tools/oscomp/test_mmap_vma.sh "$out/$arch-zero.log"
    ARCH="$arch" FORK_BENCH_ONLY=0 bash tools/oscomp/test_fork_cow.sh "$out/$arch-fork.log"
done
```

**镜像与结果。** mmap/VMA 6/6、完整 fork/COW 2/2 通过，含隔离、clear-tid 和缺帧回滚。下表为 SHA-256 前 12 位。每次启动前比对内核产物（RV64 重新 objcopy，LA64 直接比较 ELF）、ELF 架构、Cargo 特性、QEMU 参数及从 EXT4 回读的 runner 和探针。所有配置均含 `oscomp_runner`。四核均见 hart 0～3 上线，零页组仅额外启用 `shared_zero_page`。两架构使用同一探针源码 `a97d67535d43`。从 RV64 通过日志逐一删除 14 个必需标记，含 `mmap-vma-madv-populate-ok`，脚本全部拒绝。

| 架构 | 旧单核 | 新单核及 fork | 四核 LOCKDEP | 共享零页 | 新旧同版 mmap 探针 |
|---|---|---|---|---|---|
| RV64 | e642f1a5443f | c2b184ad31c4 | 8677d38dd161 | c2af2d110b9a | 7473e77f55ea |
| LA64 | e17e98525999 | d624b1f5e99d | 40c394c3a882 | 4ef284e466f6 | fe6d0a4cb818 |

**errno 和驻留。** 对照 [madvise(2)](https://man7.org/linux/man-pages/man2/madvise.2.html) 和 x86_64 Linux 6.6.87.2 WSL2 自编探针。表内返回值统一为负 errno，按 READ / WRITE 排列。数字串按地址升序，`-` 表示空洞。客机在访问内容前用 mincore 断言。Linux 同时读 pagemap bit 63，文件首个有效页在 advice 前 mincore 已为 1，PTE 驻留位仍为 0。

| 场景 | Linux | HeXiXi 两架构 | 驻留或内容 |
|---|---|---|---|
| 对齐零长，包括地址 0 | 0 / 0 | 0 / 0 | 不触页 |
| 未对齐含零长、长度取整溢出、地址加长度回绕 | -22 / -22 | -22 / -22 | EINVAL |
| 私有匿名可读写 | 0 / 0 | 0 / 0 | 各一页由 0 到 1，初值为零 |
| 只读、只写、PROT_NONE | 0 / -22，-22 / 0，-22 / -22 | 同 Linux | 权限不符不新增驻留，另验 mprotect 后只写、恢复读写 |
| 整段空洞、三页中间空洞 | -12 / -12 | -12 / -12 | 后者长度 8193，`0-0 → 1-1` |
| 三页中间 PROT_NONE | -22 / -22 | -22 / -22 | `000 → 100`，第三页保持冷页 |
| 私有及共享文件，部分尾页后再跨一页 | -14 / -14 | -14 / -14 | 有效尾页和下一页为 `10`，客机偏移 4096，读回 B、C、0，无 SIGBUS |
| MLOCK_ONFAULT | 0 / 0 | 0 / 0 | 客机两页 `00 → 11`，VmLck 保持 8 kB，DONTNEED 仍为 -22，解映射后 0 kB |
| 1 GiB 匿名 WRITE、随后驻留私有 CoW WRITE 和冷文件 READ | 未对宿主施加缺帧压力 | 三次均 -12 | 释放中间页后首尾 `10`，冷文件页仍为 0，释放压力后重试成功 |

**CoW。** 每组 128 个已驻留页。父进程 waitpid 保持原页共享，子进程记录 advice 前、后和首次逐页写入后的 free_frames。下表为默认单核原始值。六次回归均逐页验证父子隔离，私有文件另从 fd 回读全部字节。全局空闲帧计数允许每阶段 ±8 帧噪声。Linux 独立探针用 pagemap bit 56 计独占页，子进程先逐页读入，匿名和文件均得到 READ `0/0/128`、WRITE `0/128/128`。

| 架构 | 匿名 READ | 匿名 WRITE | 私有文件 READ | 私有文件 WRITE |
|---|---|---|---|---|
| RV64 | 61900/61899/61771 | 61769/61638/61638 | 61898/61895/61767 | 61896/61766/61766 |
| LA64 | 61875/61875/61747 | 61745/61617/61617 | 61873/61873/61745 | 61873/61745/61745 |

- 同一文件另建共享映射。私有页 WRITE 后、首次写入前，共享页改 S，私有页仍为 A。耗尽可分配帧后，已准备页首次写 Z 成功，相邻未准备页 WRITE 报 ENOMEM。启用共享零页时，128 页匿名区 READ、WRITE、首次存储的耗帧为 RV64 `2/128/0`、LA64 `3/129/0`。
- 并发线程对 512 页文件执行 WRITE，主线程观察到首页驻留后分别解除末页、撤销末页权限或固定替换整个区间。普通单核与零页组均先完成，四核组两架构三项均返回 EAGAIN。另在 `interleave` 副本中只加一处让出 CPU，定位到末页加载完成、重新加锁之前，两架构单核各三项均为 EAGAIN。重新映射后读零，恢复读权限后读 F，固定替换后 512 页全冷。插桩未进入正式构建。

**留档和缺测。** 本机 `.logs/pr68-bf0d0898/` 保存起点 `start.status/patch/tar` 和宿主 `host.log`。其 `out/` 对应容器 `/tmp/tmp.cdxtoHmjs7/out/` 的日志与脚本，内核镜像留在容器。见 `linux.py`、`linux-cow.py` 及同名日志，`red.sh`、`matrix.sh`、`boot`、`*.run/log/verify`、`verified.txt`、`markers.txt`、`interleave.sh/diff` 和 `candidate.sha256`。预跑的 mincore 数组初值推断成 i32，固定替换检查误报，改为 u8 后新旧全量重跑（原日志 `pilot/bitmap/`）。Linux 预跑中 fork 后私有文件子页表未全部驻留，补上子进程预读。宿主新增测试曾检出软件标志泄入 PTE 的 V 位，修正后通过。保留 RV64 重复导入 Ordering 和 LA64 fork 探针的既有警告。

本轮为自编探针和仓库回归。本地 LTP 20240524 的 `syscalls/madvise` 源码未匹配到两个 advice 名称，未跑原版 LTP、整盘计分或实体机。前节原版 mmap12、mmap14 均为历史数据。下一轮以当前未提交工作区重新打包，保留 PR-65～68，继续使用独立构建目录和匹配探针。

### PR-69　预填充与页缓存回收的混合负载（2026-12-14）

**结果。** RV64、LA64 各 1 核和 4 核，32 组功能检查、160 次独立计时启动全部通过，正式组无 SKIP。四种配置中，读负载的总耗时中位数均以 `MADV_POPULATE_READ` 最低，私有写负载均以 `MAP_POPULATE` 最低。两者分别把大部分首次访问成本移到 advice 和建图。每组首次扫描都读了相同数量的扇区，预填充没有减少这段 I/O。保留默认动态 LRU，未改内核和构建默认值。

**基线与环境。** `bf0d0898` 加工作区已有 24 个修改文件，保留 10 个未跟踪计划文件。按磁盘内容打包 286 个跟踪文件，工作副本位于 WSL2 Linux 容器 `hx-pr50` 的 `/tmp/tmp.QgcDVapROf/repo`。从空构建目录开始，无外部内核和旧测试盘。QEMU 10.0.2，RV64 Rust nightly-2022-08-05、riscv64-linux-gnu-gcc，LA64 Rust 1.98.1、`/opt/la-cc`（Zig loongarch64-linux-musl）。均为 release、`oscomp_runner`、LOCKDEP 和共享零页关闭，四核额外启用 `smp` 并核对 hart 0～3。LA64 给 QEMU 256 MiB，内核 RAM 上界为 `0xff00000`。

**先跑原脚本。** 双架构单核 256 MiB 动态 LRU 的 `test_mmap_vma.sh` 均通过 PR-66 的驻留和内容断言，以及 PR-68 的 `22/23 rc=(0, 0) resident=(1, 1)` 和私有写隔离检查。同配置全量 `test_mem_bench.sh` 修改前后各 2/2 通过，修改后另跑 `--only zero` 2/2。LA64 musl 的 brk 保留原 SKIP。下表 PR-64 各项只跑一次，耗时含校验，不与新负载比较。

| RV64 单核策略 / 场景 | MiB | 起止容量（页） | 热命中 / 未命中 | 淘汰 | 读取扇区 | µs |
|---|---:|---:|---:|---:|---:|---:|
| lru hot_stride | 128 | 256 → 256 | 384 / 0 | 2970 | 25608 | 738410 |
| adaptive hot_stride | 128 | 256 → 256 | 384 / 0 | 2970 | 25608 | 783393 |
| lru pressure | 256 | 16384 → 16384 | 0 / 128 | 4378 | 165896 | 5165834 |
| adaptive pressure | 256 | 16384 → 16384 | 0 / 128 | 4378 | 165896 | 5407107 |

四核原版 `test_page_cache_reclaim.sh` 两次均见旁路 32、映射校验和重读通过。该脚本 RV64 默认显式选 adaptive，LA64 走默认 LRU，均为动态容量。没有在 LA64 或四核上运行单核 RV64 策略脚本。

| 架构 / 策略 | MiB | 容量（页） | 直接回收页 | pinned（页） | 释放后驻留页 | 重读未命中 |
|---|---:|---:|---:|---:|---:|---:|
| RV64 adaptive | 128 | 15091 → 268 | 28 | 1850 → 58 | 1658 | 208 |
| LA64 lru | 256 | 16384 → 266 | 6 | 1815 → 23 | 1348 | 483 |

#### 复跑

在 Linux 的 HeXiXi 根目录执行，先按构建指南准备工具链。下列命令按本机 LA64 包装器路径设置。每次 `--populate` 传入一个尚不存在的目录。第 0 轮只做功能检查，后续轮次每个样本重新建盘和启动 QEMU。每轮先读后写，两个场景均按 `lazy map read write` 左移轮次模 4 的顺序运行。预检缺失的模式会单列 SKIP，后续轮次排除。反例回放需要读场景 map 的成功日志。

```bash
set -eu
unset KERNEL PAGE_CACHE_IMAGE USER_BIN_DIR QEMU QEMU_MEM QEMU_SMP SMP LOCKDEP SHARED_ZERO_PAGE
unset PAGE_CACHE_POLICY PAGE_CACHE_FIXED_256 KERNEL_OUT LA_KERNEL_OUT CARGO_TARGET_DIR
export LA64_CC=/opt/la-cc QEMU_TIMEOUT=90
out="$(mktemp -d)"
echo "$out"
for arch in riscv64 loongarch64; do
 ARCH="$arch" bash tools/oscomp/test_mmap_vma.sh "$out/$arch-vma.log" >"$out/$arch-vma.run" 2>&1
done
for policy in lru adaptive; do
 env -u KERNEL -u PAGE_CACHE_IMAGE PAGE_CACHE_POLICY="$policy" PAGE_CACHE_FIXED_256=1 QEMU_MEM=128M bash tools/oscomp/test_page_cache_policy.sh hot_stride "$out/$policy-hot.log" >"$out/$policy-hot.run" 2>&1
 env -u KERNEL -u PAGE_CACHE_IMAGE PAGE_CACHE_POLICY="$policy" PAGE_CACHE_FIXED_256=0 QEMU_MEM=256M bash tools/oscomp/test_page_cache_policy.sh pressure "$out/$policy-pressure.log" >"$out/$policy-pressure.run" 2>&1
done
for arch in riscv64 loongarch64; do
 env -u KERNEL ARCH="$arch" QEMU_SMP=4 bash tools/oscomp/test_page_cache_reclaim.sh "$out/$arch-reclaim.log" >"$out/$arch-reclaim.run" 2>&1
done
for arch in riscv64 loongarch64; do
 QEMU_MEM=256M LOCKDEP=0 bash tools/oscomp/test_mem_bench.sh "$arch" 1 "$out/$arch-mem.log" >"$out/$arch-mem.run" 2>&1
done
bash -n tools/oscomp/test_mem_bench.sh
mkdir "$out/pilot" "$out/formal" "$out/post"
for stage in pilot formal; do
    rounds=1
    if [ "$stage" = formal ]; then rounds=5; fi
    for cores in 1 4; do
        for arch in riscv64 loongarch64; do
            name="$out/$stage/$arch-$cores"
            bash tools/oscomp/test_mem_bench.sh "$arch" "$cores" "$name" --populate "$rounds" >"$name.run" 2>&1
            if [ "$stage" = formal ] && [ -f "$name/read-map-1.log" ]; then
                python3 -B tools/oscomp/test_check_populate.py "$name" "$arch" "$cores"
            fi
        done
    done
done
for arch in riscv64 loongarch64; do
    QEMU_MEM=256M LOCKDEP=0 bash tools/oscomp/test_mem_bench.sh "$arch" 1 "$out/post/$arch-all.log"
    QEMU_MEM=256M LOCKDEP=0 bash tools/oscomp/test_mem_bench.sh "$arch" 1 "$out/post/$arch-zero.log" --only zero
done
```

#### 混合负载与采样方法

复用 `test_mem_bench.sh` 编译、启动和 waitpid 检查，新增独立 `tests/populate.c`，原匿名基准、RV64 策略探针和回收脚本的场景与断言不变。新入口固定 256 MiB、LRU、`page_cache_fixed_256`，LA64 显式传 `LA_FEATURES`，每次读取 `/proc/page_cache` 都核对实际策略和容量。核对 Cargo 特性与 ELF 架构后，从 RV64 ELF 重新 objcopy、LA64 直接对 ELF 求哈希，与脚本记录的内核一致。以下 SHA-256 取前 12 位。

| 配置 | 内核 | C 探针 |
|---|---|---|
| RV1 | a509d3f0caa6 | c183d300005d |
| LA1 | b5fa98c3b822 | aa202826974a |
| RV4 | 9fce101a607b | c183d300005d |
| LA4 | 1bc3c29f6622 | aa202826974a |

- 32 MiB 只读 EXT4 盘。文件 640 页，每页重复 1024 个小端 32 位字 `0x10000 + 页号`。预热匿名系统调用包装函数和统计路径，读页 128～383 填充缓存，再逐页连读两次 128～143。目标 0～127 保持冷。每段页序为 `起点 + (17 × i) % 页数`。内核自行决定预填充顺序。四核同样只有一个探针线程。
- 读写都用 512 KiB、`MAP_PRIVATE`、`PROT_READ | PROT_WRITE`，让 WRITE advice 在纯读负载上也合法。lazy 不预填，map 带 `MAP_POPULATE`，read / write 分别在普通映射后执行 advice 22 / 23。首次读每页首字或直接写入该字的按位反值。写路径不先读再改。
- 功能启动检查 mmap 成功、advice 返回 0、首次访问前逐页 mincore 和已预填内容。建图后 / advice 后驻留分别为 lazy 0/0、map 128/128、read 和 write 0/128。read 增加 128 个 pinned，map 与 write 在可写私有映射上已分配私有帧，新增 pinned 为 0。零驻留且请求被忽略，或不支持返回 EINVAL / ENOSYS 时跳过该模式。部分驻留、错误内容或其他异常均判失败。
- 计时启动用 CLOCK_MONOTONIC 连续采样，从 mmap 前到首次遍历结束。无 advice 记 0。端到端总耗时按首尾时间戳直接相减，逐次校验等于三段之和。中间不做 mincore、统计、内容校验或打印。预热、访问后校验、解映射和再施压均在计时外。冷启动指新客机，未清宿主文件缓存。
- 所有 192 次正式启动在首次访问后均驻留 128 页。从预热结束到首次遍历结束，页缓存命中 / 未命中为 0/128，EXT4 读取 1024 个 512 B 扇区，淘汰 128 页。随后重访 16 个热点，逐字核对文件和映射，再 munmap。对新页 384～639 各连读两次，实测再淘汰 256 页。最后重读目标，均为 128 次未命中、1024 个扇区，所有原始字一致。这是容量淘汰，低内存直接回收由上面的四核原脚本单独测量。

#### 分阶段耗时

单位 µs，逐组 n=5。每格为中位数 [最小值–最大值]，五次相同只写一个值。各列独立取中位数。RV / LA 后的数字为核数，中文读写为访问方式，英文为预填充模式。

| 配置 / 访问 / 模式 | mmap | advice | 首次访问 | 端到端 |
|---|---:|---:|---:|---:|
| RV1 读 lazy | 257.2 [232.4–301.7] | 0 | 34771.4 [27874.8–42340.6] | 35027.7 [28107.2–42642.3] |
| RV1 读 map | 22359.8 [18612.6–29259.7] | 0 | 86.1 [80.2–94] | 22445.9 [18692.8–29353.7] |
| RV1 读 read | 247.9 [239.3–569.8] | 20326.2 [18365.6–29422.6] | 78.4 [71–120.5] | 20656.4 [18680.4–30112.9] |
| RV1 读 write | 251.7 [248.1–272.4] | 21348.7 [18988.4–29133.9] | 82.2 [77.8–160.6] | 21757.6 [19317.9–29502.3] |
| RV1 写 lazy | 249.2 [246.9–577.7] | 0 | 34767.8 [30202–55322.6] | 35014.7 [30451.2–55900.3] |
| RV1 写 map | 21655.9 [19349.8–25700.8] | 0 | 82.2 [77.6–93.2] | 21737.7 [19427.4–25783] |
| RV1 写 read | 247.6 [237.5–255.6] | 22841.4 [19622.1–22981.7] | 2773.4 [2374.3–2964] | 25870.4 [22238.5–26155.8] |
| RV1 写 write | 266.6 [234.6–273] | 23218.5 [21006.1–24933.1] | 77.8 [77.7–121.1] | 23566.8 [21352.8–25327.2] |
| LA1 读 lazy | 264.85 [242.64–283.12] | 0 | 14793.06 [14098.9–16592.18] | 15057.91 [14341.54–16857.65] |
| LA1 读 map | 13615.46 [13187.97–15464.79] | 0 | 108.27 [98.63–303.71] | 13714.09 [13296.24–15768.5] |
| LA1 读 read | 266.69 [244.68–293.7] | 11836.91 [11086.51–13699.93] | 87.58 [84.75–98.25] | 12209.68 [11415.94–14091.88] |
| LA1 读 write | 259.93 [239.16–376.98] | 12549.45 [12074.97–13408.04] | 95.8 [93.04–100.37] | 12902.79 [12411–13782.05] |
| LA1 写 lazy | 264.05 [232.99–284.63] | 0 | 16285.01 [14800.16–18124.44] | 16560.61 [15047.28–18388.49] |
| LA1 写 map | 12423.01 [11840.7–13664.27] | 0 | 94.26 [93.09–101.9] | 12517.27 [11933.79–13759.26] |
| LA1 写 read | 267.49 [251.47–319.12] | 11680.18 [10706.37–13373.58] | 2075.58 [1941.11–2522.89] | 13991.42 [12898.95–16187.07] |
| LA1 写 write | 261.46 [246.96–376.19] | 12822.63 [11554.42–15718.56] | 89.39 [87.55–102.2] | 13165.19 [11888.93–16196.95] |
| RV4 读 lazy | 313.9 [292.3–502.1] | 0 | 30912.9 [27468.2–33545.6] | 31205.2 [27926–33855.7] |
| RV4 读 map | 22610.4 [19553.2–27240.3] | 0 | 86.4 [82.1–286.8] | 22695.5 [19635.3–27527.1] |
| RV4 读 read | 469.5 [277.2–798.4] | 18908.2 [18773.1–21256.4] | 78.7 [71.4–84.5] | 19734.9 [19121.7–22034.9] |
| RV4 读 write | 449.3 [302–531.7] | 20557.9 [19902.4–23471.4] | 83.7 [80.8–90.7] | 21133.1 [20288.3–23856.1] |
| RV4 写 lazy | 314.6 [301.2–513] | 0 | 33076.5 [29251.3–34168.3] | 33377.7 [29764.3–34479] |
| RV4 写 map | 20920.2 [19119.6–24448.5] | 0 | 81.6 [78.5–83.6] | 21001.8 [19198.1–24527.5] |
| RV4 写 read | 296.9 [288.1–433.1] | 20036.9 [18752–23850.1] | 2700.2 [2653.7–2907.3] | 23099 [21863.1–26853] |
| RV4 写 write | 337.1 [289.8–696.3] | 20714.7 [20046.5–23022.1] | 76.9 [75.3–92] | 21094 [20458.9–23388.8] |
| LA4 读 lazy | 262.39 [245.83–307.31] | 0 | 14558.54 [14341.71–15538.16] | 14814.38 [14587.54–15845.47] |
| LA4 读 map | 12684.74 [12013.15–14914.9] | 0 | 98.58 [94.18–102.6] | 12785.12 [12109.09–15017.5] |
| LA4 读 read | 277.72 [268.14–296.89] | 11915.21 [11701.19–14424.86] | 87.65 [86.99–99.19] | 12272.84 [12065.9–14820.94] |
| LA4 读 write | 272.71 [248.44–298.37] | 12030.02 [11843.28–12707.96] | 92.83 [91.76–135.31] | 12412.51 [12227.03–13072.43] |
| LA4 写 lazy | 268.99 [260.78–275.55] | 0 | 15231.76 [14720.73–17328.12] | 15500.75 [14996.28–17597.68] |
| LA4 写 map | 12870.94 [11758.78–14005.54] | 0 | 96.17 [93.3–96.46] | 12966.02 [11852.08–14102] |
| LA4 写 read | 273.28 [257.51–316.51] | 12574.34 [11195.48–13228.48] | 2142.59 [2053.78–2301.87] | 15192.72 [13565.71–15553.02] |
| LA4 写 write | 283.49 [275.84–287.29] | 12826.27 [11547.48–13892.03] | 89.6 [86.55–131.24] | 13244.8 [11917.52–14263.36] |

<details>
<summary>全部计时原始值（µs，各列依次为第 1～5 轮）</summary>

| 配置 / 访问 / 模式 | mmap | advice | 首次访问 | 端到端 |
|---|---|---|---|---|
| RV1 读 lazy | 256.3, 285.8, 301.7, 257.2, 232.4 | 0, 0, 0, 0, 0 | 34771.4, 36524.4, 42340.6, 29054.1, 27874.8 | 35027.7, 36810.2, 42642.3, 29311.3, 28107.2 |
| RV1 读 map | 22608, 20901.7, 29259.7, 18612.6, 22359.8 | 0, 0, 0, 0, 0 | 87, 82.3, 94, 80.2, 86.1 | 22695, 20984, 29353.7, 18692.8, 22445.9 |
| RV1 读 read | 247.9, 239.3, 569.8, 257.5, 243.8 | 20326.2, 18893.7, 29422.6, 24373.7, 18365.6 | 82.3, 74.1, 120.5, 78.4, 71 | 20656.4, 19207.1, 30112.9, 24709.6, 18680.4 |
| RV1 读 write | 248.1, 251.7, 272.4, 254.3, 248.3 | 20907.6, 18988.4, 29133.9, 26582.1, 21348.7 | 78.7, 77.8, 96, 82.2, 160.6 | 21234.4, 19317.9, 29502.3, 26918.6, 21757.6 |
| RV1 写 lazy | 282.4, 246.9, 249.2, 246.9, 577.7 | 0, 0, 0, 0, 0 | 41479, 31306.5, 30202, 34767.8, 55322.6 | 41761.4, 31553.4, 30451.2, 35014.7, 55900.3 |
| RV1 写 map | 21655.9, 19349.8, 25041.7, 25700.8, 20598.8 | 0, 0, 0, 0, 0 | 81.8, 77.6, 90.7, 82.2, 93.2 | 21737.7, 19427.4, 25132.4, 25783, 20692 |
| RV1 写 read | 248.7, 237.5, 255.6, 242.1, 247.6 | 22981.7, 22954.3, 22841.4, 19622.1, 20550.2 | 2862.5, 2964, 2773.4, 2374.3, 2473.4 | 26092.9, 26155.8, 25870.4, 22238.5, 23271.2 |
| RV1 写 write | 234.6, 250.4, 273, 266.6, 270.6 | 21724.3, 24246.5, 24933.1, 21006.1, 23218.5 | 77.8, 77.8, 121.1, 80.1, 77.7 | 22036.7, 24574.7, 25327.2, 21352.8, 23566.8 |
| LA1 读 lazy | 283.12, 242.64, 264.85, 246.05, 265.47 | 0, 0, 0, 0, 0 | 15596.07, 14098.9, 14793.06, 14755.7, 16592.18 | 15879.19, 14341.54, 15057.91, 15001.75, 16857.65 |
| LA1 读 map | 13255.7, 13622.49, 13187.97, 15464.79, 13615.46 | 0, 0, 0, 0, 0 | 106.23, 128.96, 108.27, 303.71, 98.63 | 13361.93, 13751.45, 13296.24, 15768.5, 13714.09 |
| LA1 读 read | 244.68, 285.19, 266.69, 293.7, 250.25 | 11086.51, 11836.91, 12231.16, 13699.93, 11097.85 | 84.75, 87.58, 92.94, 98.25, 85.08 | 11415.94, 12209.68, 12590.79, 14091.88, 11433.18 |
| LA1 读 write | 239.16, 273.64, 259.93, 376.98, 242.99 | 12486.09, 13408.04, 12549.45, 13303.34, 12074.97 | 99.31, 100.37, 93.41, 95.8, 93.04 | 12824.56, 13782.05, 12902.79, 13776.12, 12411 |
| LA1 写 lazy | 275.6, 264.05, 284.63, 247.12, 232.99 | 0, 0, 0, 0, 0 | 16285.01, 18124.44, 16529.46, 14800.16, 15496.18 | 16560.61, 18388.49, 16814.09, 15047.28, 15729.17 |
| LA1 写 map | 12017.48, 13664.27, 12424.54, 12423.01, 11840.7 | 0, 0, 0, 0, 0 | 94.2, 94.99, 101.9, 94.26, 93.09 | 12111.68, 13759.26, 12526.44, 12517.27, 11933.79 |
| LA1 写 read | 257.46, 290.6, 319.12, 267.49, 251.47 | 11694.54, 13373.58, 10983.28, 11680.18, 10706.37 | 2039.42, 2522.89, 2075.58, 2124.46, 1941.11 | 13991.42, 16187.07, 13377.98, 14072.13, 12898.95 |
| LA1 写 write | 290.18, 261.46, 376.19, 246.96, 253.17 | 13635.41, 12665.64, 15718.56, 11554.42, 12822.63 | 92.91, 88.17, 102.2, 87.55, 89.39 | 14018.5, 13015.27, 16196.95, 11888.93, 13165.19 |
| RV4 读 lazy | 313.9, 292.3, 457.8, 502.1, 310.1 | 0, 0, 0, 0, 0 | 31501.5, 30912.9, 27468.2, 30072.9, 33545.6 | 31815.4, 31205.2, 27926, 30575, 33855.7 |
| RV4 读 map | 20956.3, 22931.4, 22610.4, 27240.3, 19553.2 | 0, 0, 0, 0, 0 | 86.4, 86.5, 85.1, 286.8, 82.1 | 21042.7, 23017.9, 22695.5, 27527.1, 19635.3 |
| RV4 读 read | 798.4, 440.9, 469.5, 694, 277.2 | 18908.2, 18871.2, 19188.1, 21256.4, 18773.1 | 80.1, 78.7, 77.3, 84.5, 71.4 | 19786.7, 19390.8, 19734.9, 22034.9, 19121.7 |
| RV4 读 write | 531.7, 491.5, 449.3, 302, 305.1 | 21639.4, 20557.9, 19961.9, 23471.4, 19902.4 | 87.5, 83.7, 90.7, 82.7, 80.8 | 22258.6, 21133.1, 20501.9, 23856.1, 20288.3 |
| RV4 写 lazy | 301.2, 314.6, 310.7, 513, 473.9 | 0, 0, 0, 0, 0 | 33076.5, 33914.3, 34168.3, 29251.3, 30413.7 | 33377.7, 34228.9, 34479, 29764.3, 30887.6 |
| RV4 写 map | 19119.6, 20680.7, 20920.2, 21743, 24448.5 | 0, 0, 0, 0, 0 | 78.5, 81.6, 81.6, 83.6, 79 | 19198.1, 20762.3, 21001.8, 21826.6, 24527.5 |
| RV4 写 read | 288.1, 295.1, 296.9, 433.1, 302.7 | 19847.9, 20036.9, 20862.1, 18752, 23850.1 | 2653.7, 2767, 2907.3, 2678, 2700.2 | 22789.7, 23099, 24066.3, 21863.1, 26853 |
| RV4 写 write | 507.5, 337.1, 289.8, 696.3, 303.5 | 20951.2, 20046.5, 23022.1, 20283.2, 20714.7 | 79.6, 75.3, 76.9, 92, 75.8 | 21538.3, 20458.9, 23388.8, 21071.5, 21094 |
| LA4 读 lazy | 255.84, 262.39, 245.83, 295.43, 307.31 | 0, 0, 0, 0, 0 | 14558.54, 15427.71, 14341.71, 14504.34, 15538.16 | 14814.38, 15690.1, 14587.54, 14799.77, 15845.47 |
| LA4 读 map | 12836.66, 12208.21, 14914.9, 12013.15, 12684.74 | 0, 0, 0, 0, 0 | 98.58, 94.18, 102.6, 95.94, 100.38 | 12935.24, 12302.39, 15017.5, 12109.09, 12785.12 |
| LA4 读 read | 268.14, 277.72, 296.89, 269.98, 287.37 | 11763.86, 11701.19, 14424.86, 11915.21, 13082.68 | 87.31, 86.99, 99.19, 87.65, 88.37 | 12119.31, 12065.9, 14820.94, 12272.84, 13458.42 |
| LA4 读 write | 248.44, 267.34, 272.71, 298.37, 289.66 | 11843.28, 11977.7, 12707.96, 12309.36, 12030.02 | 135.31, 92.5, 91.76, 94.21, 92.83 | 12227.03, 12337.54, 13072.43, 12701.94, 12412.51 |
| LA4 写 lazy | 268.99, 267.15, 260.78, 275.55, 269.56 | 0, 0, 0, 0, 0 | 15231.76, 15221.56, 15696.66, 14720.73, 17328.12 | 15500.75, 15488.71, 15957.44, 14996.28, 17597.68 |
| LA4 写 map | 12866.31, 11758.78, 12870.94, 14005.54, 13227.93 | 0, 0, 0, 0, 0 | 96.17, 93.3, 95.08, 96.46, 96.17 | 12962.48, 11852.08, 12966.02, 14102, 13324.1 |
| LA4 写 read | 316.51, 270.76, 257.51, 315.48, 273.28 | 12574.34, 13228.48, 11951.1, 12795.57, 11195.48 | 2301.87, 2053.78, 2142.59, 2195.64, 2096.95 | 15192.72, 15553.02, 14351.2, 15306.69, 13565.71 |
| LA4 写 write | 287.29, 283.49, 275.84, 281.73, 285.27 | 12826.27, 11547.48, 11936.7, 13892.03, 13829.02 | 131.24, 86.55, 89.19, 89.6, 91.59 | 13244.8, 11917.52, 12301.73, 14263.36, 14205.88 |

</details>

#### 占帧、热点与回收

占帧为预热结束时的全局 free_frames 减去当前值，含页表等开销和缓存置换，不能直接当作映射页数。功能组 n=1，列出建图后、advice 后、首次遍历后三次离散值，**采样峰值**取三者和起点 0 的最大值，未测连续峰值。计时组 n=5，表中首次遍历后的占帧、热命中（共 16 次）、解映射前文件核对的未命中（共 128 页）、munmap 解除的 pinned 和净释放帧均为组内五次相同的原始值，即中位数、最小值与最大值相同。文件映射的已跟踪帧可经 `touch_existing` 复用而不增加全局 hits，不能用 128 减去未命中推算该计数器的增量。

| 配置 / 访问 / 模式 | 功能三次占帧 | 采样峰值 | 计时占帧 | 热命中 | 文件未命中 | 解除 pinned | 释放帧 |
|---|---:|---:|---:|---:|---:|---:|---:|
| RV1 读 lazy | 0 / 0 / 16 | 16 | 16 | 14 | 0 | 128 | 0 |
| RV1 读 map | 146 / 146 / 146 | 146 | 146 | 16 | 15 | 0 | 128 |
| RV1 读 read | 0 / 17 / 17 | 17 | 17 | 14 | 0 | 128 | 0 |
| RV1 读 write | 0 / 146 / 146 | 146 | 146 | 16 | 15 | 0 | 128 |
| RV1 写 lazy | 0 / 0 / 145 | 145 | 145 | 16 | 16 | 0 | 128 |
| RV1 写 map | 146 / 146 / 146 | 146 | 146 | 16 | 15 | 0 | 128 |
| RV1 写 read | 0 / 17 / 146 | 146 | 146 | 14 | 15 | 0 | 128 |
| RV1 写 write | 0 / 146 / 146 | 146 | 146 | 16 | 15 | 0 | 128 |
| LA1 读 lazy | 0 / 0 / 9 | 9 | 9 | 16 | 0 | 128 | 0 |
| LA1 读 map | 139 / 139 / 139 | 139 | 139 | 16 | 0 | 0 | 128 |
| LA1 读 read | 0 / 10 / 10 | 10 | 10 | 16 | 0 | 128 | 0 |
| LA1 读 write | 0 / 139 / 139 | 139 | 139 | 16 | 0 | 0 | 128 |
| LA1 写 lazy | 0 / 0 / 138 | 138 | 138 | 16 | 0 | 0 | 128 |
| LA1 写 map | 139 / 139 / 139 | 139 | 139 | 16 | 0 | 0 | 128 |
| LA1 写 read | 0 / 10 / 139 | 139 | 139 | 16 | 0 | 0 | 128 |
| LA1 写 write | 0 / 139 / 139 | 139 | 139 | 16 | 0 | 0 | 128 |
| RV4 读 lazy | 1 / 1 / 16 | 16 | 16 | 14 | 0 | 128 | 1 |
| RV4 读 map | 146 / 147 / 147 | 147 | 146 | 16 | 15 | 0 | 129 |
| RV4 读 read | 1 / 17 / 18 | 18 | 17 | 14 | 0 | 128 | 1 |
| RV4 读 write | 1 / 146 / 147 | 147 | 146 | 16 | 15 | 0 | 129 |
| RV4 写 lazy | 1 / 1 / 145 | 145 | 145 | 16 | 16 | 0 | 129 |
| RV4 写 map | 146 / 147 / 147 | 147 | 146 | 16 | 15 | 0 | 129 |
| RV4 写 read | 1 / 17 / 147 | 147 | 146 | 14 | 15 | 0 | 129 |
| RV4 写 write | 1 / 146 / 147 | 147 | 146 | 16 | 15 | 0 | 129 |
| LA4 读 lazy | 0 / 0 / 9 | 9 | 9 | 16 | 0 | 128 | 1 |
| LA4 读 map | 139 / 140 / 140 | 140 | 139 | 16 | 0 | 0 | 129 |
| LA4 读 read | 0 / 10 / 11 | 11 | 10 | 16 | 0 | 128 | 1 |
| LA4 读 write | 0 / 139 / 140 | 140 | 139 | 16 | 0 | 0 | 129 |
| LA4 写 lazy | 0 / 0 / 138 | 138 | 138 | 16 | 0 | 0 | 129 |
| LA4 写 map | 139 / 140 / 140 | 140 | 139 | 16 | 0 | 0 | 129 |
| LA4 写 read | 0 / 10 / 140 | 140 | 139 | 16 | 0 | 0 | 129 |
| LA4 写 write | 0 / 139 / 140 | 140 | 139 | 16 | 0 | 0 | 129 |

**解读与限制。**

- lazy 把缺页和文件读取留给首次访问。map 在建图时完成加载和私有化，write 将同类成本移到 advice。读场景中，RV1 的 map / write 计时占帧为 146，read 为 17。LA1 分别为 139、10。只读访问若使用可写私有映射，提前私有化会多占帧。
- read 做完文件读取仍保留写时复制。首次写入中位数在 RV1、LA1、RV4、LA4 分别为 2773.4、2075.58、2700.2、2142.59 µs，write 则为 77.8、89.39、76.9、89.6 µs。LA4 写负载 read 与 lazy 的端到端范围重叠。RV1 写 lazy 第五轮为 55900.3 µs，保留在统计中。
- RV64 读 lazy / read 和写 read 的 16 次热点重访只有 14 次命中，LA64 相应组为 16。RV64 私有化后原文件页已可被置换，解映射前核对有 15～16 次未命中。不能把后续所有未命中都归因于 munmap。无私有化时 pinned 减少 128，私有化时释放至少 128 帧。此处热点集合与 PR-64 的 384 次独立对照不同。
- 仅测单线程全量触页、固定容量和 QEMU。样本少，部分范围重叠，未证明任一模式在稀疏访问、动态容量、真正并发或实体机上稳定领先。后续优先固定文件和压力，分档降低触页比例，再测动态容量下的热点损失与写时复制开销。未测整盘计分或原版 LTP，无切换策略的依据。

**试跑、反例与留档。** 本机 `.logs/pr69-bf0d0898/`，容器 `/tmp/tmp.QgcDVapROf/`。起点见 `start.status`、`start.patch`、`start.tar`。基线在根目录 `*-vma`、`*-mem`、`*-hot`、`*-pressure`、`*-reclaim` 的 `.log` 与 `.run`。正式日志为 `formal/<架构>-<核数>/<访问>-<模式>-<轮次>.log`，构建、哈希、采样峰值和逐次结果见 `formal/<架构>-<核数>.run`。另有 `features.txt`、`verified.txt`、`source.sha256`、`serial.sha256`、`post/`、`verify.txt`。本机从仓库根目录用 `PYTHONPATH=tools/oscomp python3 -B .logs/pr69-bf0d0898/stats.py .logs/pr69-bf0d0898/formal` 复核 192 份串口并生成本节三张表的数据行。

- 首次编译因 printf 漏传页数被 -Werror 拦截，已修正。早期试跑 `pilot/`～`pilot3/` 暴露库函数首次调入、未对齐读缓冲使 16 次重访计成 32 次、以及把已跟踪帧复用误计为全局命中、假定私有化后原页仍全驻留的问题。预热包装函数、按页对齐缓冲，独立统计热重访和目标页重读，并分别检查 pinned 与私有帧释放。首次 LA64 试跑未传入追加的固定容量特性，探针报 fixed LRU 并退出 1，修正 make 参数后重测。有效短跑在 `pilot4/riscv64-1` 和 `pilot5/`，每组一次，均未计入正式统计。RV64 保留原有 Ordering 重复导入警告。
- `test_check_populate.py` 在四种配置各拒绝 23 个错误回放，包括指标缺失或重复、架构/场景不符、驻留和内容校验失败、两段零淘汰、解映射或重读不符、panic、退出异常和计时阶段伪造 SKIP。另有正常和 SKIP 正对照。
- RV64 单核临时探针去掉 map 标志并让两个 advice 空返回 0，六个预填充组均 SKIP，仅两组 lazy 进入计时（`negative/skips.run`）。另改坏文件第 17 页偏移 2048 处的字，探针报 page content、子进程退出 1，idle 退出 0 时脚本仍拒绝（`negative/corrupt/`）。临时注入初次指向错误的源码路径，修复后重跑。所有注入均在 Linux 副本另建文件，未改正式探针。
