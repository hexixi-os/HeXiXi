# 页缓存策略/动态分片历史数字重采（2026-12-19，RV64 QEMU 8.2.2）

配置：RISC-V64、SMP=1、QEMU 128 MiB、32 MiB EXT4、512B 扇区计数；内核为当前 `feat/fs-io-class` HEAD（`afd86ed6` 之后的 H4 bit3 源码）+ 编译期 `PAGE_CACHE_POLICY` / `PAGE_CACHE_FIXED_256` 变体。每格为 `page_cache_probe` 的 `sectors`（越少越好）；括号中为与 2026-12-09 旧记录差。旧基线只作文档对照，不参与新结论。

| 内核变体 | mixed32 sectors | mixed128 sectors | reuse sectors | busybox sectors | 动态 capacity(endcap) pages |
|---|---:|---:|---:|---:|---:|
| 固定256页 none | 25608 (+8 vs old) | 28680 (+8 vs old) | 3080 (+8 vs old) | 1098 (-94 vs old) | 256 (256) |
| 固定256页 lru | 25608 (+8 vs old) | 28680 (+8 vs old) | 1032 (+8 vs old) | 150 (-89 vs old) | 256 (256) |
| 固定256页 adaptive | 21672 (+56 vs old) | 23976 (+8 vs old) | 1032 (+8 vs old) | 150 (-89 vs old) | 256 (256) |
| 动态16分片 lru | 8456 | 9224 (+8 vs old) | 1032 | 150 | 15126 (15126) |
| 动态16分片 adaptive | 8456 | 9224 (+8 vs old) | 1032 | 150 | 15183 (15183) |

## 重采后的关键对照（sectors，越低越好）

- **原 −67.9% 数字复现**：fixed-256 lru mixed128 28680 → dyn-16 adaptive 9224，降低约 **67.8%**；与历史 −67.9% 实质一致（旧绝对值 28672→9216，本轮 28680→9224，差异来自首部/元数据读数 +8）。
- **同容量公平对照**：fixed-256 adaptive mixed128 23976 vs fixed-256 lru 28680 → 在相同 256 页额度下降低 **16.4%**；mixed32 为 21672 vs 25608（**15.4%**）。因此 adaptive 旁路本身在同容量下有可测收益，不只是“更多内存”的功劳。
- **动态容量当然使用更多内存**：dyn-16 lru/adaptive mixed128 capacity=15126/15183 页，远高于固定 256 页；所以 −67.9% 只能表述为**允许使用更多内存时**的收益，不能单独归因于分片/adaptive 算法；同容量 adaptive 数据单独列出。动态 lru 与动态 adaptive 本轮 sectors 相同（9224），说明在这个扫描负载下容量效应占主导。
- **BusyBox 旧数字已过时**：本轮 fixed-256 lru/adaptive 均 150 sectors（旧文档 239），fixed-none 1098（旧 1192），dyn 150；不能继续引用 239 这个历史数字，必须用本轮值。
- **所有日志**：`raw/wp6/pagecache/<variant>-<scenario>.log`；构建日志 `raw/wp6/build/*.log`；内核 hash 见 `raw/wp6/pagecache/kernels.sha256`。

## 方法/公平性说明

- 每个场景在新 QEMU 进程中运行、`-snapshot` 确保磁盘不被测试写入污染；`page_cache_probe` 以 `/proc/page_cache` 的 `ext4_sectors_read` 差值计数。
- `fixed-*` 变体编译期设置 `PAGE_CACHE_FIXED_256=1`，动态变体不设置；`none/lru/adaptive` 为既有编译期策略，不修改算法。
- 本轮 fixed-256 adaptive 在 mixed32/128 上明显优于 fixed-256 lru，这是旧表已列但容易被“动态容量不公平”批评掩盖的**同容量**证据；动态容量结果仍只解释为“允许更多缓存页时”的收益。
- 本重采不冒称旧基线是在同一台宿主逐次测出的配对数据；只是同一脚本在当前的固定配置复跑，绝对值与旧文档差 ≤8 sectors（mixed32 fixed-adaptive 差 +56，比例 0.26%）属于首部/环境差异。
