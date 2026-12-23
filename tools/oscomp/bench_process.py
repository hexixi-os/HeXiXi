#!/usr/bin/env python3
"""Paired process benchmarks. Use identically configured release kernels without probes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess

USER = Path(__file__).resolve().parents[2] / "user"
COUNTS = {"fork_exit": 128, "fork_exec": 64, "open_close": 2048,
          "dup3_replace": 8192, "flock_handoff": 256}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fixture(arch, directory):
    rv = arch == "riscv64"
    target = "riscv64gc-unknown-none-elf" if rv else "loongarch64-unknown-none-softfloat"
    cargo = ["cargo"] if rv else ["env", "RUSTC_BOOTSTRAP=user_lib", "cargo",
                                  "+" + os.getenv("LA_TOOLCHAIN", "1.98.1")]
    subprocess.run(cargo + ["build", "--locked", "--release", "--target", target,
                            "--bin", "process_bench"], cwd=USER, check=True)
    root = directory / "root"
    root.mkdir()
    shutil.copy(USER / "target" / target / "release/process_bench", root / "initproc")
    image = directory / "disk.img"
    with image.open("xb") as disk:
        disk.truncate(32 << 20)
    subprocess.run(["mkfs.ext4", "-q", "-F", "-b", "4096", "-d", root, image], check=True)
    return image


def sample(command, kernel, log):
    with log.open("xb") as out:
        result = subprocess.run(command + ["-kernel", kernel], stdin=subprocess.DEVNULL,
                                stdout=out, stderr=subprocess.STDOUT, timeout=60)
    serial = log.read_text(errors="replace")
    rows = re.findall(r"^bench (\w+) (\d+) (\d+)$", serial, re.M)
    if (result.returncode or "Idle process exit with exit_code 0 " not in serial
            or re.search(r"PANIC|Panicked|\[k?fault\]", serial)
            or len(rows) != len(COUNTS) or {k: int(n) for k, n, _ in rows} != COUNTS
            or any(int(ns) <= 0 for _, _, ns in rows)):
        raise RuntimeError(f"invalid benchmark, see {log}")
    return {k: int(ns) for k, _, ns in rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=["riscv64", "loongarch64"])
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("out", type=Path, help="new directory for image, logs, and results")
    parser.add_argument("--runs", default=7, type=int)
    parser.add_argument("--smp", default=1, type=int, choices=[1, 2, 4, 8])
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("runs must be positive")
    args.out.mkdir(parents=True)
    kernels = {"base": args.base, "candidate": args.candidate}
    image = fixture(args.arch, args.out)
    qemu = "qemu-system-" + args.arch
    platform = (["-m", "256M", "-bios", "default", "-device",
                 "virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0"] if args.arch == "riscv64"
                else ["-m", "1G", "-monitor", "none", "-nic", "none", "-device",
                      "virtio-blk-pci,drive=x0,disable-legacy=on,romfile="])
    command = [qemu, "-machine", "virt", "-smp", str(args.smp), "-nographic", "-no-reboot",
               "-drive", "file=" + str(image).replace(",", ",,") +
               ",if=none,format=raw,id=x0,readonly=on", *platform]
    records = []
    report = {"arch": args.arch, "smp": args.smp, "counts": COUNTS, "runs": records,
              "qemu": subprocess.check_output([qemu, "--version"], text=True).splitlines()[0],
              "kernel_sha256": {k: digest(path) for k, path in kernels.items()},
              "image_sha256": digest(image), "init_sha256": digest(image.parent / "root/initproc")}
    for i in range(args.runs):
        order = list(kernels) if i % 2 == 0 else list(reversed(kernels))
        for label in order:
            elapsed = sample(command, kernels[label], args.out / f"{i}-{label}.log")
            records.append({"pair": i, "kernel": label, "elapsed_ns": elapsed})
            print(i, label, elapsed, flush=True)
    summary = {}
    for case, n in COUNTS.items():
        stats = {}
        for label in kernels:
            samples = [r["elapsed_ns"][case] / n for r in records if r["kernel"] == label]
            med = statistics.median(samples)
            mad = statistics.median(abs(x - med) for x in samples)
            stats[label] = {"median_ns": med, "mad_ns": mad}
        stats["delta_pct"] = round(100 * (stats["candidate"]["median_ns"] /
                                          stats["base"]["median_ns"] - 1), 2)
        summary[case] = stats
    report["summary"] = summary
    (args.out / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
