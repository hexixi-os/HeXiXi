#!/usr/bin/env bash
# Run the anonymous memory benchmark on a temporary EXT4 disk.
set -euo pipefail

check_log() {
    python3 - "$1" "$2" "${3:-all}" <<'PY'
import math
import re
import sys
from pathlib import Path

cores = int(sys.argv[1])
log = Path(sys.argv[2])
text = log.read_bytes().decode(errors="replace").replace("\r", "")

def fail(reason):
    sys.exit(f"{log}: {reason}")

error = re.search(r"panic|\[kfault\]|timed?\s*out|terminating on signal", text, re.I)
if error:
    fail(error.group())
online = set(re.findall(r"^\[smp\] hart (\d+) online\b", text, re.M))
if cores > 1 and len(online) != cores:
    fail(f"expected {cores} online harts, got {len(online)}")

header = f"==== mem_bench (page=4096B, size=16MB, rounds=5, threads={cores}) ===="
done = "==== mem_bench done ===="
lines = text.splitlines()
if lines.count(header) != 1 or lines.count(done) != 1:
    fail("wrong benchmark parameters or missing completion marker")
if re.findall(r"^mem_bench exit=(.*)$", text, re.M) != ["0"]:
    fail("benchmark did not exit normally")
if re.findall(r"Idle process exit with exit_code (\S+)", text) != ["0"]:
    fail("kernel did not exit normally")
if not text.index(done) < text.index("mem_bench exit=") < text.index("Idle process exit"):
    fail("invalid exit order")

skip = "skipping brk" in text
expected = {
    "anon_fault_unmap": {"fault_latency": "ns/page", "unmap_latency": "ns/page", "throughput": "MB/s"},
    "vma_frag_mmap": {"map_touch_latency": "ns/vma", "unmap_latency": "ns/vma"},
    "mprotect_split": {"call_latency": "ns/call", "page_latency": "ns/page"},
    "cow_fault": {"ro_scan_latency": "ns/page", "cow_write_latency": "ns/page", "cow_throughput": "MB/s"},
    f"mt_anon_t{cores}": {"agg_throughput": "MB/s", "eff_page_time": "ns/page"},
}
for count in (64, 512, 4096):
    expected[f"advise_{count}"] = {"call_latency": "ns/call"}
for count in (0, 64, 512, 4096):
    expected[f"mmap_find_{count}"] = {"call_latency": "ns/call"}
for count in (512, 4096):
    expected[f"advise_range_{count}"] = {"discard_latency": "ns/page"}
for layout in ("contiguous", "fragmented", "sparse"):
    expected[f"fork_{layout}"] = {"fork_return_us": "us"}
if not skip:
    expected["brk_grow_shrink"] = {"grow_fault_latency": "ns/page", "shrink_latency": "ns/page"}
if sys.argv[3] == "zero":
    expected = {}
for name in ("zero_sparse", "zero_direct", "zero_full"):
    expected[name] = {"write_latency": "ns/page", "write_frames": "frames", "net_frames": "frames"}
    if name != "zero_direct":
        expected[name].update(read_latency="ns/page", read_frames="frames")

start, end = lines.index(header), lines.index(done)
for i, line in enumerate(lines):
    if not line.startswith("MEMBENCH_CSV"):
        continue
    fields = line.split(",")
    if not start < i < end or len(fields) != 5 or fields[0] != "MEMBENCH_CSV":
        fail(f"malformed or misplaced row: {line}")
    _, name, metric, value, unit = fields
    if expected.get(name, {}).pop(metric, None) != unit:
        fail(f"unexpected metric, duplicate or wrong unit: {line}")
    if unit == "frames":
        if not re.fullmatch(r"-?[0-9]+(?:\.[0-9]+)?", value) or not math.isfinite(float(value)):
            fail(f"invalid frame delta: {line}")
    elif not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", value) or not 0 < float(value) < math.inf:
        fail(f"invalid value: {line}")
    print(line)
for name, metrics in expected.items():
    if metrics:
        fail(f"missing {name}: {', '.join(metrics)}")
if sys.argv[3] == "all":
    print(f"anon=PASS vma=PASS mprotect=PASS brk={'SKIP' if skip else 'PASS'} cow=PASS mt=PASS advise=PASS fork=PASS find=PASS")
print("zero=PASS")
PY
}

