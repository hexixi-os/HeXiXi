# WP2B：软件写缓存丢弃故障注入——发现既有 fsync/FLUSH 持久性缺陷（2026-12-19）

> **重要更新：本文的结果覆盖/升级 `WP2B_durability.md` 的乐观结论。** 先前直接 SIGKILL QEMU 的测试让宿主页缓存仍保留大量未 FLUSH 写入，因此 3/3 PASS 只说明“突发杀死+重启（宿主页缓存仍在）”没有丢已 ACK 数据，**不能证明丢弃未持久写缓存后的持久性**。本文用用户态易失写缓存模拟真实的“未 FLUSH 写入掉电丢失”，结果复现了既有内核的间歇性持久性失败。

## 1. 装置：用户态易失写缓存（无需真机）

- `experiments/volatile_cache.c`：`LD_PRELOAD` 到 QEMU 的写缓存垫片。拦截目标磁盘 raw 文件 fd 的 `pwrite/pwritev/pwritev2`，把写入放在进程内 128 MiB 内存副本（4 KiB dirty bitmap）；**只有** QEMU 在 guest FLUSH 路径调用 `fsync/fdatasync` 时，才把 dirty 页写回 backing file 并调用真 fdatasync。进程被 SIGKILL 后内存副本消失 = 丢弃所有未 FLUSH 写。
- 正控制（`experiments/unsynced_probe.c` + `run_volcache_control.sh`）：guest 写 512 B 到 `/crash.dat` 后**不调用 fsync**、死循环；3s 后 SIGKILL QEMU，用 host `debugfs` 检查 backing image：
  - 启用垫片：`wrote=1 data_found_after_kill=0 Size: 0`（未 FLUSH 数据确实丢失）
  - 不启用垫片：`wrote=1 data_found_after_kill=1 Size: 512`（宿主页缓存保留了它）
  - 日志 `raw/wp6/powerloss/control-{shim,noshim}.log`、`control-summary.txt`。这证明当前测试确实注入了易失缓存丢数据，而非仅杀进程。
- 持久性探针：`fsync_crash.c` 对每条 512B 记录（magic/seq/payload/CRC）`pwrite` 后 `fsync`，仅 fsync 返回成功后打印 `CRASH_ACK seq=N`；镜像预置空 `/crash.dat` 避免新目录项未 fsync 的干扰。host 杀 QEMU 后同一 backing image 重启校验，并对副本跑 `e2fsck -fy`。ACK 数应与重启后 valid 一致（个别多 1 条是最后一条未 ACK 但已被某次 FLUSH 持久化的合法边界）。
- `run_crash_test_vol.sh` 默认内核为最终 wp3（FIFO SleepMutex + H1 观测；无未合入的 flush 修改）。

## 2. 结果：未修改内核出现间歇性 ACK 数据丢失

### 2.1 最终 wp3（bug 未修）

- 共运行 16 轮（先 3 轮失败1，随后 3 轮全过，再 10 轮失败1）：**2/16 FAIL**。
- 失败例：
  - `raw/wp6/powerloss-run1/` round2：ACK=1153，valid=263，filesize=590848（=1154×512）→ 文件大小/元数据在，但 record 264 之后的数据未持久化；e2fsck rc=0，verify_rc=0。
  - `raw/wp6/powerloss/` round4：ACK=1151，valid=511，filesize=589312（=1151×512）→ 同样 size 对但数据块丢失；e2fsck rc=0。
- 说明：不是简单“最后一条未 ACK”边界，而是**已返回 fsync 成功的记录在掉电语义下丢失**（且不是全丢，呈后段大片丢失）。这与“fsync 后 FLUSH 应持久化”矛盾。

### 2.2 基线 `6cc0d88d` 也失败 → 非本轮 QoS 改动引入

- `raw/wp6/powerloss-baseline/`：8 轮 **1 FAIL**（round4：ACK=1187，valid=727，filesize=608256；e2fsck rc=0）。基线同样存在该缺陷（约 12% 轮次量级，样本数小）。

### 2.3 结论

