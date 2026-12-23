# WP2B：fsync 持久性——QEMU 强制杀死 + 重启验证（2026-12-19）

> **⚠ 结论已被 `WP2B_powerloss_sim.md` 修正（2026-12-19 晚）**：直接 SIGKILL QEMU 时宿主页缓存仍保留未 FLUSH 写入；本文 3/3 PASS 只算“宿主缓存仍在的突发杀死+重启”弱证据，**不能证明丢弃未持久写缓存后的 fsync 持久性**。LD_PRELOAD 易失写缓存注入发现 wp3 2/16、基线 1/8 已 ACK 数据丢失（既有 fsync/FLUSH 缺陷）；请以 `WP2B_powerloss_sim.md` 为准。

- 内核：最终 wp3 `~/wt/qos-eval/wp3/kernel-rv-smp`（sha256 `73e9e5a6…40d7be`，FIFO SleepMutex + H1 观测 + LWW/QoS 代码）
- 工具：`experiments/fsync_crash.c`（guest）、`experiments/run_crash_test.sh`（host）
- 原始记录：`raw/wp3/crash/`（`summary.txt`、每轮 `*-killed.log`、`*-verify.log`、`*-e2fsck.log`）

## 协议

- 第一 boot：guest 创建 `/crash.dat`（O_CREAT|O_EXCL），按 512B 记录顺序 append；每条记录含 magic/seq/确定性 payload/CRC32-FNV 校验和；**仅当 `fsync(fd)` 返回 0 后**才向串口打印 `CRASH_ACK seq=N`。
- host 使用 `timeout -s KILL 8s qemu-system-riscv64 ...` 在写入过程中**强制 SIGKILL QEMU**（非正常关机；guest 没有机会 flush/close/unmount）。
- 对崩溃盘的副本运行 `e2fsck -fy` 并记录返回值（原盘留给第二 boot）。
- 第二 boot：同一镜像再次启动同一内核/程序；程序检测到 `/crash.dat` 已存在即进入 verify 模式，逐条读取、校验 magic/seq/CRC，打印 `CRASH_VERIFY valid=K bad_at=S filesize=...`。
- host 判定：杀死成功（kill_rc=137）、有 ACK 记录、第二 boot 正常退出（Idle exit 0）、`verified_valid >= acked_max`、`e2fsck` rc=0，则 PASS。
- 3 轮独立运行（每轮新干净盘副本）。

## 结果：3/3 PASS

| 轮 | kill rc | ACK 条数 / acked_max | 重启后校验 valid | e2fsck rc | verify rc | 判定 |
|---|---:|---:|---:|---:|---:|---|
| 1 | 137 | 1464 / 1464 | 1464 | 0 | 0 | PASS |
| 2 | 137 | 1573 / 1573 | 1573 | 0 | 0 | PASS |
| 3 | 137 | 1549 / 1549 | 1549 | 0 | 0 | PASS |

`bad_at = acked+1`：紧接最后一个已 ACK 记录之后的未 ACK 记录（被杀时的在途/未完成写入）可能未落盘，重启后被识别为第一条不完整记录；**所有已返回 fsync 成功的记录全部存在且校验通过**，没有发现已 ACK 记录丢失或损坏，未见文件系统损坏（e2fsck rc=0）。

## 结论与边界（必须随报告引用）

- **已证（本次代表性范围）**：在 RV64 QEMU/最终 wp3 内核、该 append+逐条 fsync 负载下，强制杀死 QEMU 后重启，已 ACK 的 512B 记录 3/3 轮全部可读、校验一致、连续；崩溃盘 `e2fsck -fy` 均 rc=0。这比单纯“正常关机”更接近突发崩溃。
- **仍不是完整“掉电/丢弃设备未持久写缓存”证明**：QEMU 被 SIGKILL 后宿主机 OS 页缓存仍可能保留部分已写入数据，本实验**没有丢弃设备/宿主未持久化写缓存**；因此不能声称已经验证真实掉电持久性。按计划书仍需可丢弃写缓存的硬件/故障注入平台。
- **未覆盖**：覆盖写、追加之外的 truncate 后 fsync、目录/元数据 fsync、同 inode 多写者并发竞争、真实设备掉电、电源/控制器重排；CRC 为简单 FNV 非密码学校验；仅 3 轮/单配置。正常重挂载/宿主 ext4 的 fsync 全覆盖仍由 `test_ext4.sh` 覆盖（`raw/wp3/test_ext4.log`）。
- 附带观察：`fsync_own_writeback` 等机制在此无后台压力下不触发；本测试只验证持久性路径，不证明性能收益。
