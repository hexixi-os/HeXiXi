# 合并 `feat/process-lifecycle` 到 `feat/fs-io-class`

- 日期：2026-12-18
- 当前分支：`feat/fs-io-class`（原 HEAD `3eb76cef`）
- 合并来源：`hexixi/feat/process-lifecycle`（`aad4270d`）
- 合并基点：`a0538aad`（`docs: 同步更新系统设计手册至 PR-41`）

## 为什么有大量冲突

`feat/process-lifecycle` 是从 `a0538aad` 分出的进程生命周期/性能分支，使用合并前
的 `Mm` / `current_mm()` / `fault_mm_page()` 地址空间接口，并且没有包含
`feat/mm-architecture`（PR-43~69）与 `feat/oscomp-adaptation` 的合并。
`feat/fs-io-class` 则在 PR-43~69 的新地址空间架构（`ProcessMemory` +
`process.memory_exclusive_access()`）之上合入了 `feat/vfs-process-port-1216`
的进程/VFS 移植和 FS/IO-class、EEVDF、CPS/RT/组调度、延迟直方图等改动。

因此两边的 `task/`、`mm/`、`syscall/`、`trap/`、`arch/`、`fs/procfs.rs`、
`user/src/bin/vfs_abi_test.rs` 等文件不是简单的同一实现的不同版本，而是两代
内核布局。试合并共产生 34 个冲突文件、百余处冲突块。

## 冲突解决原则

1. **已有内核文件以当前分支的新架构为准**：`task/`、`mm/`、`syscall/`、`trap/`、
   `arch/`、`fs/procfs.rs`、`user/src/bin/vfs_abi_test.rs` 等保留当前分支实现，
   避免丢失 PR-43~69 内存架构、vfs-process 移植和 FS/调度功能。
2. **自动合并但依赖旧 API 的改动回退到当前分支**：例如使用
   `task.credentials()`、`current_termination_pending()`、`Mm`、`ExecFiles` 的
   自动合并片段不进入当前内核路径。
3. **保留 `crates/hx-sync` 的独立修复**：`wait_queue::wake_all` 以首批注册边界
   截断后续批次，并保留对应单测；该修复与旧地址空间接口无关，`hx-sync` 13 项
   测试通过。
4. **构建开关与文档合并**：`shared_zero_page` 与 `process_probe` 两个 feature
   都保留；`docs/TEST_STATUS.md` 同时保留当前基线与进程验收链接。
5. **带入 process-lifecycle 的新增资料**：
   - `docs/PROCESS_*_STAGE*.md`、`docs/PROCESS_ACCEPTANCE.md`、
     `docs/PROCESS_OPTIMIZATION.md`、`docs/process-results/*`；
   - `user/src/bin/process_bench.rs`、`process_fork_abi*`、`process_probe.rs`；
   - `tools/oscomp/test_process_fork.sh`、`test_process_probe.sh`、
     `bench_process.py`、`tests/exec_files.rs` 等；
   - 参考内核模块 `os/src/task/{credentials,exec,vfork,probe}.rs`、
     `os/src/fs/description.rs`、`os/src/mm/address_space.rs`。

## 尚未完成的移植

上述参考内核模块目前**没有接入**当前构建（未在 `mod.rs` 声明），因为它们是按旧
`Mm` 接口写的；需要按新地址空间接口重新移植后才能启用。对应阶段状态：

| 阶段 | 状态 |
|---|---|
| Stage 1/2（FD）、7A（FS context）、7B（Sighand）、8（wait4/waitid）、9（CPU usage） | 已通过此前 `feat/vfs-process-port-1216` 移植到当前分支 |
| Stage 3（fork from caller）、4（共享地址空间/`Mm`）、5（vfork）、6A/B/C（exec off-task / 镜像栈） | 未移植；`address_space.rs`/`vfork.rs`/exec 相关代码作为参考保留 |
| Stage 10（SIGCHLD auto-reap / 过继） | 未纳入本次合并 |
| Stage 11~18（clone exit、exec、close、probe、credentials、FP、FD、spawn） | 未移植；参考模块和文档已带入 |

因此 `tools/oscomp/test_process_fork.sh`、`test_process_probe.sh`、
`test_exec_files_host.sh` 目前不能作为通过项；它们对应旧架构上的实现，等上述阶段
移植完成后再启用。当前分支的标准回归见下节。

## 本次合并后的验证

| 检查 | 结果 |
|---|---|
| `cargo check --release --features oscomp_runner --target riscv64gc-unknown-none-elf` | 通过，无新增告警 |
| `cargo test -p hx-sched`（fair 16 + group 9 + scheduling 4） | 全部通过 |
| `cargo test -p hx-sync`（含新增 broadcast 边界用例） | 13 项全部通过 |
| `test_ext4.sh`（宿主 Ext4/PageCache/QoS） | 通过 |
| `test_wait_events_host.sh`、`test_exec_entry.sh`、`python3 -m unittest ...` | 通过 |
| RV64 非 SMP：`test_sched_policy.sh`、`test_sched_advanced.sh`、`test_fs_latency.sh`、VFS ABI、basic ABI、fork CoW | 全部通过 |
| RV64 SMP+LOCKDEP：VFS ABI（SMP=2）、sched advanced（SMP=2）、`test_fs_latency.sh`、sched affinity | 全部通过 |
| LA64 SMP+LOCKDEP：VFS ABI（SMP=2） | 通过 |
| 官方 basic-musl（RV64 单核） | 102/102，32/32 满分，正常关机 |

## 后续建议

1. 以当前分支的新地址空间架构为基准，依次移植 Stage 4/5/6（地址空间共享、vfork、
   exec off-task），再移植 Stage 10~18。
2. 每移植一个阶段，把对应的 `process_fork_abi` 子用例或宿主测试接入标准回归。
3. 待参考模块全部接入或明确废弃后，再清理 `os/src/task/{credentials,exec,vfork,probe}.rs`、
   `os/src/fs/description.rs`、`os/src/mm/address_space.rs` 等未编译文件。
