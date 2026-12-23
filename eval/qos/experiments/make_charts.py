#!/usr/bin/env python3
"""Generate the three main evidence SVG charts from matrix raw logs/JSON (no third-party deps)."""
import json
import math
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import parse_experiments as pe

ROOT = HERE.parent
RAW = ROOT / 'raw' / 'exp'
RES = ROOT / 'results'
CHARTS = RES / 'charts'
CHARTS.mkdir(parents=True, exist_ok=True)

COLORS = {'a0': '#9aa7b4', 'a4': '#4f8fc0', 'a1': '#c74b50', 'a2': '#e0a13b', 'a3': '#7a5fb5'}
LABELS = {'a0': 'A0 all off', 'a4': 'A4 dirty off', 'a1': 'A1 full', 'a2': 'A2 CPU off', 'a3': 'A3 block off'}
ORDER = ['a0', 'a4', 'a1', 'a2', 'a3']


def esc(s):
    return str(s).replace('&', '&amp;').replace('<', '&lt;').replace('>', '&gt;')


def save_svg(name, width, height, body):
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">' \
          f'<rect width="100%" height="100%" fill="#ffffff"/><g font-family="Segoe UI, Arial, sans-serif" font-size="13" fill="#1d2733">{body}</g></svg>\n'
    (CHARTS / name).write_text(svg, encoding='utf-8')


