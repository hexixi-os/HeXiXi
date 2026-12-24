# TwinTail OS 参赛材料

> 参赛项目：2026 年操作系统设计赛华东区域赛 · 操作系统原理赛道（内核实现方向）
> 最终代码基线：`main @ 680f65ecffc8efc2970c32d0022e46f6bd64dc6b`（2026-12-24 14:41:27 +08:00）
> 最终证据：g31/g31-long（真实 SMP 性能、长跑、20/20 强故障注入）、g33（双核 Network ABI）、g34（LA64 延迟统计/页回收）、g37（最终进程/锁/exec/copyout 全量通过）、Ext4 并发屏障严格验证（RV64 9/9、LA64 3/3）
> 材料版本：2026-12-24 送审版

本目录是面向评委的阅读入口。**完整可构建工程就是仓库本身**；这里不重复放一份源码，
保留代码与证据索引、版本哈希索引等辅助材料；最终报告、过程性资料、独立 AI 声明和答辩材料位于仓库根目录。
根目录 [README](../README.md) 是快速开始，[文档索引](../docs/INDEX.md) 是工程资料导航。

## 1. 建议阅读顺序

| 顺序 | 文件 | 回答的问题 |
|---:|---|---|
| 1 | [最终设计文档 PDF](../TwinTailOS设计文档.pdf) | 根目录最终报告（21页）：做了什么、如何实现、哪些已证 |
| 2 | [过程性资料](../过程性资料.pdf) | 如何分阶段推进，哪些失败、误标与回退被保留，如何修复 |
| 3 | [代码与证据索引](代码与证据索引.md) | 每项设计主张对应哪个源码入口、测试脚本、结果与原始日志 |
| 4 | [独立 AI 辅助工具使用声明](../TwinTailOS-AI辅助工具使用声明.pdf) | AI 工具/模型、用途与产出、交互记录摘要、核验去向与责任（独立2页PDF） |
| 5 | [验证版本与内核哈希](验证版本与内核哈希.md) | 过程材料：最终性能、网络、文件系统与进程验证所用内核的SHA-256与证据目录（设计报告不设此附录） |
| 6 | [送审核对报告](../docs/review/送审核对报告-20261224.md) | 对照章程检查了什么、修订了哪些矛盾、仍有哪些证据边界 |
| 7 | [项目总总结](../docs/evidence/PROJECT_SUMMARY.md) · [构建与运行](../docs/BUILD.md) · [文档索引](../docs/INDEX.md) | 完整研发时间线、环境、命令、详细数据与历史限制 |

**答辩材料位于仓库根目录：** [TwinTail-OS-答辩.pptx](../TwinTail-OS-答辩.pptx)（25页可编辑）与 [TwinTail-OS-答辩.pdf](../TwinTail-OS-答辩.pdf)（预览）。

最终设计文档为仓库根目录的 [TwinTailOS设计文档.pdf](../TwinTailOS设计文档.pdf)，共 **21 页**，正文与附录不含 AI 声明；AI 声明另作为独立 PDF 提交，验证版本、内核 SHA-256 与证据入口另列为过程材料。
根目录同时放有最终答辩 PPT、预览、[过程性资料](../过程性资料.pdf)及 [AI 辅助工具使用声明](../TwinTailOS-AI辅助工具使用声明.pdf)。

## 2. 一页结论：收益、代价与边界

TwinTail OS（代码仓及队名沿用 HeXiXi）是从 rCore-Tutorial-v3 教学内核起步、用 Rust 实现的
RV64/LA64 双架构宏内核。最终版本在类感知 I/O 分级、Ext4 事务 worker 与持久性重构、
`ProcessMemory` 地址空间解耦与共享三方面形成了设计—实现—验证闭环。

1. **真实 SMP 的关键尾延迟收益是组合配置的整体结果。** g31 在 RV64 QEMU `-smp 2`、
   `make all SMP=1`（真正启用 smp feature）、256 MiB、2 MiB/s 写限速下完成五轮交错矩阵
   （预热 1500 ms、测量 5000 ms）。A1 的 Critical fsync p50/p99 为 **4.755/7.432 ms**，
   A0 为 8.034/19.094 ms、A4（只关脏页层）为 7.973/18.921 ms；A1 后台吞吐 12.50 MiB/s，
   A0/A4 为 13.91/13.90 MiB/s，约低 10.1%。A0/A4/A1 沿用的名称是消融 mask 的十进制值：
   A0=mask 7，A4=mask 4（仅关闭 bit2），A1=mask 0；bit2 对应页缓存脏页归属、按类回写与
   fsync 前台优先。matrix 只证明最终组合配置的整体效果，没有“FIFO 关闭”对照，不能把收益
   单独归功于 FIFO 或某一层；FIFO 的独立证据是固定条件下的修改前后对照。
