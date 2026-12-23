# TwinTail OS

## 项目描述

TwinTail OS 是使用 Rust 编写、支持 RISC-V64 与 LoongArch64 的双架构宏内核。项目从 rCore-Tutorial-v3 教学内核起步，在约五周的开发中补齐真实用户程序所需的内核功能，并围绕 **Critical I/O 的低尾延迟、Ext4 持久性与并发正确性、进程地址空间重构** 形成了设计—实现—验证闭环。

名称中 **Twin** 表示 RV64/LA64 双架构，**Tail** 表示对延迟敏感 I/O 的尾延迟优化。代码仓与队名沿用 HeXiXi；`hx-` 前缀取自队名，是项目内部公共基座的 crate 命名约定。

## 完成情况

### 总体状态

当前仓库是 2026 年操作系统设计赛华东区域赛送审版本，芯片目标为 QEMU 上的 RISC-V64 与 LoongArch64。TwinTail OS 已从教学内核发展为具有清晰模块边界、可宿主测试、可在两套架构上构建运行并保留完整证据链的宏内核工程。

- **基础系统能力**：双架构启动、SMP、按需 ELF、写时复制、VMA、伙伴分配、SLUB、VFS、Ext4、Overlay、pipe、进程/线程、信号、futex、网络与块设备驱动。
- **性能与公平性**：跨层 I/O 延迟分类、线程级三档调度类别、页缓存最近写者归属、配额与按类回写、FIFO 睡眠锁。
- **事务持久性**：单事务 worker 统一 Ext4 修改、页缓存回写与设备同步，锁外 I/O、按 inode 屏障、有序异步 FLUSH。
- **进程重构**：独立加锁、可由多个使用者共享的 `ProcessMemory`，覆盖 fork、vfork、exec、退出与回收、凭据和 LA64 trap-slot 硬化。
- **可复核工程**：纯契约与调度算法可脱离裸机测试；报告中的数字均保留被评内核、哈希、参数与日志入口。

### 代表性结果

- **真实 SMP 尾延迟**：RV64、QEMU 双核、256 MiB 内存、2 MiB/s 写限速下，完整配置 A1 的 Critical `fsync` p50/p99 为 **4.755 / 7.432 ms**，相对同内核 A4 的 p99 降低约 **60.7%**，相对 A0 的 p99 降低约 **61.1%**；后台短窗吞吐约 **12.50 MiB/s**，相对 A0 仅低约 **10.1%**。统计表与原始日志见 [G31 QoS SMP 报告](./docs/evidence/G31_QOS_SMP_REPORT.md)。
- **取舍与边界**：收益不是无代价的。团队以可接受的 Normal 延迟与长跑后台吞吐下降，换取 Critical 尾延迟的明显提升；实验结果不宣称所有负载或所有时间窗口均无代价获胜。详见完成情况后的验证边界及设计文档。
- **持久性**：在软件易失写缓存模型下，最终强故障注入 **20/20** 通过，并发屏障压力 **3/3** 通过；实现是**单事务 worker 的有序提交，不包含 journal**，不等于已认证物理掉电。
- **进程与跨子系统**：最终 RV64/LA64 的进程 fork ABI、CoW fork、VMA、VFS ABI 专项通过；最终 LA64 `SMP=1 LOCKDEP=1` 的进程 fork 专项 **4/4** 全量通过且无锁顺序/递归报告，LA64 普通内核 SMP2 **1/1**、RV64 LOCKDEP **1/1** 通过。最终修复覆盖 exec-terminate trap 的 CPU 状态清理、并发 exec winner 仲裁与 clock cold copyout 的地址空间竞争。
- **网络**：两架构普通内核各 **10/10**、`SMP=2 LOCKDEP=1` 各 **3/3** 通过，无锁顺序/递归报告；RV64 包含宿主 TCP 回显，LA64 本机 QEMU 缺 user-net，仅验证 loopback/socket ABI。
- **官方原盘兼容性**：RV64 单核历史原盘回归完成 24/24 组，是兼容性基线，不替代最终 SMP 与持久性结论。

### 功能介绍

