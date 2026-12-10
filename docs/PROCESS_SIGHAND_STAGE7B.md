# 进程子系统改造阶段 7B：独立的 Sighand

基线 [`53f6f6f6`](PROCESS_FS_STAGE7A.md)，分支 `feat/process-lifecycle`。

## 实现与边界

- `Sighand` 只保存信号处置表。普通 fork/clone 复制快照；`clone` 与 `clone3` 都允许独立线程组以 `CLONE_VM | CLONE_SIGHAND` 共享同一表。拒绝缺少 `CLONE_VM` 的 `CLONE_SIGHAND`、缺少 `CLONE_SIGHAND` 的 `CLONE_THREAD`，以及 `CLONE_SIGHAND | CLONE_CLEAR_SIGHAND`。`CLONE_CLEAR_SIGHAND` 复制私有表，保留 `SIG_IGN`，其余恢复默认，并清理处置的 flags/mask；不改原表。
- 同组成员强制共享处置，且只有收敛到一名存活线程的 exec 能换表，因此组只持一份权威绑定，不在每个 TCB 重复保存同一 Arc。组待决信号不搬入 `Sighand`；线程待决、mask、altstack 仍在各自 TCB。最后一个线程退出并成为僵尸时摘下组绑定，不修改其他组的表。
- `rt_sigaction` 先验证并持有输出页，再在表锁内一次替换并取得旧处置；非法输出不修改处置。清待决只作用于调用者所属组及其成员。投递时选择 handler 与消费 `SA_RESETHAND` 是一次表操作；停止/继续通知从同一份处置快照检查 `SA_NOCLDSTOP` 和 handler。表锁 L4 不与线程状态锁 L6 同时持有；组锁负责稳定绑定与本组待决状态，表锁不获取其他组的锁，也不在其中做用户写回或唤醒。
- exec 在可逆阶段预建一张空表，等兄弟实际离核、Files 提交可以完成后，才复制当下处置并按同一重置规则清理。私有表与新 Mm、身份、Files 一起在组锁内发布，旧表锁外释放；失败准备不会重置原表，也不会改其他共享组。未新增 `unshare(CLONE_SIGHAND)`、`SA_NOCLDWAIT` 或忽略 `SIGCHLD` 自动回收，这些等待策略留到亲属关系阶段。

## 验证

WSL Ubuntu / QEMU 10.2.1；RV64 仓库固定 nightly，LA64 Rust 1.98.1；内核均以 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| `test_process_fork.sh`，双架构各 1/2/4/8 核 | 8/8。新增六个必需标记：非法标志组合、legacy clone/clone3 跨组共享、fork/`CLONE_CLEAR_SIGHAND` 私有继承、非组长 exec 私有化、两个组并发替换取得不重复的旧处置。另验证失效输出地址、同一信号的两份独立待决来源、mask/altstack 独立与实际投递后的 one-shot 重置。 |
| 负对照 | 用 7A 内核跑新版进程 ABI：非法组合检查通过，但合法跨组 `CLONE_SIGHAND` 因未支持而失败；即使机器正常关机，脚本仍判失败。 |
| 进程 ABI 复跑 | RV64 双核 8/8、八核 24/24；LA64 双核和八核各 8/8。 |
| 其他回归 | VFS ABI 双架构各 1/2/4/8 核；ELF 入口双架构各 1/2 核；Pipe wait 双架构双核；网络 ABI（RV64 双核、LA64 单核）；RV64 单核 basic ABI、CoW、mmap/VMA、ELF demand，均通过；宿主 `test_exec_files_host.sh` 4/4。 |
| 官方原盘 `basic` | RV64 1/2 核下 musl 和 glibc 各 102/102（`--legacy-image --strict`）；未运行 LA64 原盘。 |

最终 QEMU / 官方矩阵 **78/78**，不含负对照及宿主测试。中间运行发现旧测试的非组长输出标记偶尔缺失，改为 join 后验证工作线程设置的完成状态并检查写入结果。RV64 八核中间复跑也曾有 2/12 在坏 ELF 测试返回 `EFAULT` 而非 `ENOEXEC`；用户参数所在页先由测试在用户态访问，避免把共享 Mm 争用下的按需参数复制混进 exec 回滚用例。断言不变，最终八核 24 次复跑通过；未修改或宣称修复通用参数复制路径。完整串口和中间失败保留在 WSL `~/oscomp-work/process-stage7b/`。

下一步统一 `wait4` / `waitid` 的子事件选择与认领：用稳定子对象与事件代次替换跨写回保留的数组下标；失败写回应撤销认领。rusage 及 SIGCHLD 影响的自动回收仍待实现。