def main():
    js = json.loads((RES / 'matrix_summary.json').read_text(encoding='utf-8'))
    gs = js['group_summary']
    groups = [g for g in ORDER if g in gs]

    # Chart 1: grouped bars Critical fsync p50/p90/p99 (ms, linear scale)
    W, H = 900, 480
    left, top, plot_w, plot_h = 80, 70, 760, 330
    maxv = max(gs[g]['critical_fsync'][k] / 1000 for g in groups for k in ('p50_us', 'p90_us', 'p99_us'))
    ymax = math.ceil(maxv / 100) * 100 or 1
    main_rounds = max(gs[g]['rounds'] for g in groups if g in ('a0', 'a4', 'a1'))
    extra_rounds = max((gs[g]['rounds'] for g in groups if g not in ('a0', 'a4', 'a1')), default=0)
    body = [f'<text x="20" y="28" font-size="18" font-weight="600">Critical fsync latency under background write pressure (RV64 QEMU, {main_rounds}/{extra_rounds} interleaved rounds)</text>',
            f'<text x="20" y="48" font-size="12" fill="#5b6773">exact nearest-rank quantiles of raw samples; A0/A4/A1 {main_rounds} rounds, A2/A3 {extra_rounds} rounds; lower is better</text>']
    for i in range(6):
        v = ymax * i / 5
        y = top + plot_h - plot_h * i / 5
        body.append(f'<line x1="{left}" y1="{y:.1f}" x2="{left+plot_w}" y2="{y:.1f}" stroke="#dce3ea" stroke-width="1"/>')
        body.append(f'<text x="{left-8}" y="{y+4:.1f}" text-anchor="end" font-size="11" fill="#5b6773">{v:.0f}</text>')
    body.append(f'<text x="18" y="{top+plot_h/2}" transform="rotate(-90 18 {top+plot_h/2})" text-anchor="middle" font-size="12" fill="#5b6773">latency (ms)</text>')
    gw = plot_w / len(groups)
    metrics = [('p50_us', '#8fb3d1', 'p50'), ('p90_us', '#4f80a8', 'p90'), ('p99_us', '#223f63', 'p99')]
    for gi, g in enumerate(groups):
        cx0 = left + gi * gw
        bw = gw * 0.19
        for mi, (key, color, label) in enumerate(metrics):
            v = gs[g]['critical_fsync'][key] / 1000
            h = plot_h * v / ymax
            x = cx0 + gw * 0.22 + mi * (bw + 4)
            y = top + plot_h - h
            body.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{bw:.1f}" height="{h:.1f}" fill="{color}"/>')
            body.append(f'<text x="{x+bw/2:.1f}" y="{y-3:.1f}" text-anchor="middle" font-size="9" fill="#1d2733">{v:.0f}</text>')
        body.append(f'<text x="{cx0+gw/2:.1f}" y="{top+plot_h+20}" text-anchor="middle" font-size="12" font-weight="600">{esc(LABELS.get(g,g))}</text>')
        body.append(f'<text x="{cx0+gw/2:.1f}" y="{top+plot_h+36}" text-anchor="middle" font-size="10" fill="#5b6773">n={gs[g]["samples"]}, mask={gs[g]["mask"]}</text>')
    for mi, (_, color, label) in enumerate(metrics):
        lx = left + mi * 90
        body.append(f'<rect x="{lx}" y="{H-34}" width="14" height="12" fill="{color}"/><text x="{lx+20}" y="{H-23}" font-size="12">{label}</text>')
    save_svg('critical_fsync_tail.svg', W, H, ''.join(body))

    # Chart 2: mean per-op fs latency decomposition (log-scale horizontal bars)
    runs = {}
    log_prefix = os.environ.get('CHART_LOG_PREFIX', 'wp2final')
    for p in sorted(RAW.glob(f'{log_prefix}-*-r*.log')):
        m = pe.ROUND_RE.search(p.name)
        if not m:
            continue
        d = pe.parse_log(p)
        if not d:
            continue
        runs.setdefault(m.group(1), []).append(d)
    kinds = [('fsync_own_writeback', 'fsync own writeback'), ('fsync_wait_writeback', 'fsync wait inode writeback reservation'),
             ('fsync_device_flush', 'fsync device flush'), ('block_device_service', 'block device service'),
             ('block_software_queue', 'block software queue')]
    means = {}
    for g in groups:
        means[g] = {}
        for k, _ in kinds:
            num = sum(d['fs_latency'].get(k, {}).get('sum_ns', 0) for d in runs.get(g, []))
            den = sum(d['fs_latency'].get(k, {}).get('count', 0) for d in runs.get(g, []))
            means[g][k] = (num / den / 1000) if den else 0
    W, H = 900, 440
    left, top, plot_w = 250, 80, 580
    row_h = 52
    maxv = max(v for g in groups for v in means[g].values() if v > 0) or 1
    lmax = math.log10(maxv * 1.5)
    lmin = -1
    body = ['<text x="20" y="28" font-size="18" font-weight="600">Wait decomposition: mean per-operation time from /proc/fs_latency sums (log scale)</text>',
            '<text x="20" y="48" font-size="12" fill="#5b6773">histogram sums are ns; mean per recorded op in µs; includes all tasks (Critical + Normal); own writeback dominates</text>']
    for xi in range(0, 5):
        val = 10 ** (lmin + (lmax - lmin) * xi / 4)
        x = left + plot_w * xi / 4
        body.append(f'<line x1="{x:.1f}" y1="{top-5}" x2="{x:.1f}" y2="{top+len(groups)*row_h+5}" stroke="#e3e8ee"/>')
        body.append(f'<text x="{x:.1f}" y="{top-10}" text-anchor="middle" font-size="10" fill="#5b6773">{val:.1f}</text>')
    for gi, g in enumerate(groups):
        y0 = top + gi * row_h
        body.append(f'<text x="10" y="{y0+19}" font-size="12" font-weight="600">{esc(LABELS.get(g,g))}</text>')
        for ki, (k, label) in enumerate(kinds):
            v = means[g][k]
            y = y0 + ki * 8 + 6
            if v > 0:
                lv = (math.log10(v) - lmin) / (lmax - lmin)
                w = max(2, plot_w * lv)
                body.append(f'<rect x="{left}" y="{y}" width="{w:.1f}" height="6" fill="{COLORS.get(g,"#666")}" opacity="{0.45 + 0.1*ki:.2f}"/>')
                body.append(f'<text x="{left+w+4:.1f}" y="{y+6}" font-size="9" fill="#1d2733">{v:.0f} µs</text>')
    for ki, (k, label) in enumerate(kinds):
        lx = left + ki * 130
        body.append(f'<rect x="{lx}" y="{H-28}" width="10" height="10" fill="#555" opacity="{0.45+0.1*ki:.2f}"/><text x="{lx+14}" y="{H-19}" font-size="9">{esc(label)}</text>')
    save_svg('wait_decomposition.svg', W, H, ''.join(body))

    # Chart 3: tradeoff scatter: Critical fsync p99 (ms) vs background MiB/s
    W, H = 760, 500
    left, top, plot_w, plot_h = 80, 70, 620, 350
    xs = [gs[g]['critical_fsync']['p99_us'] / 1000 for g in groups]
    ys = [gs[g]['bg_mib_per_s_mean'] for g in groups]
    xmin, xmax = 0, math.ceil(max(xs) * 1.15 / 100) * 100 or 1
    ymin, ymax = 0, math.ceil(max(ys) * 1.15) or 1
    body = ['<text x="20" y="28" font-size="18" font-weight="600">Tail-latency vs background progress trade-off (better toward bottom-left)</text>',
            '<text x="20" y="48" font-size="12" fill="#5b6773">x = pooled Critical fsync p99 (ms, exact); y = background write progress (MiB/s, user pwrite accepted); labels = ablation group</text>']
    for i in range(6):
        y = top + plot_h - plot_h * i / 5
        body.append(f'<line x1="{left}" y1="{y:.1f}" x2="{left+plot_w}" y2="{y:.1f}" stroke="#dce3ea"/>')
        body.append(f'<text x="{left-8}" y="{y+4:.1f}" text-anchor="end" font-size="11" fill="#5b6773">{ymax*i/5:.1f}</text>')
        x = left + plot_w * i / 5
        body.append(f'<line x1="{x:.1f}" y1="{top}" x2="{x:.1f}" y2="{top+plot_h}" stroke="#eef1f4"/>')
        body.append(f'<text x="{x:.1f}" y="{top+plot_h+18}" text-anchor="middle" font-size="11" fill="#5b6773">{xmax*i/5:.0f}</text>')
    body.append(f'<text x="{left+plot_w/2}" y="{H-18}" text-anchor="middle" font-size="12">Critical fsync p99 (ms) — lower is better</text>')
    body.append(f'<text x="18" y="{top+plot_h/2}" transform="rotate(-90 18 {top+plot_h/2})" text-anchor="middle" font-size="12">Background MiB/s — higher is better</text>')
    for g, xv, yv in zip(groups, xs, ys):
        px = left + plot_w * xv / xmax
        py = top + plot_h - plot_h * yv / ymax
        body.append(f'<circle cx="{px:.1f}" cy="{py:.1f}" r="8" fill="{COLORS.get(g,"#666")}" stroke="#1d2733" stroke-width="1"/>')
        body.append(f'<text x="{px+11:.1f}" y="{py+4:.1f}" font-size="12" font-weight="600">{esc(LABELS.get(g,g))} ({xv:.0f} ms, {yv:.1f} MiB/s)</text>')
    save_svg('tradeoff.svg', W, H, ''.join(body))
    print('wrote', ', '.join(str(p) for p in sorted(CHARTS.glob('*.svg'))))


if __name__ == '__main__':
    main()