2. **代价与适用边界必须同时报告。** A1 Normal p50 为 9.988 ms，高于 A0/A4 的 9.210/8.764 ms，
   约高 8.4%/14.0%；30 s 长跑中 A1 后台稳态吞吐只有 **6.57 MiB/s**（3 轮），A0 为 12.20（1 轮），
   且 A1 Critical p99 有一轮离群。5 s 短窗的 p99/吞吐不能外推为全类别或长期稳态保证。
   LA64 在相同真实 SMP 配置下完成三轮 pilot（A1 p50/p99=5.055/9.891 ms，A0=6.667/13.857，
   A4=7.216/14.422；9/9 rc=0、两 hart online），但每组 n=650/657/667<700、不报 p999，
   只能作跨架构方向性证据，不能当作与 RV64 五轮正式矩阵等效的结论。
3. **持久性与并发验证。** 软件易失写缓存模型下，RV64 最终内核通过 **20/20 强故障注入**：
   5 线程并发原位覆盖、同 inode 写者、截断和重命名，运行 8 s 后强杀 QEMU，丢弃未提交缓存并重启，
   逐条校验已 ACK 记录并运行 e2fsck。并发屏障压力按“程序自检成功、正常空闲退出、关机后
   `e2fsck -fn` 无错误、实际写入范围逐字节核对”验证，通过 RV64 9/9、LA64 3/3。
4. **进程与跨子系统验证：最终 g37 进程/锁专项全量通过。** 最终 g31 系列完成了双架构进程/内存/VFS
   普通功能专项、双核 Network ABI、LA64 延迟统计与页缓存回收、宿主 Ext4 探针等验证。
   Network ABI：两架构普通内核各 10/10、SMP=2+LOCKDEP=1 各 3/3 无锁序/递归报告；RV64 含宿主
   TCP 回显 10/10，LA64 仅 loopback/socket ABI（本机 LA64 QEMU 缺 user-net）。Ext4 探针只在宿主
   通过，不是双架构目标机结果。**最终内核修复了LA64 exec-terminate trap 入口的 CPU 状态清理、
   并发 exec 的 winner 仲裁、以及 clock cold copyout 的地址空间竞争。最终 LA64 `SMP=1 LOCKDEP=1`
   进程 fork 专项4/4全量通过，LA64 普通内核 SMP2 1/1、RV64 LOCKDEP 1/1 通过，无锁逆序/递归报告。**
5. **历史官方盘成绩只作兼容性基线。** 2026-12-03 的 RV64 单核官方原盘回归为 24/24 组跑完、
   12 组满分、0 panic（提交 `f5bf893e`）；最终 g31/main 没有重跑整盘 24 组，不能写成最终成绩。

## 3. 最终证据地图

| 主张 | 结果入口 | 原始/过程入口 | 被评内核或边界 |
|---|---|---|---|
| RV64 真实 SMP 五轮矩阵 | [port-rv-g31/matrix_summary.md](../docs/evidence/results/port-rv-g31/matrix_summary.md) | [g31 原始日志](../docs/evidence/raw/process-port/g31-smp-boot-and-stress/) | `kernel-g1` SHA-256 `bf5e81f2…`，完整值见过程材料《验证版本与内核哈希》 |
| 30 s 长跑 | [port-rv-g31-long/matrix_summary.md](../docs/evidence/results/port-rv-g31-long/matrix_summary.md) | 同上 `long/` | 3×A1+1×A0；短窗不能外推 |
| LA64 pilot | [port-la64-g31/matrix_summary.md](../docs/evidence/results/port-la64-g31/matrix_summary.md) | 同上 `la64-final/` | `kernel-la` SHA-256 `976dd371…`；n<700 |
| g31 强故障注入/回归 | [G31 报告](../docs/evidence/G31_QOS_SMP_REPORT.md) §5.2、§6 | g31 `strong/summary.txt`、`regress/` | 20/20 强注入；RV64；易失缓存模型 |
| Ext4 并发屏障严格验证 | [EXT4_BARRIER_SMP_REPORT.md](../docs/evidence/EXT4_BARRIER_SMP_REPORT.md) | `docs/evidence/raw/ext4-barrier-smp/` | RV64 SMP2 9/9、LA64 SMP2 3/3；含关机后 `e2fsck` 与逐字节核对 |
| 双核 Network ABI | [NET_SMP_CERTIFICATION.md](../docs/evidence/NET_SMP_CERTIFICATION.md) | [g33 原始日志](../docs/evidence/raw/process-port/g33-net-smp/) | 普通各 10/10、LOCKDEP各3/3；LA64无宿主回显 |
| LA64 fs_latency / reclaim | [PROCESS_PORT_REPORT.md](../docs/evidence/PROCESS_PORT_REPORT.md) §g34 | [g34 原始日志](../docs/evidence/raw/process-port/g34-fs-la64/) | `-smp2`/`-smp4` QEMU，内核 `SMP=1` 构建 |
| 最终进程锁与 exec 修复 | [PROCESS_EXEC_FINAL_FIX.md](../docs/evidence/PROCESS_EXEC_FINAL_FIX.md) | [g37 原始日志](../docs/evidence/raw/process-port/g37-exec-final/) | LA64 SMP=1 LOCKDEP=1 process fork ABI 4/4 通过；LA64 普通 SMP2 1/1、RV64 LOCKDEP 1/1 |
| 早期 FIFO 前后对照 | [WP2_fifo_mutex.md](../docs/evidence/WP2_fifo_mutex.md) | 早期 QoS 内核 a630a571 与修复提交 25da1ad7 | 同协议 p99 951.99→64.02 ms；仅作独立公平性证据 |
| 较早 Ext4 持久性与矩阵 | [J0–J2](../docs/evidence/J0_J1_J2_REPORT.md)、[J3–J4](../docs/evidence/J3_J4_REPORT.md) | `raw/j2`、`j3`、`j3-strong` | 专用内核上的 30/30、15/15 等；不替代 g31 最终结果 |
| 历史官方盘 | [官方盘实测](../docs/evidence/OFFICIAL_IMAGE_TEST_1203.md) | docs 中原日志入口 | RV64 单核 f5bf893e，24/24 完成、12 满分；历史 |

