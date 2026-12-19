# WP3 历史性能数字重采（2026-12-19，QEMU/宿主）

> 本轮对旧文档 2026-12-09 的页缓存/低内存/ELF/CoW 数字做了重采。原则：**只有本轮实际跑出的当前侧数据写进新表；旧“优化前基线”若没有可重建的内核版本，明确标“未重跑/仅文档引用”，不把旧 delta 当成已复验。**

## 1. 页缓存：−67.9% 复现，并补上同容量公平对照

完整表与口径：`results/pagecache_remeasure.md`；原始日志 `raw/wp6/pagecache/`；构建日志 `raw/wp6/build/`；内核 sha256 `raw/wp6/pagecache/kernels.sha256`。

关键重采结果（sectors 越少越好；128 MiB 单核、32 MiB EXT4、512B 扇区计数）：

| 变体 | mixed32 | mixed128 | reuse | busybox | 动态 capacity pages |
|---|---:|---:|---:|---:|---:|
| fixed-256 none | 25608 | 28680 | 3080 | 1098 | 256 |
| fixed-256 lru | 25608 | 28680 | 1032 | 150 | 256 |
| fixed-256 adaptive | 21672 | 23976 | 1032 | 150 | 256 |
| dyn-16 lru | 8456 | 9224 | 1032 | 150 | 15126 |
| dyn-16 adaptive | 8456 | 9224 | 1032 | 150 | 15183 |

- **原 −67.9% 复现**：fixed-256 lru mixed128 28680 → dyn-16 adaptive 9224，**−67.8%**（旧 28672→9216；绝对值 +8 是首部/元数据读数）。动态容量用了 15126–15183 页缓存额度 vs 固定256页，因此只能表述为“**允许使用更多内存时**的收益”。
- **同容量 fair 对照**（旧文档也有但此前被忽略）：fixed-256 adaptive mixed128 =23976 vs fixed-256 lru 28680 → **−16.4%**；mixed32 21672 vs 25608 → **−15.4%**。即 adaptive 扫描旁路/refault 本身在同 256 页额度下有可测收益；动态容量主要放大为容量效应（动态 lru 与 dynamic adaptive 均为 9224，负载下容量效应占主导）。
- **BusyBox 旧数字过时**：本轮 fixed-256 lru/adaptive 均 **150** sectors（旧文档239），none **1098**（旧1192），dynamic 150。不得继续引用 239/1192 旧数字。
- 其他：fixed-adaptive mixed32 21672（旧21616，+56/0.26%），其余近似 +8 sectors，说明脚本与旧表基本可重现。

## 2. 低内存 / 可用物理帧池

- 当前 wp5 内核（含 LWW/QoS/H4 bit3，默认 mask=0；1 GiB QEMU、SMP=1）boot 后 `/proc/page_cache` 的 `free_frames` = **257,059 pages = 1004.14 MiB**（`raw/wp6/mem/mem1g-probe.log`，`raw/exp/mem1g-probe.log` 同源）。旧文档当前侧 258,260 pages=1008.8 MiB；本轮差 **−1,201 pages（约 −4.69 MiB，−0.46%）**，属当前代码/环境差异；**之前“1GiB 可用帧池 509→1008.8MiB（+98.2%）”的 509MiB 旧基线本轮没有可重建内核，未重跑**；1008.8 也不能作为当前精确值继续引用，应以本轮 1004.1MiB 为准。
- **低内存回收回归**（`raw/wp6/mem/reclaim-rv64.log`，wp5、QEMU SMP=2、128MiB）：`page-cache-reclaim-ok shards=16 warm_cap=15126 warm_res=2099 active=2018 after_cap=276 after_res=2099 direct_reclaims=4 hits=7404 misses=2103`，`test_page_cache_reclaim.sh` exit0。旧文档写 warm_cap7513/warm_res2072/active2052/after_cap259/direct_reclaims280（LA64 312）——这些具体数字当前已不同，**旧低位细节不能继续引用**；功能结论（动态容量收缩/直接回收/不 OOM）本轮仍通过。
- `mem_bench`（wp5 1核默认参数，16MiB×5轮，`raw/wp6/mem/mem_bench_1core.log`）当前示例：anon fault 37.70 µs/page、throughput 97.23MB/s；cow write fault 53.26µs/page；zero_sparse net_frames0 等。旧 PR-47 文档数字（anon 13.5µs/265.1MB/s 等）来自旧宿主/旧提交，本轮绝对值不同，不能把旧 delta（−35.5%/+50.2%）当作当前重新认证；仅记录当前基线供以后同环境配对。

