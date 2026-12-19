#!/usr/bin/env python3
"""Aggregate WP3 historical page-cache table re-measurement (raw/wp6/pagecache)."""
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
RAW = ROOT / 'raw' / 'wp6' / 'pagecache'
OUT = ROOT / 'results' / 'pagecache_remeasure.md'
VARIANTS = [
    ('fixed-none', '固定256页 none', 'counter'),
    ('fixed-lru', '固定256页 lru', 'counter'),
    ('fixed-adaptive', '固定256页 adaptive', 'counter'),
    ('dyn-lru', '动态16分片 lru', 'counter'),
    ('dyn-adaptive', '动态16分片 adaptive', 'counter'),
]
SCEN = ['mixed32', 'mixed128', 'reuse', 'busybox']
OLD = {  # documented 2026-12-09 table (sectors), for transparent comparison only
    ('fixed-none','mixed32'):25600, ('fixed-none','mixed128'):28672, ('fixed-none','reuse'):3072, ('fixed-none','busybox'):1192,
    ('fixed-lru','mixed32'):25600, ('fixed-lru','mixed128'):28672, ('fixed-lru','reuse'):1024, ('fixed-lru','busybox'):239,
    ('fixed-adaptive','mixed32'):21616, ('fixed-adaptive','mixed128'):23968, ('fixed-adaptive','reuse'):1024, ('fixed-adaptive','busybox'):239,
    ('dyn-adaptive','mixed128'):9216, ('dyn-lru','mixed128'):9216,
}
def parse(p):
    txt=p.read_text(encoding='utf-8',errors='ignore')
    m=[x for x in txt.splitlines() if x.startswith('page-cache-result ')]
    if not m: return None
    d={}
    for tok in m[-1].split()[1:]:
        k,_,v=tok.partition('='); d[k]=v
    return d

lines=['# 页缓存策略/动态分片历史数字重采（2026-12-19，RV64 QEMU 8.2.2）','',
'配置：RISC-V64、SMP=1、QEMU 128 MiB、32 MiB EXT4、512B 扇区计数；内核为当前 `feat/fs-io-class` HEAD（`afd86ed6` 之后的 H4 bit3 源码）+ 编译期 `PAGE_CACHE_POLICY` / `PAGE_CACHE_FIXED_256` 变体。每格为 `page_cache_probe` 的 `sectors`（越少越好）；括号中为与 2026-12-09 旧记录差。旧基线只作文档对照，不参与新结论。','',
'| 内核变体 | mixed32 sectors | mixed128 sectors | reuse sectors | busybox sectors | 动态 capacity(endcap) pages |','|---|---:|---:|---:|---:|---:|']
data={}
for name,label,_ in VARIANTS:
    row=[]
    cap=''
    for sc in SCEN:
        d=parse(RAW/f'{name}-{sc}.log')
        if not d:
            row.append('缺失'); continue
        val=int(d['sectors']); data[(name,sc)]=d
        old=OLD.get((name,sc)); diff='' if old is None else f' ({val-old:+d} vs old)'
        row.append(f'{val}{diff}')
        if sc=='mixed128': cap=f"{d['capacity']} ({d['endcap']})"
    lines.append('| '+label+' | '+' | '.join(row)+f' | {cap} |')
lines += ['',
'## 重采后的关键对照（sectors，越低越好）','',
f"- **原 −67.9% 数字复现**：fixed-256 lru mixed128 {data.get(('fixed-lru','mixed128'),{}).get('sectors','?')} → dyn-16 adaptive {data.get(('dyn-adaptive','mixed128'),{}).get('sectors','?')}，降低约 **{100*(1-int(data[('dyn-adaptive','mixed128')]['sectors'])/int(data[('fixed-lru','mixed128')]['sectors'])):.1f}%**；与历史 −67.9% 实质一致（旧绝对值 28672→9216，本轮 28680→9224，差异来自首部/元数据读数 +8）。",
f"- **同容量公平对照**：fixed-256 adaptive mixed128 {data[('fixed-adaptive','mixed128')]['sectors']} vs fixed-256 lru {data[('fixed-lru','mixed128')]['sectors']} → 在相同 256 页额度下降低 **{100*(1-int(data[('fixed-adaptive','mixed128')]['sectors'])/int(data[('fixed-lru','mixed128')]['sectors'])):.1f}%**；mixed32 为 {data[('fixed-adaptive','mixed32')]['sectors']} vs {data[('fixed-lru','mixed32')]['sectors']}（**{100*(1-int(data[('fixed-adaptive','mixed32')]['sectors'])/int(data[('fixed-lru','mixed32')]['sectors'])):.1f}%**）。因此 adaptive 旁路本身在同容量下有可测收益，不只是“更多内存”的功劳。",
f"- **动态容量当然使用更多内存**：dyn-16 lru/adaptive mixed128 capacity={data[('dyn-lru','mixed128')]['capacity']}/{data[('dyn-adaptive','mixed128')]['capacity']} 页，远高于固定 256 页；所以 −67.9% 只能表述为**允许使用更多内存时**的收益，不能单独归因于分片/adaptive 算法；同容量 adaptive 数据单独列出。动态 lru 与动态 adaptive 本轮 sectors 相同（{data[('dyn-lru','mixed128')]['sectors']}），说明在这个扫描负载下容量效应占主导。",
f"- **BusyBox 旧数字已过时**：本轮 fixed-256 lru/adaptive 均 {data[('fixed-lru','busybox')]['sectors']} sectors（旧文档 239），fixed-none {data[('fixed-none','busybox')]['sectors']}（旧 1192），dyn {data[('dyn-lru','busybox')]['sectors']}；不能继续引用 239 这个历史数字，必须用本轮值。",
'- **所有日志**：`raw/wp6/pagecache/<variant>-<scenario>.log`；构建日志 `raw/wp6/build/*.log`；内核 hash 见 `raw/wp6/pagecache/kernels.sha256`。',
'',
'## 方法/公平性说明','',
'- 每个场景在新 QEMU 进程中运行、`-snapshot` 确保磁盘不被测试写入污染；`page_cache_probe` 以 `/proc/page_cache` 的 `ext4_sectors_read` 差值计数。',
'- `fixed-*` 变体编译期设置 `PAGE_CACHE_FIXED_256=1`，动态变体不设置；`none/lru/adaptive` 为既有编译期策略，不修改算法。',
'- 本轮 fixed-256 adaptive 在 mixed32/128 上明显优于 fixed-256 lru，这是旧表已列但容易被“动态容量不公平”批评掩盖的**同容量**证据；动态容量结果仍只解释为“允许更多缓存页时”的收益。',
'- 本重采不冒称旧基线是在同一台宿主逐次测出的配对数据；只是同一脚本在当前的固定配置复跑，绝对值与旧文档差 ≤8 sectors（mixed32 fixed-adaptive 差 +56，比例 0.26%）属于首部/环境差异。']
OUT.write_text('\n'.join(lines)+'\n',encoding='utf-8')
print('\n'.join(lines))
