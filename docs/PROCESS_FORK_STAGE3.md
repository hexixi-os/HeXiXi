# 进程子系统改造阶段 3：从调用线程创建 CoW 子进程

基线 [`9ea52567`](PROCESS_FD_STAGE2.md)，分支 `feat/process-lifecycle`。本阶段完成私有地址空间的多线程 fork，不开放独立线程组共享地址空间。

## 实现

- `MemorySet` 单独分配 supervisor trap 槽。`UserContextLease` 持有地址空间实例身份、槽号、代次和映射位置；清理不再按组内 tid 算地址，回收前核对所属实例和代次，沿用现有 TLB 刷新及页表回收。exec 准备新 lease 后显式换入，旧镜像连同旧映射一起退役。
- CoW 复制只继承用户地址空间等原有内存内容，不复制父组的 trap 映射。新地址空间先分配一个新 trap 槽，再提交父表的 CoW 写保护；子线程上下文、信号掩码、备用信号栈、亲和性及文件表取自调用者而非组长。用户自行提供的线程栈不成为内核所有的栈。
- 可从仍有其他成员的组长或非组长执行 fork，也适用于已有的独立进程 CoW clone/clone3 路径。父端 TID 写回在 CoW 保护之后、子进程发布之前，用进程锁复核映射并写入，不跨 CoW 持有用户帧裸指针；子端 TID 在首次返回用户态前写入。无效父端写回不留下可等待的子进程，已预留的 PID 及临时 SysV 共享内存引用走回滚。
- 现有 `MemorySet` 仍归 PCB 所有；lease 防止按旧 tid 清到新镜像，但不是可供两个 PCB 同时持有的 `Arc<Mm>`。vfork 仍保留原来受限的兼容路径；真正的借用／完成协议、非组长 exec、跨组 `CLONE_VM`、统一 wait 事件和 ID 交接仍待后续实现。没有做系统性分配故障注入或性能对照。

## 验证

环境：WSL Ubuntu、QEMU 10.2.1，RV64 仓库固定 nightly，LA64 Rust 1.98.1。双架构内核均以 `SMP=1 LOCKDEP=1` 构建。

| 检查 | 结果 |
|---|---|
| 新 fork 专项，阶段 2 内核，RV64 四核 | 按预期失败：组长尝试在另一个线程存活时 fork，未取得正的子 PID。|
| 新 fork 专项，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过。覆盖组长／非组长 fork、子进程只含一个任务、调用者私有 fd、父子 CoW 隔离、TLS、父／子 TID 写回、失败后无可等待子进程及指定 PID 可重用。|
| RV64 双核专项连续复跑 | 24/24 通过。|
| VFS ABI，RV64 / LA64 各 1、2、4、8 核 | 8/8 通过；包括上一阶段共享/私有文件表及未预触页的线程退出测试。|
| Pipe wait、网络 ABI、既有 fork COW | 双架构双核 Pipe wait、RV64 双核与 LA64 单核网络 ABI、RV64 单核 fork COW 均通过。|
| 2025 官方原盘 `basic` | RV64 单核与双核，`--legacy-image --strict`，musl/glibc 各 102/102；未运行 LA64 原盘。|
| `pthread_abi.c` 动态运行 | RV64 musl 单/双核完成；glibc 用原盘 loader 和 libc 时通过创建、join、TLS、互斥量和条件变量压力段，但随后在用户态 `0x400134e` 触发非法指令；阶段 2 内核用同一盘和核数也在同一地址失败，不计通过。|

原始日志位于 WSL 的 `~/oscomp-work/process-stage3/`。专项运行器同时要求组长和非组长成功标记；正常关机不代表通过：

```bash
log="$HOME/oscomp-work/process-stage3"
mkdir -p "$log"
make all SMP=1 LOCKDEP=1 KERNEL_OUT="$log/kernel-rv"
make kernel-la SMP=1 LOCKDEP=1 LA_KERNEL_OUT="$log/kernel-la"
for cores in 1 2 4 8; do
    KERNEL="$log/kernel-rv" QEMU_SMP="$cores" \
        bash tools/oscomp/test_process_fork.sh riscv64 "$log/fork-rv-$cores.log"
    KERNEL="$log/kernel-la" QEMU_SMP="$cores" \
        bash tools/oscomp/test_process_fork.sh loongarch64 "$log/fork-la-$cores.log"
done
```
