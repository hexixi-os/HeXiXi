# 送审重编与宿主测试原始日志（2026-12-24）

> 后续状态（2026-12-24）：本目录日志记录的是送审重编当时的工作树。之后完成 RV64 `make all SMP=1` 与 LA64 构建的编译警告清理，当前状态见 [PROJECT_SUMMARY.md](../../evidence/PROJECT_SUMMARY.md) §7.2 与 [submission/README.md](../../../submission/README.md)；下列“现存警告”只描述当次日志，不是当前计数。

审核起点快照：`main @ ee3a2a54`（当时干净工作树）；后来远端合入g36/g37至`86bc56fa`，并追加 `host-tests-g37-final.log`。Linux 文件系统路径 `/home/rc/wt/main-submission`（WSL2 Ubuntu-24.04）。
环境：Rust/Cargo 经 `/home/rc/.cargo/env` 加载；工具链按仓库 `rust-toolchain.toml`，构建使用环境中
已安装的 `riscv64gc-unknown-none-elf` 与 LoongArch64 工具链；未改内核逻辑。

| 文件 | 命令 | 结果 |
|---|---|---|
| `host-tests.log` | 同上，在审核起点`ee3a2a54` | exit 0；合计83 passed/0 failed；空测试/doc-test另计 |
| `host-tests-g37-final.log` | 同上，在合入g36/g37后的最终`86bc56fa`重跑 | exit 0；合计**83 passed/0 failed**；最终进程/锁/exec/copyout的构建/QEMU专项证据另见`docs/evidence/raw/process-port/g37-exec-final/`与`PROCESS_EXEC_FINAL_FIX.md` |
| `build-rv64-smp.log` | `make all SMP=1` | exit 0；生成 `kernel-rv` 1,769,328 bytes；现存诊断/未使用等警告，无error |
| `build-la64-smp.log` | `make kernel-la SMP=1` | exit 0；生成 `kernel-la`；存在已确认同哈希的g35普通LA64内核；现存警告，无error |

审核起点重编产物 SHA-256（产物是`ee3a2a54`，不把重编hash冒充g31归档被评内核；最终g37内核hash见`submission/验证版本与内核哈希.md`）：

```text
50ec4a2ad7bd8cb2ed62bd434b81eec9c7bb834ae983104d341223092a3bbeb8  kernel-rv
a450de5b162b0944f6069f2a62e8f2e66b331df752b3038916ad0b8cf6932901  kernel-la
```

这些日志只证明：最终main工作树可构建、宿主基座测试通过。QEMU性能/故障/专项结论仍以
`docs/evidence/results` 与 `docs/evidence/raw` 中对应被评内核的原始证据为准。