- **双架构与多核**：同一 Rust 内核通过 HAL 与板级装配支持 RISC-V64 与 LoongArch64，包括入口、特权级切换、陷入现场、页表编码、TLB 失效、时钟、中断控制器、PerCpu 与用户信号帧；支持 QEMU 双核构建与启动。
- **进程与线程管理**：统一任务控制块、调用线程 fork、线程组、`vfork`、`exec` 收敛、自回收、退出信号、统一凭据、多种等待与资源用量统计；提供 futex、健壮锁列表、SysV IPC、`eventfd`、`timerfd`、`signalfd` 等。
- **内存管理**：独立 `ProcessMemory`、多使用者按需共享、VMA、按需 ELF、写时复制、伙伴分配器、SLUB、驻留页管理、用户访问校验与页表回收。
- **文件系统**：五层 VFS 契约，可写 Ext4 与事务 worker、Overlay、tmpfs、procfs、devfs、pipe、页缓存与由线程类别归属的脏页回写；另有可独立使用的 EasyFS 教学盘与持久化数据盘。
- **同步与 QoS**：`SleepMutex` 的 FIFO ticket 交接、等待队列、`Pollable`、中断安全自旋锁、运行时 LOCKDEP；将调度类别沿进程、脏页、事务队列、块队列向下传递，并为关键 I/O 保留快速路径与配额。
- **网络**：基于 smoltcp 的网络栈、UDP/TCP 用户接口、Unix 域套接字、VirtIO-Net、轮询/epoll 等事件等待；网络状态与双核锁定通过专项验证。
- **设备与持久性**：VirtIO-Block/Net、PCI、串口、PLIC 与 EIOINTC 中断支持；本地 VirtIO 驱动 fork 增加有序异步 FLUSH、批量提交与连续分配支持。

上述能力的完整设计动机、实现细节、实测数据与适用限制见根目录 [TwinTailOS设计文档.pdf](./TwinTailOS设计文档.pdf)。

### 特色创新

项目针对三项关键机制进行研究，分别面向低尾延迟的可解释优化、Ext4 持久性路径的事务化重构，以及 ProcessMemory 上的地址空间解耦与共享优化。三项工作均在设计文档第三章中给出机制、实现路径和验证结果。

- **跨层 I/O 延迟分级与 FIFO 锁公平性。** 按调度策略和延迟偏好，把线程分为关键、普通、后台三类，并让这一分类同时影响脏页回写和块设备请求安排。每个脏页以最近写入者的类别为准，每个类别分别控制可积压的脏页数量和回写节奏；锁按取号顺序分配，减少后来者插队。在测试中，对响应要求较高的关键任务等待数据落盘完成的时间明显缩短，原本最慢的一批请求改善尤其明显；短窗口内后台吞吐仅小幅下降，实现了短窗口内响应速度与吞吐的更好平衡。

- **Ext4 事务 worker 与持久性重构。** 针对系统报告写入成功、数据却仍可能因故障丢失的问题，重构 Ext4 的写回与持久化流程。将原先分散在不同路径的文件写入、缓存回写和设备刷新，重构为由一个专门的事务执行者统一安排；把耗时的磁盘读写移出公共锁，按文件确定提交顺序，并配合有序刷新、回写限流和批量写入，使变更沿同一事务路径按顺序完成。通过了模拟缓存数据丢失的故障注入和并发写入压力测试，增强了写入成功后的数据持久性。

- **地址空间解耦与共享优化。** 将地址空间从进程大锁中移出，改由独立加锁的 ProcessMemory 管理，并让多个使用者按需共享同一地址空间，只有最后一个使用者退出时才回收。由此，缺页、映射修改和进程创建不再争用同一把进程锁，共享地址空间也不必复制；在减少多核锁争用和复制开销的同时，保持了进程从创建、执行新程序到退出回收的完整语义，并通过 RV64 与 LoongArch64 的进程、内存专项验证。

### 项目文档

- [TwinTailOS设计文档.pdf](./TwinTailOS设计文档.pdf)：21 页最终送审报告，包含系统架构、三项关键机制、实验数据与取舍；AI 声明独立提交，不在正文或附录中。
- [TwinTail-OS-答辩.pptx](./TwinTail-OS-答辩.pptx)：23 页可编辑答辩演示，含架构图、真实 SMP 结果、成本与边界。
- [TwinTail-OS-答辩.pdf](./TwinTail-OS-答辩.pdf)：上述答辩 PPT 的只读预览。
- [过程性资料.pdf](./过程性资料.pdf)：阶段时间线、关键提交、失败与误判、如何纠正、当前边界与复核命令（3页）。
- [过程性资料 Word 可编辑版](./过程性资料.docx)：与 PDF 同内容、同版式的可编辑源稿。
- [代码与证据索引](./submission/代码与证据索引.md)：设计主张 → 源码入口 → 测试脚本 → 结果与原始日志。
- [TwinTailOS-AI辅助工具使用声明.pdf](./TwinTailOS-AI辅助工具使用声明.pdf)：独立提交的 AI 声明与交互记录（2页），按区域赛章程第八节披露工具、模型、使用阶段、成果、核验去向与责任边界。
- [TwinTailOS-AI辅助工具使用声明 Word 可编辑版](./TwinTailOS-AI辅助工具使用声明.docx)：与 PDF 同内容、同版式的可编辑源稿。
- [Git提交记录可视化报告 PDF](./Git提交记录可视化报告.pdf)：7页过程性材料，含公开仓库与分支、提交总量、作者身份分布、按日期活跃度、提交类型、最终合并拓扑、关键里程碑与最近提交记录。
- [Git提交记录可视化报告 Word 可编辑版](./Git提交记录可视化报告.docx)：含可编辑文字与内嵌图表的源稿。
- [验证版本与内核哈希](./submission/验证版本与内核哈希.md)：被评内核 SHA-256、证据目录与适用范围。
- [送审核对报告](./docs/review/送审核对报告-20261224.md)：提交项核对、文档一致性修订与复验记录。
- [文档索引](./docs/INDEX.md)：按构建、使用与验证、系统专题和过程证据分类的全部入口。

