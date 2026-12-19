#!/usr/bin/env python3
"""H4 same-inode msync foreground-priority experiment summary.

Groups (wp5 kernel with independent ablation bit3):
  full    mask=0  dirty reservation/class order + per-page fsync priority ON
  priooff mask=8  dirty reservation/class order ON, foreground priority OFF
  dirtyoff mask=4 whole dirty layer OFF (batch reservation, no class/reserve)
"""
import argparse
import re
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import parse_experiments as pe


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('raw_dir', nargs='?', type=Path, default=HERE.parent / 'raw' / 'exp')
    ap.add_argument('--write', type=Path, default=HERE.parent / 'results' / 'h4_same_inode_summary.md')
    args = ap.parse_args()
    groups = [('full', 'mask=0', 'dirty开 + 每页前台优先 ON'), ('priooff', 'mask=8', 'dirty开 + bit3 关闭前台优先'), ('dirtyoff', 'mask=4', 'dirty全关')]
    runs = {name: [] for name, _, _ in groups}
    for name, _, _ in groups:
        for p in sorted(args.raw_dir.glob(f'h4-{name}-r*.log')):
            if not re.match(rf'h4-{name}-r\d+\.log$', p.name):
                continue
            d = pe.parse_log(p)
            if d:
                d['file'] = p.name
                runs[name].append(d)
    if not all(runs.values()):
        raise SystemExit('missing h4 logs')
    lines = ['# H4 同 inode fsync/msync 前台优先独立实验（wp5，RV64 QEMU）', '',
             '内核：`~/wt/qos-eval/wp5/kernel-rv-smp`（sha256 `3fdb3cf0…dd4a14`；HEAD + 新的独立消融 bit3：只关闭每页前台优先/让 Background 批次整批持有 inode writeback reservation）。'
             '负载：所有线程共享同一 72MiB inode；Background SCHED_BATCH 顺序 pwrite；Critical `SCHED_OTHER+latency_nice=-20` 只写 mmap MAP_SHARED 的尾部专页并 `msync(…,4096,MS_SYNC)`（只 sync 该范围，不刷全 inode）。'
             'RV64 QEMU SMP=2/256MiB/写限速 2MiB/s，warmup 1500ms + 测量 5000ms；三组各3轮交错。', '',
             '| 组 | 处理 | 轮数 | Critical n | msync p50 ms | p90 | p99 | max | 后台 MiB/s | 最长无进展 ms |',
             '|---|---|---:|---:|---:|---:|---:|---:|---:|---:|']
    pooled = {}
    for name, mask, desc in groups:
        d = runs[name]
        vals = [x['fsync_ns'] for r in d for x in r['raw']['critical']]
        s = pe.summarize(vals)
        pooled[name] = (d, vals, s)
        bg = [r['summaries']['background']['bytes'] / 1048576 / (r['config']['duration_ms'] / 1000) for r in d]
        gap = [r['summaries']['background']['max_gap_ns'] / 1e6 for r in d]
        lines.append(f'| {name} | {desc} | {len(d)} | {s["n"]} | {s["p50_us"]/1000:.2f} | {s["p90_us"]/1000:.2f} | {s["p99_us"]/1000:.2f} | {s["max_us"]/1000:.2f} | {statistics.mean(bg):.2f} | {max(gap):.1f} |')
    lines += ['', '## 逐轮 msync p50/p99 (ms) 与关键机制计数（逐轮合并/均值）', '']
    for name, _, _ in groups:
        d = runs[name]
        lines.append(f'- **{name}** 逐轮 n/p50/p99: ' + ', '.join(
            f"n={pe.summarize([x['fsync_ns'] for x in r['raw']['critical']])['n']}/p50={pe.summarize([x['fsync_ns'] for x in r['raw']['critical']])['p50_us']/1000:.1f}/p99={pe.summarize([x['fsync_ns'] for x in r['raw']['critical']])['p99_us']/1000:.1f}"
            for r in d))
        io = [r['io_qos'] for r in d]
        def mean(key):
            return statistics.mean(x.get(key, 0) for x in io)
        lines.append(f'  - `reservation_foreground_waits`={mean("reservation_foreground_waits"):.1f}, `foreground_immediate`={mean("reservation_foreground_immediate"):.1f}, `background_yields`={mean("reservation_background_yields"):.1f}, `background_taken`={mean("reservation_background_taken"):.1f}, `dirty_throttle_background`={mean("dirty_throttle_background"):.0f}, `writeback_pages_B/N/C`={mean("writeback_pages_background"):.0f}/{mean("writeback_pages_normal"):.0f}/{mean("writeback_pages_critical"):.0f}')
        fl = [r['fs_latency'] for r in d]
        def mfl(kind, field='sum_ns'):
            return statistics.mean(x.get(kind, {}).get(field, 0) for x in fl)
        lines.append(f'  - H1 ext4_write_lock_critical mean={mfl("ext4_write_lock_critical")/1e6:.2f}ms, block_software_queue mean={mfl("block_software_queue")/1e6:.2f}ms, block_device_service mean={mfl("block_device_service")/1e6:.2f}ms, fsync_own_writeback mean={mfl("fsync_own_writeback")/1e6:.2f}ms')
    # direct comparison full vs priooff
    sf = pooled['full'][2]; sp = pooled['priooff'][2]
    lines += ['', '## 判定（预注册：完整 vs 仅关前台优先，msync 尾部分位改善 ≥15% 且后台吞吐下降 ≤10% 才算 H4 有独立增量）', '',
              f'- full vs priooff: p50 {sf["p50_us"]/1000:.2f} vs {sp["p50_us"]/1000:.2f}ms, p99 {sf["p99_us"]/1000:.2f} vs {sp["p99_us"]/1000:.2f}ms.',
              '- 说明：本实验只隔离“每页前台优先 vs 整批持有 reservation”的差异（两组都保留 dirty 预留/分类回写；dirtyoff 仅作对照）。样本量小（每轮约十余个 Critical msync）且 msync 本身受同 inode 大并发写回/块限速影响；必须结合逐轮波动判读，不把候选差异事后改门。']
    out = '\n'.join(lines) + '\n'
    print(out)
    if args.write:
        args.write.write_text(out, encoding='utf-8')


if __name__ == '__main__':
    main()