> 完整 SHA-256、提交号与证据目录见过程材料 [验证版本与内核哈希](验证版本与内核哈希.md)；设计报告不含版本哈希附录或AI声明；AI声明独立成PDF。
> 旧 g29/g30 的 SMP=2 标签已撤回为 UP（单活核）；最终只看经核验的 g31 系列。

## 4. 复现入口与环境

构建在 WSL2/Ubuntu 或 Linux 下完成，环境与参数以 [构建与运行](../docs/BUILD.md) 为准。
仓库最好放在 WSL/Linux 文件系统内，不在 `/mnt/d` 上编译。

```bash
# 最终 main 的宿主基座测试（本次送审重跑：83 passed，0 failed）
cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types \
  -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs

# 真正的 SMP 内核：make 参数 SMP=1 是启用 smp feature；QEMU 的 -smp 2 是另一层
make all SMP=1
make kernel-la SMP=1

# 代表性专项（脚本环境变量、期望镜像与日志入口见脚本头及 docs/evidence/README.md）
bash tools/oscomp/test_process_fork.sh
bash tools/oscomp/test_vfs_abi.sh
bash tools/oscomp/test_net_abi.sh --help
```

本次送审判核还在干净 `main @ ee3a2a54` 工作树重跑了上述宿主测试，
并成功构建 `kernel-rv` 与 `kernel-la`；该次审核本身只改文档/脚本，未改内核逻辑。
编译警告后续清理：RV64 `make all SMP=1` 的原有 35 条警告（未使用导入/变量与 dead code 诊断）
已消除；LA64 的函数项转整数、第三方依赖生命周期标注与 Cargo 废弃配置提示也已修正。
RV64 `make all SMP=1` 与 LA64 `make kernel-la`（默认及 `SMP=1`）重编均退出 0、warning 为 0。
清理未改 syscall ABI；host 回归仍覆盖的 `ExecFiles` 规划 API 以定点标注保留。
性能矩阵脚本、QEMU 参数与被评内核哈希以 g31/g33/g34/g37 报告及原始 run log 为准；
不要使用脚本中可能保留的历史默认 `KERNEL` 路径对应当前结论。

## 5. 来源、许可与提交前人工事项

- **开源基础与增量**：起点为 rCore-Tutorial-v3；借鉴 ArceOS/Starry 的组件化、NoAxiom 的
  双架构 HAL/五层 VFS、Phoenix/Linux 的任务资源分离、Asterinas 的 unsafe 收拢、DragonOS/Linux
  的锁序等设计思路；具体见设计文档 1.5。第三方公开组件 smoltcp、伙伴分配器、virtio-drivers
  0.7.0（MIT，本地 fork 含有序异步 FLUSH 等改动）的来源、目的与许可随仓库保留。
- **文档与代码许可**：文档按 CC BY-SA 4.0；代码遵循仓库及第三方所列开源许可，上游 GPL-3.0
  等声明保留。提交前请确认平台/托管仓库页的许可证信息与仓库一致。
- **AI 使用披露**：详见独立提交的 [TwinTailOS-AI辅助工具使用声明.pdf](../TwinTailOS-AI辅助工具使用声明.pdf)；设计文档与答辩 PPT 不包含 AI 声明页。新增 AI 辅助提交的 Git trailer 记录了
  `AI-Assisted-By: DeepSeek V4.1 Flash; Gemini 4 Neon; GPT-6.3 Astra`；实验数据未由 AI 生成或补造。
- **人工信息**：封面/PPT 已按报名信息列杭州电子科技大学、HeXiXi、李子轩/陈怀宇/冯佳豪、
  指导教师刘真/杨浩、操作系统原理赛道。队伍 ID 及平台表单字段不在仓库内，提交时按报名账号填写。
- **公开仓库已发布并核验**：`github.com/hexixi-os/HeXiXi` 的 `main` 已公开；最终代码合入
  `680f65ecffc8efc2970c32d0022e46f6bd64dc6b`，送审材料提交同步推送。最终材料提交以 `git log -1` 为准。
  队伍 ID、平台上传表单与报名证件仍需团队本人完成；华东区域赛作品提交截止为 **2026-12-24**，
  评审 12/25–12/31，入围名单 12/31 公布（章程原文）。