## 运行方式

环境要求为 Ubuntu 22.04+（原生或 WSL2，不支持原生 Windows；WSL 建议将仓库放在 Linux 文件系统内）。工具链、依赖与故障排查见 [构建与运行](./docs/BUILD.md)，模块说明与调试见 [开发与测试](./docs/DEVELOPMENT.md)。

```bash
# RISC-V64：评测内核 kernel-rv（内嵌 oscomp_runner）
make all

# RISC-V64：启用双核构建（QEMU 用 -smp 2；可同时加 LOCKDEP=1）
make all SMP=1

# LoongArch64：评测内核 kernel-la（首次使用需安装 rustup 1.98.1 目标）
make kernel-la
make kernel-la SMP=1

# 宿主可独立测试的契约、同步、调度、ABI 基座
cargo test -p hx-sync
cargo test -p hx-sched
cargo test -p hx-abi
```

更多运行入口：

- `make -C os build` / `make -C os run`：本地开发构建与 easy-fs 运行；完整命令与参数见 [BUILD.md](./docs/BUILD.md)。
- `tools/oscomp/test_process_fork.sh`、`test_fork_cow.sh`、`test_mmap_vma.sh`、`test_vfs_abi.sh`、`test_net_abi.sh`：进程、内存、VFS、网络等专项回归。
- `tools/oscomp/test_fs_latency.sh`、`test_page_cache_reclaim.sh`、`test_ext4.sh`：文件系统延迟统计、页缓存回收与持久化相关测试。
- `docs/evidence/experiments/`：QoS 压力、屏障、易失缓存强注入与结果解析脚本；历史实验数据保存在 `docs/evidence/results/` 与 `raw/`。

> `SMP=1` 是此项目 Makefile 的**启用 SMP 功能**开关；QEMU 的实际虚拟 CPU 数由 `-smp 2` 等参数指定。评测内核、带符号内核与 `target/` 构建产物默认不进入提交包。

## 项目结构

项目以五层 Cargo Workspace 组织：可宿主测试的纯契约/算法基座、架构与同步支持、内核子系统、系统调用与 ABI 层、启动与评测装配。核心源码位于 `os/` 与 `crates/`，用户态库、回归与内嵌评测运行器位于 `user/`。

