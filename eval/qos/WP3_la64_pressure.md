# LA64 压力矩阵（2026-12-19，QEMU LoongArch64）

- 目的：把 RV64 的 A0/A4/A1 压力对照在第二架构复跑，检验负结果方向是否跨架构一致。
- 内核：`~/wt/qos-eval/wp3/kernel-la`（sha256 `eb337f26…4d519`；与 wp3 RV64 同源代码：FIFO SleepMutex + LWW/QoS + H1 观测；无 wp5 bit3、无未合入 VirtIO FLUSH 尝试）。
- 用户态：原 `qos_pressure.c` 依赖 riscv64 cross gcc；LA64 没有交叉 gcc，因此新增 **Rust `user_lib` 裸机移植** `user/src/bin/qos_pressure_rs.rs`（线程、pwrite/fsync、sched_setattr/setscheduler、CLOCK_MONOTONIC，全部 no_std + 现有 syscall，无 libc）。运行脚本 `experiments/run_pressure_la64.sh`。该移植没有 dump `/proc/io_qos`（所以 CSV 中 dirty_throttle/writeback 计数为 0 是**未采集**，不是实际为零）；原始 Critical/Normal 样本、后台字节与 max_gap 有效。
- 环境：QEMU `qemu-system-loongarch64` 10.1.0，`-machine virt -smp 2 -m 256M`，写限速 2MiB/s，warmup 1500ms + 测量 5000ms，A0/A4/A1 各 3 轮交错（tag `la64-a{0,4,1}-r{1,2,3}`）。日志 `raw/exp/la64-*.log`，汇总 `results/la64/matrix_summary.md`。

| 组 | mask | 轮数 | Critical n | fsync p50 [95%CI] | p99 [95%CI] | max | 后台 MiB/s | 最长无进展 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A0 全关 | 7 | 3 | 74 | 9.20 ms [8.23,9.98] | 15.60 ms [14.30,15.60] | 15.60 ms | 14.41 | 162.3 |
| A4 去 dirty | 4 | 3 | 186 | 11.24 ms [9.25,13.23] | 248.49 ms [196.79,279.50] | 279.5 ms | 13.42 | 390.7 |
| A1 完整 | 0 | 3 | 169 | **16.76 ms [14.61,23.20]** | **44.70 ms [36.13,45.84]** | 45.84 ms | 14.23 | 121.1 |

逐轮 p50/p99：A1 =16.03/45.84、16.21/44.64、22.50/44.70ms；A4=9.90/28.72、6.81/32.03、17.23/279.50ms；A0=8.91/13.85、7.77/15.45、9.85/15.60ms。A4 第三轮有明显异常长尾（把 pooled A4 p99 拉到248ms，但 A1 每轮 p99 稳定44.6–45.8，仍差于 A0 每轮15ms，且前两轮 A4 p99 28.7/32.0 也优于 A1）。

## 结论

- **方向一致（负结果跨架构复现）**：LA64 3 轮 pilot 中 A1 的 p50 比 A0 高约 82%、比 A4 高约 49%；p99 比 A0 高约 187%，也差于 A4 前两轮/中位。A1 仍不是最佳组，**不能宣称跨层机制收益**。
- 结果只作 LA64 3 轮 pilot（n=74/186/169，未达每组≥1000），不做 p999/正式主结论；A4 r3 异常未剔除，原样报告，不据此宣称 A0/A4 排名细节。
- 早先 LA64 `vfs_abi` SMP=2 回归通过；该矩阵补齐了第二架构压力方向验证。LA64 `kernel-la` 不含 wp5 的 H4 bit3 与未合入的 VirtIO FLUSH 尝试；最终 wp3 主结论的 QEMU 正式证据仍是 RV64，LA64 作为跨架构一致性支持。
- 新增 `user/src/bin/qos_pressure_rs.rs` 与 `run_pressure_la64.sh` 后可复跑；LA64 无 `loongarch64-linux-gnu-gcc` 的限制已由 Rust 负载绕过（`test_fs_latency.sh` C 版 LA64 仍缺 gcc，不在本矩阵范围）。