[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"

[[ ( $# == 3 || ( $# == 5 && $4 == --only && $5 == zero ) ) && -n $3 ]] ||
    die "usage: $0 <riscv64|loongarch64> <cores> <serial.log> [--only zero]"
only=${5:-all}
arch=$1
cores=$2
log=$3
[[ $cores =~ ^[1-8]$ ]] || die "cores must be 1..8"
smp=0
if (( cores > 1 )); then smp=1; fi

case $arch in
    riscv64)
        cc=${RV64_CC:-riscv64-linux-gnu-gcc}
        target=riscv64gc-unknown-none-elf
        build=(all KERNEL_OUT)
        cargo_args=()
        memory=${QEMU_MEM:-1G}
        platform=(-bios default)
        device=virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0
        ;;
    loongarch64)
        cc=${LA64_CC:-loongarch64-linux-gnu-gcc}
        target=loongarch64-unknown-none-softfloat
        build=(kernel-la LA_KERNEL_OUT)
        cargo_args=(+${LA_TOOLCHAIN:-1.98.1})
        memory=${QEMU_MEM:-256M}
        platform=(-monitor none -nic none)
        device=virtio-blk-pci,drive=x0,disable-legacy=on,romfile=
        ;;
    *) die "unsupported architecture: $arch" ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
kernel=${KERNEL:-$tmp/kernel}
if [[ -n ${KERNEL:-} ]]; then
    [[ -f $kernel && -s $kernel && ! $kernel -ef $log ]] || die "invalid KERNEL or log aliases KERNEL"
    (cd "$REPO/user" && RUSTC_BOOTSTRAP=user_lib cargo "${cargo_args[@]}" build \
        --locked --release --target "$target" --bin oscomp_runner)
else
    make -C "$REPO" "${build[0]}" SMP="$smp" "${build[1]}=$kernel"
fi

root=$tmp/root
mkdir -p "$root" "$(dirname "$log")"
cp "$REPO/user/target/$target/release/oscomp_runner" "$root/"
flags=(-std=c11 -O2 -Wall -Wextra -Werror -static -pthread)
"$cc" "${flags[@]}" "$REPO/tools/oscomp/tests/mem_bench.c" -o "$root/mem_bench"

# The runner's built-in shell drops argv and ignores child status.
"$cc" "${flags[@]}" -DTHREADS="\"$cores\"" -DONLY="\"$only\"" -x c - -o "$root/run_bench" <<'C'
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void)
{
    pid_t pid = fork();
    if (pid == 0) {
        execl("./mem_bench", "./mem_bench", "--size-mb", "16", "--rounds", "5",
              "--threads", THREADS, "--only", ONLY, (char *)NULL);
        _exit(127);
    }
    int status;
    if (pid < 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status))
        return 1;
    printf("mem_bench exit=%d\n", WEXITSTATUS(status));
    return WEXITSTATUS(status);
}
C
printf './run_bench\n' > "$root/basic_testcode.sh"
truncate -s 32M "$tmp/disk.img"
mkfs.ext4 -q -F -b 4096 -d "$root" "$tmp/disk.img"

timeout --kill-after=5 "${QEMU_TIMEOUT:-90}" "${QEMU:-qemu-system-$arch}" \
    -machine virt -smp "$cores" -m "$memory" -nographic "${platform[@]}" \
    -kernel "$kernel" -no-reboot \
    -drive "file=$tmp/disk.img,if=none,format=raw,id=x0,readonly=on" \
    -device "$device" \
    < /dev/null > "$log" 2>&1 || die "QEMU failed (status $?), see $log"

check_log "$cores" "$log" "$only"
