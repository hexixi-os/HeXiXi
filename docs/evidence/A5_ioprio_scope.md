# A5（可选）：显式 ioprio 对照——范围核查与结论（2026-12-19）

- 结论：**当前基线/最终 wp3 内核未实现 `ioprio_set`/`ioprio_get` syscall，也没有 per-task ioprio 字段或块层显式优先级通道；A5 的“显式接口设置同一 I/O class 与调度属性自动派生对照”无法在不新增用户可见接口的情况下完成。按计划书与 §2.2 的范围，A5 为可选项，本轮不做，且不宣称“统一调度属性接口比 ioprio 更好/更省配置”。**

## 证据

1. 代码检索（HEAD `5080ee12`，`feat/fs-io-class`）：
   - `grep -rn "ioprio\|IOPRIO" os/src user/src crates`：无内核/用户实现命中（仅 `docs/evidence` 文档提到）。
   - `os/src/syscall/mod.rs` 分发号表未定义 `SYSCALL_IOPRIO_SET/GET`；`os/src/drivers/block/virtio_blk.rs` 的请求 class 仅来自 `qos::current_io_class()`（线程 policy/latency_nice 派生）。
2. QEMU 探针（最终 wp3 内核 `~/wt/qos-eval/wp3/kernel-rv-smp`，RV64 SMP=2）：`experiments/run_ioprio_probe.sh` 编译执行 `ioprio_probe.c`，调用 Linux 通用 syscall 号 30/31：
   ```
   ioprio_set rc=-1 errno=38 (Function not implemented)
   ioprio_get rc=-1 errno=38 (Function not implemented)
   ioprio_probe_done
   [kernel] Idle process exit with exit_code 0 ...
   ```
   原始日志：`raw/wp3/ioprio/ioprio_probe.log`、`summary.txt`。

## 为什么不顺手加一个“实验性 ioprio”

- 完整 Linux `ioprio_set/get` 语义需要：新 syscall ABI（who/which 参数）、每任务/进程组持久字段、权限与 fork/exec 继承、块层/IO 调度器消费、与现有 `IoClass` 的优先级关系定义；计划书 §2.2 明确“新的用户可见控制接口”不在本阶段范围，仅实验消融开关例外。
- 即使只加一个内部 override，也会改变类派生语义与现有不变量（`IoClass` 来自 sched policy/latency_nice，C1/C3 测试）；在核心跨层收益尚未证明时引入新接口会如计划书所警告那样“扩展功能”而不是收敛范围。
- 因此 A5 的正确处理是**如实标记不可用/未做**：对外只说“本项目没有实现 ioprio 兼容，不与 ionice/BFQ 做性能或接口优越性比较”；相关工作表中将 ioprio 列为已有机制，不主张替代或更优。

## 若未来要做 A5 的最小范围建议

1. 实验分支/编译期功能：在 `TaskControlBlockInner` 增 `io_class_override: Option<IoClass>`，仅通过内部测试 syscall 或 `/proc/self/...`（不进入稳定 ABI）设置。
2. `current_io_class()` 优先读 override，否则走现有派生；`from_sched` 不变。
3. QEMU 同协议对比三组：derived（现有）、explicit-override 同 class、explicit-override + 无 latency_nice；同时测配置工作量（每次派生的 syscall 数/代码路径）与 Critical fsync 延迟/吞吐；验证等待分解是否一致。
4. 明确结论只限实验接口，不声称主线 Linux ioprio ABI 兼容。
