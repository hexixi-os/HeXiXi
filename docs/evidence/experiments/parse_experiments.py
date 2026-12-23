#!/usr/bin/env python3
"""Parse qos_pressure QEMU logs into raw CSV, per-run metrics and summaries.

Statistical definitions:
  * Quantiles are exact nearest-rank on the collected raw samples:
    sorted[ceil(p*n)-1] (no histogram bucket approximation).
  * 95% confidence intervals are deterministic percentile bootstrap intervals
    over pooled samples (2000 resamples, seed 20261218).
  * fs_latency histogram values are lower-bound power-of-two estimates and are
    reported only as mechanism counters, never as the headline latency.
"""
import argparse
import csv
import json
import math
import random
import re
import statistics
from pathlib import Path

ROUND_RE = re.compile(r'^(?:.*-)?(a\d+)-r(\d+)\.log$')


def quantile(sorted_vals, p):
    if not sorted_vals:
        return None
    idx = max(0, math.ceil(p * len(sorted_vals)) - 1)
    return sorted_vals[idx]


def parse_proc(text, tag, path_suffix):
    marker = f'QOS_PROC_BEGIN,{tag},{path_suffix}'
    start = text.find(marker)
    if start < 0:
        return {}
    start = text.find('\n', start)
    if start < 0:
        return {}
    end = text.find(f'QOS_PROC_END,{tag},{path_suffix}', start)
    body = text[start + 1:end if end >= 0 else len(text)]
    out = {}
    for ln in body.splitlines():
        if '=' in ln and not ln.startswith('QOS_'):
            k, v = ln.split('=', 1)
            k = k.strip()
            v = v.strip()
            if k.endswith('_buckets'):
                continue
            try:
                out[k] = int(v)
            except ValueError:
                out[k] = v
    return out


def parse_latency(text):
    out = {}
    for m in re.finditer(r'^(\w+) count=(\d+) sum_ns=(\d+) max_ns=(\d+) p50_ns=(\d+) p90_ns=(\d+) p99_ns=(\d+)', text, re.M):
        name = m.group(1)
        out[name] = dict(count=int(m.group(2)), sum_ns=int(m.group(3)), max_ns=int(m.group(4)),
                         p50_ns=int(m.group(5)), p90_ns=int(m.group(6)), p99_ns=int(m.group(7)))
    return out


def parse_log(path):
    text = path.read_text(encoding='utf-8', errors='ignore').replace('\r\n', '\n').replace('\r', '\n')
    m = re.search(r'QOS_CONFIG,mask=(\d+),warmup_ms=(\d+),duration_ms=(\d+),bg_threads=(\d+),region_mb=(\d+),period_us=(\d+)', text)
    if not m or 'QOS_DONE' not in text:
        return None
    cfg = dict(zip(['mask', 'warmup_ms', 'duration_ms', 'bg_threads', 'region_mb', 'period_us'], map(int, m.groups())))
    raw = {'critical': [], 'normal': []}
    for cls in raw:
        for mm in re.finditer(r'^QOS_RAW,%s,(\d+),(\d+),(\d+),(\d+),(-?\d+)' % cls, text, re.M):
            raw[cls].append(dict(idx=int(mm.group(1)), write_ns=int(mm.group(2)), fsync_ns=int(mm.group(3)),
                                 total_ns=int(mm.group(4)), rc=int(mm.group(5))))
    summaries = {}
    for mm in re.finditer(r'^QOS_SUMMARY,(\w+),(.*)$', text, re.M):
        d = {}
        for part in mm.group(2).split(','):
            if '=' in part:
                k, v = part.split('=', 1)
                try:
                    d[k] = int(v)
                except ValueError:
                    d[k] = v
        summaries[mm.group(1)] = d
    page = parse_proc(text, 'after', '/proc/page_cache')
    ioq = parse_proc(text, 'after', '/proc/io_qos')
    lat = parse_latency(text)
    return dict(config=cfg, raw=raw, summaries=summaries, page=page, io_qos=ioq, fs_latency=lat)


def summarize(vals):
    vals = sorted(vals)
    if not vals:
        return {}
    return {
        'n': len(vals),
        'p50_us': quantile(vals, .50) / 1000,
        'p90_us': quantile(vals, .90) / 1000,
        'p99_us': quantile(vals, .99) / 1000,
        'p999_us': quantile(vals, .999) / 1000 if len(vals) >= 1000 else None,
        'max_us': vals[-1] / 1000,
        'mean_us': sum(vals) / len(vals) / 1000,
    }


