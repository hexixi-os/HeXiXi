#!/usr/bin/env bash
# Interleaved A0/A4/A1 (and optional A2/A3) short-run matrix.
# Usage: run_matrix.sh [tag_prefix=matrix] [rounds=5] [region_mb=72]
#                      [warmup_ms=1500] [duration_ms=5000] [bg_threads=1] [period_us=20000]
#                      [mem=256M] [smp=2] [bps_write=2097152]
# Environment: KERNEL=<path to RV64 SMP kernel>, QOS_TIMEOUT=<seconds per QEMU run>
set -uo pipefail
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)
prefix=${1:-matrix}
rounds=${2:-5}
region=${3:-72}
warmup=${4:-1500}
duration=${5:-5000}
bg=${6:-1}
period=${7:-20000}
mem=${8:-256M}
smp=${9:-2}
bps=${10:-2097152}
export KERNEL=${KERNEL:-$REPO/../qos-eval/wp1/kernel-rv-smp}
export QOS_TIMEOUT=${QOS_TIMEOUT:-100}
out_dir="$REPO/docs/evidence/raw/exp"
mkdir -p "$out_dir"
log="$out_dir/${prefix}.log"
: > "$log"
# A0=all off (7), A4=dirty off (4), A1=full (0); interleave order per round.
masks=(7 4 0)
names=(a0 a4 a1)
for round in $(seq 1 "$rounds"); do
  for slot in 0 1 2; do
    idx=$(( (slot + round - 1) % 3 ))
    name=${names[$idx]}
    mask=${masks[$idx]}
    tag="${prefix}-${name}-r${round}"
    t0=$(date +%s)
    if bash "$REPO/docs/evidence/experiments/run_pressure.sh" "$tag" "$mask" "$warmup" "$duration" "$bg" "$region" "$period" "$mem" "$smp" "$bps" > "$out_dir/$tag.run.log" 2>&1; then
      status=OK
    else
      status=FAIL
    fi
    t1=$(date +%s)
    echo "$tag mask=$mask region=$region status=$status wall=$((t1-t0))s" | tee -a "$log"
  done
done
echo "=== ${prefix} DONE ===" | tee -a "$log"
