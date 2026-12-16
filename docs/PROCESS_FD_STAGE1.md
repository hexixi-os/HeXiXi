# 进程子系统改造阶段 1：fd 槽位事务

基线 `a0538aad`，分支 `feat/process-lifecycle`。本阶段只改变文件描述符表的并发和发布边界，不宣称已实现按任务共享资源的目标模型。

## 实现和边界

- `task/files.rs` 统一管理空闲、预留和已安装槽。预留带代次，普通读、关闭及 `/proc/*/fd` 只看已安装槽；`dup3` 遇到预留目标返回 `EBUSY`。FD 标志随槽，偏移仍随共享的 `OpenFile`。
- `openat` 在创建或截断前预留；`accept` 在取走连接前预留。可阻塞生产路径把预留凭据交给 TCB，由正常返回或任务退出清理，不依赖被取消的内核栈执行析构。`pipe2` 和 `socketpair` 先验证并固定输出页，再预留和一次安装两个槽。
- `close`、`dup3` 替换、`close_range`、exec 和退出统一在表锁外通知关闭。PCB → Files 使用 lockdep 等级 2 → 4。fork 快照只复制已安装项；exec 在现有的单线程限制下摘除 CLOEXEC 项。
- 仍是一组一个 `Files` 绑定。`CLOSE_RANGE_UNSHARE` 对已有私表的单活线程组可执行区间操作，对多活线程返回 `EOPNOTSUPP`，不再成功返回却修改共享表。按任务换绑、不同线程组 `CLONE_FILES`、记录锁所有者 / 最终打开描述释放语义仍未实现；它们必须与后续 `TaskResources` 一起验收。

## 验证记录

环境：WSL Ubuntu，QEMU 10.2.1，RV64 使用仓库固定 nightly，LA64 使用 Rust 1.98.1。基线 RV64 及两架构改动版均用 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 观察结果 |
|---|---|
| 同一版 VFS ABI 测试，基线 `a0538aad`，RV64 4 核 | 4 线程并发打开测试中，独立打开的第一次读错误返回 EOF，触发 `concurrent opens reused a live descriptor`。内核虽然正常关机，运行器仍判失败。 |
| VFS / fd ABI，改动版 RV64 / LA64 各 1、2、4、8 核 | 8/8 配置通过。每次要求 fd 表、fork/exec、4 线程各 48 次独立打开、阻塞 accept 预留四个专项标记，以及原 VFS 标记。 |
| `test_pipe_wait.sh`，双架构双核 | 均通过。 |
| `test_net_abi.sh`，RV64 双核 / LA64 单核 | 均通过。未运行官方 iperf 网络组。 |
| `test_fork_cow.sh`，RV64 单核 | 通过。 |
| 2025 原盘 `basic`（`--legacy-image --strict`），RV64 1 / 2 核 | 基线与改动版的 musl / glibc 均 102/102；未运行 LA64 原盘。 |

本轮未做分配故障注入、资源泄漏量化或性能对照；不能据此声称提速或整个进程方案已验收。串口、评分和构建日志保存在本机 WSL 的 `~/oscomp-work/fd-stage1/`。

复跑 fd 专项：

```bash
log="$HOME/oscomp-work/fd-stage1"
mkdir -p "$log"
make all SMP=1 LOCKDEP=1 KERNEL_OUT="$log/kernel-rv"
make kernel-la SMP=1 LOCKDEP=1 LA_KERNEL_OUT="$log/kernel-la"
for cores in 1 2 4 8; do
    KERNEL="$log/kernel-rv" QEMU_SMP="$cores" \
        bash tools/oscomp/test_vfs_abi.sh riscv64 "$log/vfs-rv-$cores.log"
    KERNEL="$log/kernel-la" QEMU_SMP="$cores" \
        bash tools/oscomp/test_vfs_abi.sh loongarch64 "$log/vfs-la-$cores.log"
done
```
