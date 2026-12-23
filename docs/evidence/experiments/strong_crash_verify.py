#!/usr/bin/env python3
import re
import sys
from pathlib import Path

killed = Path(sys.argv[1]).read_text(errors='ignore').replace('\r', '')
verify = Path(sys.argv[2]).read_text(errors='ignore').replace('\r', '')

def ack_lines(kind):
    out = []
    pat = re.compile(r'STRONG_ACK,kind=' + re.escape(kind) + r'(?:,tid=(\d+))?,op=(\d+)(?:,target=(\d+))?')
    for m in pat.finditer(killed):
        out.append(m.groups())
    return out

errors = []
if 'STRONG_VERIFY_DONE' not in verify:
    errors.append('verify did not complete')
if 'trunc_setup' not in killed or 'meta_setup' not in killed:
    errors.append('writer setup ACK missing')

ovw = ack_lines('ovw')
ovw_last = max((int(m[1]) for m in ovw), default=0)
ovw_seen = {}
for m in re.finditer(r'^STRONG_OVW,(\d+),(\d+),(\d+)$', verify, re.M):
    slot, gen, ok = map(int, m.groups())
    ovw_seen[slot] = (gen, ok)
if len(ovw_seen) != 256:
    errors.append(f'ovw verify slots={len(ovw_seen)}')
else:
    for slot in range(256):
        gen, ok = ovw_seen[slot]
        if not ok:
            errors.append(f'ovw corrupt slot={slot}')
            break
        if ovw_last == 0:
            allowed = {0}
        else:
            last_slot = (ovw_last - 1) % 256
            latest = ovw_last - ((last_slot - slot) % 256)
            allowed = {latest if latest >= 1 else 0}
            nxt = ovw_last + 1
            if (nxt - 1) % 256 == slot:
                allowed.add(nxt)
        if gen not in allowed:
            errors.append(f'ovw slot={slot} gen={gen} allowed={sorted(allowed)} last={ovw_last}')
            break

conc = ack_lines('conc')
for tid in (0, 1):
    last = max((int(m[1]) for m in conc if m[0] is not None and int(m[0]) == tid), default=0)
    m = re.search(r'^STRONG_CONC,%d,(\d+),(\d+)$' % tid, verify, re.M)
    if not m:
        errors.append(f'conc missing tid={tid}')
        continue
    gen, ok = map(int, m.groups())
    if not ok:
        errors.append(f'conc corrupt tid={tid}')
    if gen not in {last, last + 1}:
        errors.append(f'conc tid={tid} gen={gen} last={last}')

trunc = ack_lines('trunc')
trunc_last = max((int(m[1]) for m in trunc), default=None)
m = re.search(r'^STRONG_TRUNC,(\d+),(\d+)$', verify, re.M)
if not m or trunc_last is None:
    errors.append('trunc verify/ack missing')
else:
    size, valid = map(int, m.groups())
    def trunc_target(op):
        pos = (op - 1) % 128
        return ((63 - pos) * 512) if pos < 64 else ((pos - 63) * 512)
    allowed = {trunc_target(trunc_last), trunc_target(trunc_last + 1)}
    if size not in allowed:
        errors.append(f'trunc size={size} allowed={sorted(allowed)} last={trunc_last}')
    if valid != size // 512:
        errors.append(f'trunc valid_records={valid} size={size}')

meta = ack_lines('meta')
meta_last = max((int(m[1]) for m in meta), default=0)
m = re.search(r'^STRONG_META,(\d+),(\d+),(\d+)$', verify, re.M)
if not m:
    errors.append('meta verify missing')
else:
    exists, gen, ok = map(int, m.groups())
    if not exists or not ok:
        errors.append(f'meta bad exists={exists} ok={ok}')
    if gen not in {meta_last, meta_last + 1}:
        errors.append(f'meta gen={gen} last={meta_last}')

if errors:
    print('FAIL: ' + '; '.join(errors[:6]))
    sys.exit(1)
print(f'PASS ovw_last={ovw_last} conc_last={{0:{max((int(m[1]) for m in conc if m[0] and int(m[0])==0), default=0)},1:{max((int(m[1]) for m in conc if m[0] and int(m[0])==1), default=0)}}} trunc_last={trunc_last} meta_last={meta_last}')
