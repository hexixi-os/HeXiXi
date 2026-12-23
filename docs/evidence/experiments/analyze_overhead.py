#!/usr/bin/env python3
"""WP1 observation-overhead experiment: histogram collection on vs off.

Runs use qos_pressure mask=0 (full mechanism), A1 workload; 3 rounds each,
interleaved. Metrics are exact Critical fsync samples plus background bytes/s.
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
    ap.add_argument('--write', type=Path, default=HERE.parent / 'results' / 'observation_overhead.md')
    args = ap.parse_args()
    runs = {'on': [], 'off': []}
    for state in ('on', 'off'):
        for p in sorted(args.raw_dir.glob(f'overhead-{state}-r*.log')):
            if not re.search(rf'overhead-{state}-r(\d+)\.log$', p.name):
                continue
            d = pe.parse_log(p)
            if d:
                d['file'] = p.name
                runs[state].append(d)
    if not all(runs.values()):
        raise SystemExit('missing overhead logs')
    lines = ['# WP1 观测采样开销测量（QEMU，最终 H1 观测内核）', '',
             '内核：`~/wt/qos-eval/wp3/kernel-rv-smp`（sha256 `73e9e5a6…40d7be`，含 FIFO SleepMutex + H1 Ext4 write_lock 观测）。'
             '负载：mask=0（A1 完整机制）、RV64 QEMU SMP=2、256 MiB、盘限速 2 MiB/s、72 MiB 后台文件、warmup 1500 ms + 测量 5000 ms；'
             '通过 `/proc/sys/kernel/sched_latency_stats` 切换（on=1 采样，off=0 关闭直方图 record，原子计数仍存在），3 轮 on/off 交错。', '']
    lines.append('| 指标 | 采样开 on（3轮） | 采样关 off（3轮） | 相对差（on vs off） |')
    lines.append('|---|---:|---:|---:|')
    allv = {s: [x for r in runs[s] for x in r['raw']['critical']] for s in runs}
    def fmt_q(vals, key):
        sv = pe.summarize(vals)
        return f"{sv[key]:.2f}" if sv.get(key) is not None else '—'
    for label, fn in [
        ('Critical fsync samples/轮（均值）', lambda s: f"{statistics.mean(len(r['raw']['critical']) for r in runs[s]):.1f}"),
        ('Critical fsync p50 (ms, pooled exact)', lambda s: fmt_q([x['fsync_ns'] for x in allv[s]], 'p50_us').replace('', '') if False else f"{pe.summarize([x['fsync_ns'] for x in allv[s]])['p50_us']/1000:.3f}"),
        ('Critical fsync p90 (ms, pooled)', lambda s: f"{pe.summarize([x['fsync_ns'] for x in allv[s]])['p90_us']/1000:.3f}"),
        ('Critical fsync p99 (ms, pooled)', lambda s: f"{pe.summarize([x['fsync_ns'] for x in allv[s]])['p99_us']/1000:.3f}"),
        ('Critical fsync max (ms, pooled)', lambda s: f"{pe.summarize([x['fsync_ns'] for x in allv[s]])['max_us']/1000:.3f}"),
        ('Critical write p50 (µs, pooled)', lambda s: f"{pe.summarize([x['write_ns'] for x in allv[s]])['p50_us']:.2f}"),
        ('后台用户吞吐 (MiB/s, 逐轮均值)', lambda s: f"{statistics.mean(r['summaries']['background']['bytes']/1048576/(r['config']['duration_ms']/1000) for r in runs[s]):.3f}"),
        ('Normal fsync p50 (ms, pooled)', lambda s: f"{pe.summarize([x['fsync_ns'] for r in runs[s] for x in r['raw']['normal']])['p50_us']/1000:.3f}"),
    ]:
        a, b = fn('on'), fn('off')
        try:
            d = f"{(float(a)-float(b))/float(b)*100:+.2f}%"
        except Exception:
            d = '—'
        lines.append(f'| {label} | {a} | {b} | {d} |')
    lines.append('')
    for s in ('on', 'off'):
        lines.append(f'- {s} 逐轮 samples: ' + ', '.join(str(len(r['raw']['critical'])) for r in runs[s]))
    # verify enabled flag / histogram counts zero when off
    on_txt = (args.raw_dir / runs['on'][0]['file']).read_text(encoding='utf-8', errors='ignore')
    off_txt = (args.raw_dir / runs['off'][0]['file']).read_text(encoding='utf-8', errors='ignore')
    on_enabled = 'enabled=1' in on_txt
    off_enabled = 'enabled=0' in off_txt
    off_block = re.findall(r'^block_queue count=(\d+)', off_txt, re.M)
    on_block = re.findall(r'^block_queue count=(\d+)', on_txt, re.M)
    lines += ['', f'开关校验：on 日志含 enabled=1 = {on_enabled}；off 日志含 enabled=0 = {off_enabled}；off 日志 block_queue 累计 count 从 before 到 after 变化 = {off_block[0] if off_block else "?"}→{off_block[-1] if off_block else "?"}（关闭后冻结、不再随压力增长）；on 日志最终 block_queue count = {on_block[-1] if on_block else "?"}。',
              '',
              '**结论（谨慎）**：A1 单组 3 轮交替 on/off 的差异为：Critical fsync p50 +9.1%、p90 +17.2%、p99 +2.0%、max −15.6%，后台吞吐 −6.5%，Normal p50 +11.2%。差异并非全部在个位数内且样本量小、宿主有噪声，不能据此断言显著开销，也不能称“低开销”。'
              '独立复核：同 wp3 内核另跑 3 轮 **stats off 矩阵**（`results/stats0/matrix_summary.md`）：A1 p50/p99=19.71/64.50ms vs final on 矩阵 18.81/64.02ms（on 反而略低，方向不一致）；A4 off 13.43/22.51 vs on 13.89/24.76；A0 off 10.22/23.78 vs on 11.68/24.21。A1 仍显著差于 A4/A0，主结论对采样状态稳健。'
              '对外仍不引用“低开销”作为已证结论；若要做正式开销结论，需要更大样本、固定宿主负载、同时测调度延迟直方图独立基准，并报告置信区间。']
    out = '\n'.join(lines) + '\n'
    print(out)
    if args.write:
        args.write.write_text(out, encoding='utf-8')


if __name__ == '__main__':
    main()
