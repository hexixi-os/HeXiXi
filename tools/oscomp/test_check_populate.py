"""Replay a real read/map sample and its preflight with one defect at a time."""
import sys
from pathlib import Path

from check_populate import validate


def main(directory, arch, cores):
    def replay(text, phase):
        return validate(text, arch, cores, "read", "map", phase)

    def reject(text, phase, old, new):
        if old not in text:
            sys.exit(f"missing test input: {old}")
        try:
            replay(text.replace(old, new, 1), phase)
        except ValueError:
            return
        sys.exit(f"accepted {old!r} -> {new!r}")

    sample = (directory / "read-map-1.log").read_text()
    check = (directory / "read-map-0.log").read_text()
    replay(sample, "time")
    replay(check, "check")
    for old, new in [
        (f"arch={arch}", "arch=wrong"), ("access=read", "access=write"), ("mode=map", "mode=lazy"),
        ("phase=time", "phase=check"), ("policy=lru", "policy=adaptive"), ("capacity=256", "capacity=512"),
        ("mmap=", "map="), ("advice=0", "advice=0 advice=0"), ("total=", "total=-"),
        ("sectors=", "absent="), ("verified=1", "verified=0"), ("evictions=128", "evictions=0"),
        ("pressure_evictions=256", "pressure_evictions=0"), ("reload_misses=128", "reload_misses=0"),
        ("freed=", "freed=-"), ("mem_bench exit=0", "mem_bench exit=1"),
        ("Idle process exit with exit_code 0", "Idle process exit with exit_code 1"),
        ("populate-ok", "panic\npopulate-ok"), ("populate-ok", "populate-ok\npopulate-ok"),
    ]:
        reject(sample, "time", old, new)
    for old, new in [("rc=0", "rc=-1"), ("prepared=128", "prepared=0"), ("initial=128", "initial=0")]:
        reject(check, "check", old, new)

    # An ignored flag is only eligible for SKIP during preflight.
    skipped = (check[:check.index("populate-check")] + "populate-skip errno=0 resident=0\n" +
               check[check.index("mem_bench exit="):])
    if not replay(skipped, "check").startswith("SKIP"):
        sys.exit("ignored flag counted")
    reject(skipped, "time", "phase=check", "phase=time")
    print(f"{arch}/{cores}: PASS")


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]))