**最终 wp3 与基线内核在该易失写缓存故障注入下均不满足“fsync ACK ⇒ 掉电持久”**；该缺陷是既有内核问题，不是 LWW/FIFO/H1/QoS 改造引入。真实设备上也可能造成已 fsync 数据在掉电后丢失（不过是否在真实控制器上触发仍需真机确认）。之前把 `WP2B_durability.md` 的 3/3 PASS 当作 fsync 持久性证据不充分，本文取代其“已证”部分；`WP2B_durability.md` 保留为“宿主缓存仍在的突发杀死+重启”记录，并已在文首指向本文。

## 3. 已尝试的修复与为何未合入（保留负证据）

代码线索：`VirtIOBlock::flush()` 注释明确“FLUSH drains only requests already submitted to the hardware ring. It never waits for requests still queued in software.” 并设置 `queue.flushing=true` 后阻止 `pump_locked`；并发写者（如后台 writeback）在 software priority queue 里的请求不会先于 FLUSH 完成，FLUSH 返回后 fsync 才释放等待；一旦此后掉电（或我们的易失缓存丢数据），ACK 数据丢失。宿主页缓存存在时该顺序错误被掩盖（因为 QEMU 最终把写交给 host page cache，即使晚于 FLUSH 也仍留在文件里）。

- **修复 v1**（`/home/rc/wt/qos-eval/wp6` 早先构建）：`flush()` 先 `pump_locked` 直到 software queues 空再设 `flushing`。结果：易失缓存故障注入 10+20=30/30 PASS；但 `test_page_cache_reclaim.sh` 在 90s 超时（`raw/wp6/regress/page_cache_reclaim.qemu.log` 卡在启动后），因为后台 writeback 持续产生请求，flush 永远等不到 software queue 空。**拒绝**。
- **修复 v2**：先设 `flushing=true` 阻止新提交，允许 `pump_locked` 在仍持有 driver 时继续排空旧 software 请求。结果：
  - 易失缓存故障注入 20/20 PASS（`raw/wp6/powerloss-fixed-v2/`，ACK 258–936/轮；`verify valid` 均 ≥ ACK，e2fsck rc=0）。
  - 关键回归通过：`raw/wp6/regress/` 中 `fs_latency`、`vfs_abi`、`sched_policy`、`sched_advanced`、`page_cache_reclaim`。
  - **但性能/优先级严重回退**：wp6 3轮 A0/A4/A1 敏感性矩阵（`results/wp6final/matrix_summary.md`）A1 Critical 仅 5 个样本：p50≈1.17s，max≈14.65s；A1 后台吞吐 13.87 MiB/s（因为 Critical 长时间被 FLUSH 等待拖住）；A0 p50 13.93ms/A4 15.27ms 也较 wp3 的 9.41/10.43ms 变差。说明该修复导致 Critical 等所有 software 队列（含 Background writeback）排空，优先级反转/尾部恶化，**不能当收益或最终修复合入**。
- **最终决定**：最终源码不包含上述 VirtIO 改动（`os/src/drivers/block/virtio_blk.rs` 保持 HEAD 版本）；尝试补丁保存在 `experiments/virtio_flush_fix_attempted.patch`（仅作证据/复现）。wp6 内核（sha256 v2 `5a7b3f94…b57a4`，v1 `cfde72c6…520d`）与全部日志作为“修复尝试及负作用”证据，不用于最终性能结论。

## 4. 对总体结论的影响

- 之前报告中的“fsync 强制杀死+重启 3/3 PASS”必须降级为“宿主缓存未丢弃下的弱证据”；**不能声称 fsync 持久性已证**。
- 新增一条明确的正确性限制/后续工作：先修复 VirtIO BLOCK FLUSH 与 software queue 的顺序语义，并确保不造成 Critical 等 Background 队列的优先级反转；修复后必须重跑易失缓存故障注入与全部性能矩阵。当前不能对外声称掉电安全。
- 软件模拟掉电/写缓存丢弃**不需要真机**即可完成到机制验证层；本文已经给出可重复的装置、正控制与缺陷证据。真实 eMMC/SSD 控制器缓存掉电行为仍需真机确认（但本发现已足以否定“已在 QEMU 证明 fsync 持久”）。
