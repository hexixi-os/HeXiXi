# 送审重编与宿主测试原始日志（2026-12-24）

快照：`main @ ee3a2a54`，干净工作树，Linux 文件系统路径 `/home/rc/wt/main-submission`（WSL2 Ubuntu-24.04）。
环境：Rust/Cargo 经 `/home/rc/.cargo/env` 加载；工具链按仓库 `rust-toolchain.toml`，构建使用环境中
已安装的 `riscv64gc-unknown-none-elf` 与 LoongArch64 工具链；未改内核逻辑。

| 文件 | 命令 | 结果 |
|---|---|---|
| `host-tests.log` | `cargo test -p hx-sched -p hx-abi -p hx-sync -p hx-mm-types -p hx-arch -p hx-driver-core -p hx-vfs-core -p easy-fs` | exit 0；有测试的 crate 合计83 passed/0 failed；空测试/doc-test另计 |
| `build-rv64-smp.log` | `make all SMP=1` | exit 0；生成 `kernel-rv` 1,769,328 bytes；现存诊断/未使用等警告，无error |
| `build-la64-smp.log` | `make kernel-la SMP=1` | exit 0；生成 `kernel-la`；存在已确认同哈希的g35普通LA64内核；现存警告，无error |

重编产物 SHA-256（产物是当前main@ee3a2a54，不把重编hash冒充g31归档被评内核）：

```text
50ec4a2ad7bd8cb2ed62bd434b81eec9c7bb834ae983104d341223092a3bbeb8  kernel-rv
a450de5b162b0944f6069f2a62e8f2e66b331df752b3038916ad0b8cf6932901  kernel-la
```

这些日志只证明：最终main工作树可构建、宿主基座测试通过。QEMU性能/故障/专项结论仍以
`eval/qos/results` 与 `eval/qos/raw` 中对应被评内核的原始证据为准。