## 3. ELF 按需加载与 fork→exec CoW

内核：`~/wt/qos-eval/pagecache/kernel-elfstats`（sha256 `ac7e2e3a…e58d5`，当前源 + `ELF_STARTUP_STATS=1`，默认 lru 动态）；`raw/wp6/elf/` 保留 1 次初始 + 5 次重复日志；5次运行一成功.

| 指标（5次中位数，RV64 SMP=1，QEMU 256MiB） | 本轮重采当前侧 | 旧文档当前侧（2026-12-09） |
|---|---:|---:|
| ELF 8MiB startup：`prepare_frames` / `prepare_sectors` / `prepare_us` | 262 / 10 / 5595 µs | （文档只列合计） |
| ELF `first_call_frames` / `first_call_sectors` / `first_call_us` | 264 / 18 / 7226 µs | 268 / 28 / 3300 µs |
| fork-cow-leaf：`fork_copies` / `total_copies` / `extra_peak_frames` | 0 / 1 / 293 | 1 page / +1.1 MiB（≈282 pages） |
| fork-cow-leaf：`fork_us` / `fork_exec_us` | 9895 µs / 26441 µs | 12.2 ms（未细分） |

- ELF：本轮 5 次 `first_call_frames` 恒 264、sectors 18、time 6111–7388µs；与旧文档 268 frames（−4）/28 sectors（−10）接近，**时间 7.23ms 与旧文档3.3ms 差约2.2×**（宿主/QEMU环境或当前代码路径；不把3.3当可复现）。旧优化前基线 8,475帧/16,412扇区/2,124.1ms 的 eager loader 版本本轮没有重建，**643× 不可重新认证**。
- CoW：5 次 `fork_us` 9618–10914µs，中位9.895ms（旧当前12.2ms）；`extra_peak_frames=293`（293×4KiB≈1.14MiB，旧+1.1MiB）；`total_copies=1`、`fork_exec_us`约26.4ms。当前侧“fork→exec 只复制1页、额外约1.1MiB、fork约10ms”可重采；旧基线153ms/10,504页未重跑，**12.5× 不可重新认证**。
- 已有回归 `test_elf_demand.sh`、`test_fork_cow.sh`（wp6 修复分支上另行验证）仍通过；功能无回归。

## 4. 结论/改写建议

1. **页缓存 −67.9% 可保留**，但必须写“允许使用更多内存（动态容量 15126–15183页 vs 固定256页）时”；新增同容量证据：fixed-256 adaptive 在 mixed128 比 fixed-256 lru 低 **16.4%**（mixed32 −15.4%），说明 adaptive 旁路本身有同容量收益，但仍不足单独证明“16分片”算法（动态 lru=dynamic adaptive）。
2. **BusyBox 旧 239/1192 数字废弃**，改用本轮 150/1098/150；低内存旧 7513/2072/2052/259/280 等细节废弃，当前 free_frames 1004.14MiB（旧 1008.8 数值也不再引用）。
3. **ELF 643×、CoW 12.5× 的优化前基线未重跑**：只保留“旧文档历史记录”，不纳入本轮已证收益；当前侧重采为 ELF264帧/18扇区/7.23ms、CoW1页/293帧/9.90ms。旧时间在相同宿主未配对，不能把旧当前当新当前。
4. 后续若要把历史优化写成可发表数字，需要：(a) 找到/重建旧 eager loader 与旧 eager CoW 内核版本（或实现 feature flag 切换）；(b) 同宿主同 QEMU 配对跑 ≥5 次取中位数；(c) 保持相同物理内存/完成里程计口径。