def bootstrap_ci(vals, p, nres=2000, seed=20261218):
    if len(vals) < 2:
        return None
    rng = random.Random(seed)
    n = len(vals)
    stats = []
    for _ in range(nres):
        sample = sorted(rng.choice(vals) for _ in range(n))
        stats.append(quantile(sample, p))
    stats.sort()
    return [quantile(stats, .025) / 1000, quantile(stats, .975) / 1000]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('raw_dir', type=Path, nargs='?', default=Path(__file__).resolve().parents[2] / 'raw' / 'exp')
    ap.add_argument('out_dir', type=Path, nargs='?', default=Path(__file__).resolve().parents[2] / 'results')
    ap.add_argument('--prefix', default='matrix-')
    args = ap.parse_args()
    args.out_dir.mkdir(parents=True, exist_ok=True)
    runs = []
    logs = sorted(args.raw_dir.glob(f'{args.prefix}*-r*.log'))
    logs = [p for p in logs if ROUND_RE.search(p.name)]
    for p in logs:
        m = ROUND_RE.search(p.name)
        group, rnd = m.group(1), int(m.group(2))
        data = parse_log(p)
        if data is None:
            print(f'SKIP incomplete log {p.name}')
            continue
        data['tag'] = p.stem
        data['group'] = group
        data['round'] = rnd
        data['log'] = str(p)
        runs.append(data)
    if not runs:
        raise SystemExit('no complete matrix logs found')

    # Raw sample CSV
    with (args.out_dir / 'matrix_samples.csv').open('w', newline='', encoding='utf-8') as f:
        w = csv.writer(f)
        w.writerow(['tag', 'group', 'round', 'class', 'idx', 'write_ns', 'fsync_ns', 'total_ns', 'rc'])
        for r in runs:
            for cls in ('critical', 'normal'):
                for s in r['raw'][cls]:
                    w.writerow([r['tag'], r['group'], r['round'], cls, s['idx'], s['write_ns'], s['fsync_ns'], s['total_ns'], s['rc']])

    # Per-run CSV
    fields = ['tag', 'group', 'round', 'mask', 'critical_n', 'critical_errors', 'normal_n', 'normal_errors',
              'critical_fsync_p50_us', 'critical_fsync_p90_us', 'critical_fsync_p99_us', 'critical_fsync_max_us',
              'critical_fsync_mean_us', 'critical_write_p50_us', 'normal_fsync_p50_us', 'normal_fsync_p99_us',
              'bg_bytes', 'bg_mib_per_s', 'bg_max_gap_ms', 'dirty_throttle_background', 'dirty_throttle_normal',
              'dirty_throttle_critical', 'critical_over_budget', 'reservation_foreground_immediate',
              'reservation_foreground_waits', 'reservation_background_taken', 'reservation_background_yields',
              'writeback_pages_background', 'writeback_pages_normal', 'writeback_pages_critical',
              'dirty_background_end', 'dirty_foreground_end', 'dirty_critical_end', 'dirty_budget', 'dirty_background_limit',
              'critical_requests', 'foreground_requests', 'background_requests', 'background_worker_passes',
              'block_software_queue_count', 'block_device_service_count', 'fsync_wait_writeback_count',
              'fsync_own_writeback_count', 'fsync_device_flush_count', 'fsync_count', 'dirty_throttle_count']
    per_run_rows = []
    for r in runs:
        cfg = r['config']
        cs = summarize([x['fsync_ns'] for x in r['raw']['critical']])
        cw = summarize([x['write_ns'] for x in r['raw']['critical']])
        ns = summarize([x['fsync_ns'] for x in r['raw']['normal']])
        summ = r['summaries']
        bg = summ.get('background', {})
        dur_s = cfg['duration_ms'] / 1000.0
        ioq = r['io_qos']
        lat = r['fs_latency']
        def lat_count(name):
            return lat.get(name, {}).get('count', 0)
        row = {
            'tag': r['tag'], 'group': r['group'], 'round': r['round'], 'mask': cfg['mask'],
            'critical_n': cs['n'], 'critical_errors': summ.get('critical', {}).get('errors', 0),
            'normal_n': ns['n'], 'normal_errors': summ.get('normal', {}).get('errors', 0),
            'critical_fsync_p50_us': round(cs['p50_us'], 1), 'critical_fsync_p90_us': round(cs['p90_us'], 1),
            'critical_fsync_p99_us': round(cs['p99_us'], 1), 'critical_fsync_max_us': round(cs['max_us'], 1),
            'critical_fsync_mean_us': round(cs['mean_us'], 1), 'critical_write_p50_us': round(cw['p50_us'], 1),
            'normal_fsync_p50_us': round(ns.get('p50_us', 0), 1), 'normal_fsync_p99_us': round(ns.get('p99_us', 0), 1),
            'bg_bytes': bg.get('bytes', 0), 'bg_mib_per_s': round(bg.get('bytes', 0) / 1048576 / dur_s, 2),
            'bg_max_gap_ms': round(bg.get('max_gap_ns', 0) / 1e6, 2),
            'dirty_throttle_background': ioq.get('dirty_throttle_background', 0),
            'dirty_throttle_normal': ioq.get('dirty_throttle_normal', 0),
            'dirty_throttle_critical': ioq.get('dirty_throttle_critical', 0),
            'critical_over_budget': ioq.get('critical_over_budget', 0),
            'reservation_foreground_immediate': ioq.get('reservation_foreground_immediate', 0),
            'reservation_foreground_waits': ioq.get('reservation_foreground_waits', 0),
            'reservation_background_taken': ioq.get('reservation_background_taken', 0),
            'reservation_background_yields': ioq.get('reservation_background_yields', 0),
            'writeback_pages_background': ioq.get('writeback_pages_background', 0),
            'writeback_pages_normal': ioq.get('writeback_pages_normal', 0),
            'writeback_pages_critical': ioq.get('writeback_pages_critical', 0),
            'dirty_background_end': r['page'].get('dirty_background', 0),
            'dirty_foreground_end': r['page'].get('dirty_foreground', 0),
            'dirty_critical_end': r['page'].get('dirty_critical', 0),
            'dirty_budget': r['page'].get('dirty_budget', 0),
            'dirty_background_limit': r['page'].get('dirty_background_limit', 0),
            'critical_requests': ioq.get('critical_requests', 0),
            'foreground_requests': ioq.get('foreground_requests', 0),
            'background_requests': ioq.get('background_requests', 0),
            'background_worker_passes': ioq.get('background_worker_passes', 0),
            'block_software_queue_count': lat_count('block_software_queue'),
            'block_device_service_count': lat_count('block_device_service'),
            'fsync_wait_writeback_count': lat_count('fsync_wait_writeback'),
            'fsync_own_writeback_count': lat_count('fsync_own_writeback'),
            'fsync_device_flush_count': lat_count('fsync_device_flush'),
            'fsync_count': lat_count('fsync'), 'dirty_throttle_count': lat_count('dirty_throttle'),
        }
        per_run_rows.append(row)
    with (args.out_dir / 'matrix_runs.csv').open('w', newline='', encoding='utf-8') as f:
        w = csv.DictWriter(f, fieldnames=fields)
        w.writeheader()
        for row in per_run_rows:
            w.writerow(row)

    groups = sorted(set(r['group'] for r in runs))
    group_summary = {}
    md = []
    md.append('# QEMU 压力矩阵汇总（自动生成）\n')
    c0 = runs[0]['config']
    md.append(f"样本：QEMU（架构以对应运行脚本、原始日志与结果目录为准）SMP=2、256 MiB、VIRTIO 盘写限速 2 MiB/s，warmup {c0['warmup_ms']} ms + 测量 {c0['duration_ms']} ms；"
              f"后台 {c0['bg_threads']} 线程 SCHED_BATCH 覆盖 {c0['region_mb']} MiB 文件，Critical 约每 {c0['period_us']/1000:g} ms 写 256 B 并 fsync，Normal 约每 50 ms 一次。"
              "各轮交错执行；原始样本见 `matrix_samples.csv`，逐轮指标见 `matrix_runs.csv`。\n")
    md.append('分位数为精确最近秩（raw samples），95% CI 为 pooled bootstrap（2000 次，seed 20261218）；'
              'p999 仅在 n≥1000 时报告，n<1000 的组以 — 表示不报告。\n')
    md.append('\n## 分组汇总（各轮合并原始样本）\n')
    md.append('| 组 | 消融 mask | 轮数 | Critical 样本数 | Critical fsync p50 µs [95% CI] | p90 µs | p99 µs [95% CI] | p999 µs* | max µs | Normal p50 µs | p99 µs | 后台吞吐 MiB/s（均值[范围]） | 后台最长间隔 ms（max） |')
    md.append('|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|')
    for g in groups:
        gr = [r for r in runs if r['group'] == g]
        cfs = [x['fsync_ns'] for r in gr for x in r['raw']['critical']]
        cs = summarize(cfs)
        nfs = [x['fsync_ns'] for r in gr for x in r['raw']['normal']]
        ns = summarize(nfs)
        rows = [row for row in per_run_rows if row['group'] == g]
        tp = [row['bg_mib_per_s'] for row in rows]
        gaps = [row['bg_max_gap_ms'] for row in rows]
        ci50 = bootstrap_ci(cfs, .50)
        ci99 = bootstrap_ci(cfs, .99)
        group_summary[g] = dict(
            mask=gr[0]['config']['mask'], rounds=len(gr), samples=cs['n'], critical_fsync=cs,
            critical_fsync_ci95_p50_us=ci50, critical_fsync_ci95_p99_us=ci99,
            normal_fsync=ns,
            bg_mib_per_s_mean=statistics.mean(tp), bg_mib_per_s_range=[min(tp), max(tp)],
            bg_max_gap_ms_max=max(gaps),
            per_round_critical_p50=[summarize([x['fsync_ns'] for x in r['raw']['critical']])['p50_us'] for r in gr],
            per_round_critical_p99=[summarize([x['fsync_ns'] for x in r['raw']['critical']])['p99_us'] for r in gr],
            dirty_throttle_background_mean=statistics.mean(row['dirty_throttle_background'] for row in rows),
            writeback_pages_background_mean=statistics.mean(row['writeback_pages_background'] for row in rows),
            critical_requests_mean=statistics.mean(row['critical_requests'] for row in rows),
            background_requests_mean=statistics.mean(row['background_requests'] for row in rows),
            fsync_wait_writeback_count_mean=statistics.mean(row['fsync_wait_writeback_count'] for row in rows),
            fsync_own_writeback_count_mean=statistics.mean(row['fsync_own_writeback_count'] for row in rows),
            reservation_foreground_waits_mean=statistics.mean(row['reservation_foreground_waits'] for row in rows),
        )
        p999 = cs.get('p999_us')
        p999_text = f'{p999:.1f}' if p999 is not None else '—'
        md.append('| {g} | {mask} | {rounds} | {n} | {p50:.1f} [{ci50:.1f}, {ci50h:.1f}] | {p90:.1f} | {p99:.1f} [{ci99:.1f}, {ci99h:.1f}] | {p999} | {mx:.1f} | {np50:.1f} | {np99:.1f} | {tp:.2f} [{tplo:.2f}, {tphi:.2f}] | {gap:.1f} |'.format(
            g=g, mask=gr[0]['config']['mask'], rounds=len(gr), n=cs['n'], p50=cs['p50_us'],
            ci50=ci50[0], ci50h=ci50[1], p90=cs['p90_us'], p99=cs['p99_us'], ci99=ci99[0], ci99h=ci99[1],
            p999=p999_text, mx=cs['max_us'], np50=ns['p50_us'], np99=ns['p99_us'], tp=statistics.mean(tp), tplo=min(tp), tphi=max(tp),
            gap=max(gaps)))

    md.append('\n## 逐轮 Critical fsync p50 / p99（µs）\n')
    md.append('| 组 | 轮 | mask | n | p50 µs | p90 µs | p99 µs | max µs | 后台吞吐 MiB/s | dirty_throttle_background | 回写页 B/N/C | critical_requests |')
    md.append('|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|')
    for row in per_run_rows:
        md.append('| {group} | {round} | {mask} | {critical_n} | {critical_fsync_p50_us} | {critical_fsync_p90_us} | {critical_fsync_p99_us} | {critical_fsync_max_us} | {bg_mib_per_s} | {dirty_throttle_background} | {writeback_pages_background}/{writeback_pages_normal}/{writeback_pages_critical} | {critical_requests} |'.format(**row))

    md.append('\n## 机制计数（逐轮均值）\n')
    md.append('| 组 | dirty_throttle_background | dirty_throttle_normal | dirty_throttle_critical | critical_over_budget | reservation fg waits | reservation bg yields | writeback pages B/N/C | 后台吞吐 MiB/s |')
    md.append('|---|---:|---:|---:|---:|---:|---:|---|---:|')
    for g in groups:
        rows = [row for row in per_run_rows if row['group'] == g]
        mean = lambda k: statistics.mean(row[k] for row in rows)
        md.append(f'| {g} | {mean("dirty_throttle_background"):.0f} | {mean("dirty_throttle_normal"):.0f} | {mean("dirty_throttle_critical"):.0f} | {mean("critical_over_budget"):.0f} | {mean("reservation_foreground_waits"):.1f} | {mean("reservation_background_yields"):.1f} | {mean("writeback_pages_background"):.0f}/{mean("writeback_pages_normal"):.0f}/{mean("writeback_pages_critical"):.0f} | {mean("bg_mib_per_s"):.2f} |')

    (args.out_dir / 'matrix_summary.md').write_text('\n'.join(md) + '\n', encoding='utf-8')
    (args.out_dir / 'matrix_summary.json').write_text(json.dumps({'group_summary': group_summary, 'runs': per_run_rows}, ensure_ascii=False, indent=2), encoding='utf-8')
    print('\n'.join(md[:20]))
    print(f'wrote {args.out_dir}/matrix_summary.md, matrix_runs.csv, matrix_samples.csv, matrix_summary.json')


if __name__ == '__main__':
    main()
