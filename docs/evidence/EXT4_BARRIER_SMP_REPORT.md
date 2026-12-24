# Ext4 并发屏障严格验证

日期：2026-12-24

## 结论

最终内核在 RV64 与 LA64 的 QEMU 双核配置上完成并发屏障压力测试。除压力程序自检外，每轮还在正常关机后检查文件系统元数据，并按当轮实际写入范围逐字节核对后台文件与共享文件内容。

- **RV64（QEMU `-smp 2`，256 MiB）：9/9 通过。**
- **LA64（QEMU `-smp 2`，1 GiB）：3/3 通过。**

合并提交：`main @ 680f65ecffc8efc2970c32d0022e46f6bd64dc6b`。

## 验证方法

使用仓库自带 `docs/evidence/experiments/qos_barrier_stress.c`：Critical/Normal 同 inode 写者、截断线程、`sync()/syncfs()` 屏障线程和后台顺序写线程并发运行 8 秒；停止并发后做一次写回读校验并输出 `STRESS_RESULT` 和 `STRESS_OK`。

每轮新建 160 MiB Ext4 镜像。判定必须同时满足：

1. 日志出现 `STRESS_OK`，`errors=0`、`verify=1`，无 `QOS_ERROR`/PANIC/Panicked；
2. 正常打印 `Idle process exit with exit_code 0`，QEMU 正常退出；
3. 关机后对镜像执行 `e2fsck -fn`，返回 0；
4. 后台文件长度为 75,497,472 字节。线程每步顺序写 65,536 字节并在到达文件末尾后回绕，因此只要求前 `min(bg_ops × 65536, 75497472)` 字节全部为 `0x5A`，其后未写到的尾部全部保持 `ftruncate` 后的零；
5. 导出 `/stress_shared.bin`，4096 字节逐字节等于程序末尾写入并已回读校验的预期值。

后台线程的写入范围必须按当轮 `bg_ops` 计算。不能把 8 秒内尚未写到的尾段当作损坏，也不能只检查程序自检而忽略关机后的磁盘。

## 结果

| 架构 | 轮次目录 | 结果 |
|---|---|---:|
| RV64 | `docs/evidence/raw/ext4-barrier-smp/fixed-rv/` | 3/3 |
| RV64 | `docs/evidence/raw/ext4-barrier-smp/fixed-rv-more/` | 6/6 |
| LA64 | `docs/evidence/raw/ext4-barrier-smp/fixed-la/` | 3/3 |

12 轮都满足全部五项判据。RV64 的 9 轮实际写入约 69.6–71.5 MiB，验证的是已写前缀逐字节为 `0x5A`、未写尾段全零；LA64 的 3 轮均写满完整文件，验证完整 72 MiB。

被验内核：

| 架构/内核 | SHA-256 |
|---|---|
| RV64 普通内核 | `677bb8de98b8aac817e467ec4278fb0e9f81e6369bee5fe1c1f191cf1d53d7bc` |
| LA64 普通内核 | `20a9fbfc75a3cae8d7472cb425082ebe786b8d8dd96e63e54e2ae2e4234e1232` |

## 对应实现

- 最终文件系统同步在最后一个 initproc 线程仍处于当前任务上下文时执行，由 Ext4 事务 worker 消费队列，等待者正常睡眠。
- `select_next` 在 `active` 非空时不取新作业，队列自身保证同一时刻只有一个事务执行者。
- 读取 extent 叶子块后先校验 magic、depth、条目数及容量；损坏返回 EIO，而不是越界 panic。

## 其他回归

- `make all SMP=1`（RV64）和 `make kernel-la SMP=1`（LA64）构建通过。
- `tools/oscomp/test_ext4.sh` 通过，日志 `docs/evidence/raw/ext4-barrier-smp/regress/test_ext4.log`；覆盖可写 Ext4 持久化、fsync、inline 与回退形状、后台回写，以及事务队列容量、优先级、屏障、唤醒与重复完成等宿主探针。