```text
TwinTailOS/
├── TwinTailOS设计文档.pdf          ---- 根目录最终设计报告（21页）
├── TwinTail-OS-答辩.pptx           ---- 根目录最终可编辑答辩演示
├── TwinTail-OS-答辩.pdf            ---- 答辩演示预览
├── 过程性资料.pdf / .docx           ---- 过程记录与复核入口（PDF + 可编辑Word）
├── TwinTailOS-AI辅助工具使用声明.pdf / .docx ---- 独立AI声明与交互记录（PDF + 可编辑Word）
├── Git提交记录可视化报告.pdf / .docx --- 公开main历史、活跃度、作者、合并关系与里程碑
├── README.md                       ---- 项目总览、结果、运行方式与人员
├── Cargo.toml / Cargo.lock         ---- Workspace与依赖锁定
├── Makefile                        ---- 根目录评测构建入口
├── rust-toolchain.toml             ---- Rust工具链锁定
├── crates/                         ---- 7个公共基座crate
│   ├── hx-abi                      ---- Linux ABI错误码、SysResult与结构布局测试
│   ├── hx-arch                     ---- RV64/LA64 HAL、页表编码、陷入现场、信号帧
│   ├── hx-driver-core              ---- 块/字符/网络设备契约、批量块接口
│   ├── hx-mm-types                 ---- 物理/虚拟地址、PPN/VPN与页表类型
│   ├── hx-sched                    ---- 运行队列、调度策略与加权公平算法
│   ├── hx-sync                     ---- 中断安全锁、FIFO SleepMutex、WaitQueue、PerCpu
│   └── hx-vfs-core                 ---- inode、目录项、文件、页缓存等VFS契约
├── os/                             ---- 内核本体与构建装配
│   ├── Cargo.toml / Makefile       ---- 内核包与单独构建入口
│   ├── build.rs                    ---- 构建脚本与链接地址处理
│   └── src/
│       ├── main.rs                 ---- 内核入口与启动装配
│       ├── arch/、boards/          ---- 双架构硬件抽象、QEMU板级差异
│       ├── syscall/                ---- 系统调用分发与ABI实现
│       ├── task/                   ---- 进程/线程、调度、生命周期、凭据、信号、vfork
│       ├── mm/                     ---- VMA、页表、按需ELF、CoW、伙伴分配、SLUB
│       ├── fs/                     ---- VFS、页缓存、QoS、Ext4事务、Overlay、tmpfs、procfs
│       │   └── ext4/               ---- 事务队列、磁盘布局、写回与原生实现
│       ├── net/                    ---- socket、UDP、Unix域套接字、网络设备
│       ├── drivers/                ---- VirtIO Block/Net、PCI与中断支持
│       ├── sync/                   ---- 内核同步适配
│       ├── trap/                   ---- 用户/内核陷入、中断与返回
│       └── boards/、config.rs、timer.rs、console.rs等
├── user/                           ---- 用户态库、测试与评测runner
│   ├── Cargo.toml / Makefile
│   └── src/
│       ├── lib.rs / console.rs / syscall.rs / error.rs
│       ├── linker.ld / lang_items.rs
│       └── bin/                    ---- 专项回归、QoS负载、oscomp_runner等
├── easy-fs/                        ---- EasyFS 持久化文件系统库（内核运行时依赖）
├── easy-fs-fuse/                   ---- EasyFS 镜像打包与测试工具（不编入内核）
├── third_party/virtio-drivers/     ---- 本地增强的VirtIO驱动（MIT）
├── tools/oscomp/                   ---- 镜像、官方盘、专项回归与性能测试脚本
├── docs/
│   ├── BUILD.md、DEVELOPMENT.md、TEST_STATUS.md等 ---- 工程手册
│   ├── evidence/                   ---- 实验报告、汇总结果、原始日志与实验脚本
│   │   ├── G31_QOS_SMP_REPORT.md   ---- 最终真实SMP性能与耐久性报告
│   │   ├── experiments/            ---- QoS、屏障、故障注入等可复现实验脚本
│   │   ├── results/                ---- 各轮CSV/JSON/Markdown汇总
│   │   └── raw/                    ---- g1…g37各阶段原始日志与内核哈希
│   └── review/                     ---- 送审核对报告与复验日志
├── submission/                     ---- 代码与证据索引、版本哈希索引等辅助材料
└── .cargo/、.github/、.vscode/      ---- 工具链、CI与编辑器配置
```

根目录只保留最终对外材料；实验与工程资料统一归入 `docs/`。`target/`、`kernel-rv`、`kernel-la` 为本地构建产物，不纳入版本控制或完整提交 ZIP。

## 项目人员

杭州电子科技大学：

- **李子轩**：Linux 用户态兼容、系统调用与线程、futex/信号/事件等待、只读 Ext4、评测脚本与证据整理
- **陈怀宇**：测试体系与官方盘工具、进程生命周期移植、调度与网络/文件系统专项，以及负结果溯源
- **冯佳豪**：集成与工程底座、Workspace 分层与去大锁、页缓存与可写 Ext4、LA64/SMP 与多核正确性
- **指导教师**：刘真、杨浩

## 参考

- [rCore-Tutorial-v3](https://github.com/rcore-os/rCore-Tutorial-v3)：项目起始教学内核与教程结构
- [ArceOS](https://github.com/rcore-os/arceos)：组件化操作系统与工程组织参考
- [PhoenixOS](https://github.com/oscomp/first-prize-osk2024-phoenix)：系统设计与工程实现参考
- [VirtIO Specification](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)、[virtio-drivers](https://github.com/rcore-os/virtio-drivers)：设备驱动与协议参考
- [Linux man-pages](https://www.kernel.org/doc/man-pages/)、[ext4 Data Structures and Algorithms](https://www.kernel.org/doc/html/latest/filesystems/ext4/)：ABI 与 Ext4 磁盘语义参考
- T. E. Anderson, *The Performance of Spin Lock Alternatives for Shared-Memory Multiprocessors*；J. M. Mellor-Crummey & M. L. Scott, *Algorithms for Scalable Synchronization on Shared-Memory Multiprocessors*：锁公平与可扩展同步的理论参考（完整条目见设计文档参考资料）。

更完整的文献列表和项目地址见 [docs/REFERENCES.md](./docs/REFERENCES.md)。公开仓库：<https://github.com/hexixi-os/HeXiXi>。
