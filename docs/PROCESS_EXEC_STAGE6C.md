# 进程子系统改造阶段 6C：exec 的 fd 容量预留与一致提交

基线 [`503c8889`](PROCESS_EXEC_STAGE6B.md)，分支 `feat/process-lifecycle`。

## 实现与边界

- 在登记 exec 提交者、停止兄弟之前，先为快照槽位、CLOEXEC 摘除列表及可能的新绑定分配空容器。此时只读表形状，不复制 `OpenFile` 引用；可恢复的容量分配失败返回 `ENOMEM`，不关闭 fd，也不退休兄弟。
- 等兄弟实际离核后，在当前表锁内重新检查容量并读取最新内容。私有表原位摘除 CLOEXEC，保留 `FilesId`；仍共享时只复制已打开槽，不复制在途预留，也不改共享方的表。关闭后不会从早期快照复活；同一个旧表里的新 fd 或新标志以最终检查为准。若兄弟退出后已无共享者，丢弃空草稿，不触发记录锁清理。
- 容量足够时，最终抓取与摘除不再分配 fd 缓冲区，文件绑定与新镜像、TGID 一起在 PCB 临界区提交。旧绑定和关闭回调在锁外处理。如果共享方长大了表或增加了 CLOEXEC 数量，容量检查不修改表，释放锁扩容并重查；不会为了 exec 限制其他组的 fd 操作。若扩容失败，未拆组的 exec 可回滚；已要求存活兄弟退出时仍按致命组退出处理，不返回到旧镜像。
- 这里不是全内核 OOM 恢复。宿主故障注入覆盖 fd 缓冲区的分配和容量失配，不覆盖所有内核分配点，也不证明极端并发下整条 syscall 的 OOM 时序。`FsContext` / `Sighand` 独立共享、统一 wait 事件与 rusage 仍未实现。

## 验证

WSL Ubuntu / QEMU 10.2.1；RV64 仓库固定 nightly，LA64 Rust 1.98.1；均以 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| `bash tools/oscomp/test_exec_files_host.sh` | 4/4。直接运行生产 `Files` 表代码，替换锁和 VFS 回调外壳。覆盖准备 ENOMEM、容量增长后 ENOMEM 和重试、仅 CLOEXEC 数量增长、最终抓取无分配、不复活已关闭槽且不复制预留、退化为私有表时保留原绑定。 |
| 进程 ABI / VFS ABI，RV64 与 LA64 各 1/2/4/8 核 | 各 8/8。新增跨组 `CLONE_FILES` 用例：exec 关闭新镜像的 CLOEXEC，但原共享方仍可见该 fd；原共享方随后关闭另一个 fd 不影响新镜像。阶段 6B 内核在新版用例上通过，文件语义保持一致。 |
| 专项复跑 | RV64 双核 24/24，LA64 八核 12/12。 |
| 其他回归 | ELF 入口双架构各 1/2 核 4/4，Pipe wait 双架构双核，网络 ABI（RV64 双核、LA64 单核），RV64 单核 fork COW、mmap/VMA、ELF demand，均通过。 |
| 官方 RV64 原盘 `basic` | 单核、双核下 musl/glibc 均 102/102；未运行 LA64 原盘。 |

日志在 WSL `~/oscomp-work/process-stage6c/`。
